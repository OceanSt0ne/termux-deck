//! Container component injection (VKD3D, D7VK, WOWBox64/FEXCore translators)
//! requested through container default_env keys.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::archive::{translators_dir, vkd3d_dir};
use crate::error::{Error, Result};
use crate::models::ContainerInfo;
use crate::paths::DeckPaths;

pub const ENV_VKD3D: &str = "TDECK_VKD3D";
pub const ENV_D7VK: &str = "TDECK_D7VK";
pub const ENV_TRANSLATOR: &str = "TDECK_TRANSLATOR";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InjectionReport {
    pub injected: Vec<PathBuf>,
    pub overrides: Vec<String>,
}

/// Copy selected VKD3D / D7VK DLLs and translator DLLs into the container
/// system32/syswow64. `env` holds the effective merged env (container defaults + game/extra env).
pub fn inject_container_components(
    paths: &DeckPaths,
    container: &ContainerInfo,
    env: &BTreeMap<String, String>,
    log: &mut dyn FnMut(&str),
) -> Result<InjectionReport> {
    let mut report = InjectionReport::default();

    inject_vkd3d(paths, container, env, &mut report, log)?;
    inject_d7vk(paths, container, env, &mut report, log)?;
    inject_translator(paths, container, env, &mut report, log)?;

    Ok(report)
}

/// Merge override strings into env["WINEDLLOVERRIDES"] (de-duplicated, ';' separated).
pub fn merge_overrides(env: &mut BTreeMap<String, String>, overrides: &[String]) {
    if overrides.is_empty() {
        return;
    }
    let existing = env
        .get("WINEDLLOVERRIDES")
        .cloned()
        .unwrap_or_default();
    let mut parts: Vec<String> = Vec::new();
    for part in existing
        .split(';')
        .chain(overrides.iter().flat_map(|value| value.split(';')))
    {
        let part = part.trim();
        if !part.is_empty() && !parts.iter().any(|seen| seen.as_str() == part) {
            parts.push(part.to_string());
        }
    }
    if !parts.is_empty() {
        env.insert("WINEDLLOVERRIDES".into(), parts.join(";"));
    }
}

fn selector_value<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    let raw = env.get(key)?.trim();
    if raw.is_empty()
        || raw.eq_ignore_ascii_case("none")
        || raw.eq_ignore_ascii_case("off")
    {
        return None;
    }
    Some(raw)
}

fn dlls_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        })
        .collect();
    files.sort();
    files
}

/// DLLs from several source directories, de-duplicated by file name (first
/// source wins so `system32` takes precedence over the component root).
fn collect_dlls_by_name(sources: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen: Vec<String> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    for source in sources {
        for file in dlls_in(source) {
            let Some(name) = file.file_name() else {
                continue;
            };
            let key = name.to_string_lossy().to_ascii_lowercase();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            files.push(file);
        }
    }
    files
}

fn copy_files(
    files: &[PathBuf],
    target_dir: &Path,
    report: &mut InjectionReport,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(target_dir)
        .map_err(|e| Error::io(format!("create {}", target_dir.display()), e))?;
    for source in files {
        let Some(name) = source.file_name() else {
            return Err(Error::Driver(format!(
                "invalid component entry: {}",
                source.display()
            )));
        };
        let target = target_dir.join(name);
        // Unlink before copying so a hard-linked prefix-template DLL is never
        // overwritten in place (which would corrupt the template).
        crate::util::copy_file_replacing(source, &target)?;
        report.injected.push(target.clone());
        log(&format!(
            "injected {} -> {}",
            source.display(),
            target.display()
        ));
    }
    Ok(())
}

fn child_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs
}

fn walk_files(root: &Path, dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if depth < max_depth {
                walk_files(root, &path, depth + 1, max_depth, out);
            }
        } else if file_type.is_file() {
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/")
                .to_ascii_lowercase();
            out.push((path, relative));
        }
    }
}

fn translator_priority(relative: &str) -> u8 {
    if !relative.contains('/') {
        return 3;
    }
    let parent = relative.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
    let leaf_dir = parent.rsplit('/').next().unwrap_or(parent);
    match leaf_dir {
        "system32" => 0,
        "aarch64-windows" => 1,
        "x64" => 2,
        _ => 4,
    }
}

/// Files under `dir` up to `max_depth` subdirectories, sorted so preferred
/// Windows library directories come first.
fn recursive_files(root: &Path, max_depth: usize) -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    walk_files(root, root, 0, max_depth, &mut files);
    files.sort_by(|left, right| {
        translator_priority(&left.1)
            .cmp(&translator_priority(&right.1))
            .then_with(|| left.1.cmp(&right.1))
    });
    files
}

fn extension_is(path: &Path, wanted: &str) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(wanted))
}

fn dedup_by_file_name(files: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen: Vec<String> = Vec::new();
    let mut unique = Vec::new();
    for file in files {
        let Some(name) = file.file_name() else {
            continue;
        };
        let key = name.to_string_lossy().to_ascii_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        unique.push(file);
    }
    unique
}

fn push_override(report: &mut InjectionReport, value: &str) {
    if !report.overrides.iter().any(|seen| seen.as_str() == value) {
        report.overrides.push(value.to_string());
    }
}

fn inject_vkd3d(
    paths: &DeckPaths,
    container: &ContainerInfo,
    env: &BTreeMap<String, String>,
    report: &mut InjectionReport,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let Some(raw) = selector_value(env, ENV_VKD3D) else {
        return Ok(());
    };
    let root = vkd3d_dir(paths);
    let (name, dir) = if raw.eq_ignore_ascii_case("auto") {
        match child_dirs(&root).into_iter().last() {
            Some(dir) => {
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "auto".to_string());
                (name, dir)
            }
            None => {
                return Err(Error::Driver(format!(
                    "vkd3d 'auto' requested but no components are installed (expected directories under {})",
                    root.display()
                )));
            }
        }
    } else {
        let dir = root.join(raw);
        if !dir.is_dir() {
            return Err(Error::Driver(format!(
                "vkd3d '{raw}' is not installed (expected {})",
                dir.display()
            )));
        }
        (raw.to_string(), dir)
    };
    log(&format!("vkd3d: {name}"));

    let sys64 = collect_dlls_by_name(&[dir.join("system32"), dir.join("x64")]);
    copy_files(&sys64, &container.system32(), report, log)?;
    let sys32 = collect_dlls_by_name(&[dir.join("syswow64"), dir.join("x32")]);
    if dir.join("syswow64").is_dir() || dir.join("x32").is_dir() {
        fs::create_dir_all(container.syswow64())
            .map_err(|e| Error::io(format!("create {}", container.syswow64().display()), e))?;
    }
    copy_files(&sys32, &container.syswow64(), report, log)?;

    push_override(report, "d3d12=n,b");
    push_override(report, "d3d12core=n,b");
    Ok(())
}

fn d7vk_dir_has_ddraw(dir: &Path) -> bool {
    [
        dir.join("ddraw.dll"),
        dir.join("system32/ddraw.dll"),
        dir.join("x64/ddraw.dll"),
        dir.join("syswow64/ddraw.dll"),
        dir.join("x32/ddraw.dll"),
    ]
    .iter()
    .any(|path| path.is_file())
}

fn named_dlls_in(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
    dlls_in(dir)
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    names
                        .iter()
                        .any(|wanted| name.eq_ignore_ascii_case(wanted))
                })
        })
        .collect()
}

fn collect_named_dlls_by_name(sources: &[PathBuf], names: &[&str]) -> Vec<PathBuf> {
    let mut seen: Vec<String> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    for source in sources {
        for file in named_dlls_in(source, names) {
            let Some(name) = file.file_name() else {
                continue;
            };
            let key = name.to_string_lossy().to_ascii_lowercase();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            files.push(file);
        }
    }
    files
}

fn inject_d7vk(
    paths: &DeckPaths,
    container: &ContainerInfo,
    env: &BTreeMap<String, String>,
    report: &mut InjectionReport,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let Some(raw) = selector_value(env, ENV_D7VK) else {
        return Ok(());
    };
    let root = paths.dxvk_dir();
    let (name, dir) = if raw.eq_ignore_ascii_case("auto") {
        match child_dirs(&root)
            .into_iter()
            .rev()
            .find(|dir| d7vk_dir_has_ddraw(dir))
        {
            Some(dir) => {
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "auto".to_string());
                (name, dir)
            }
            None => {
                return Err(Error::Driver(format!(
                    "d7vk 'auto' requested but no component with ddraw.dll is installed (expected directories under {})",
                    root.display()
                )));
            }
        }
    } else {
        let dir = root.join(raw);
        if !dir.is_dir() {
            return Err(Error::Driver(format!(
                "d7vk '{raw}' is not installed (expected {})",
                dir.display()
            )));
        }
        (raw.to_string(), dir)
    };
    log(&format!("d7vk: {name}"));

    const NAMES: &[&str] = &["ddraw.dll", "d3d8.dll", "d3d9.dll"];
    let sys64 = collect_named_dlls_by_name(&[dir.join("system32"), dir.join("x64")], NAMES);
    copy_files(&sys64, &container.system32(), report, log)?;
    let sys32 = collect_named_dlls_by_name(&[dir.join("syswow64"), dir.join("x32")], NAMES);
    if dir.join("syswow64").is_dir() || dir.join("x32").is_dir() {
        fs::create_dir_all(container.syswow64())
            .map_err(|e| Error::io(format!("create {}", container.syswow64().display()), e))?;
    }
    copy_files(&sys32, &container.syswow64(), report, log)?;

    push_override(report, "ddraw=n,b");
    Ok(())
}

fn profile_type_of(dir: &Path) -> Option<String> {
    let text = fs::read_to_string(dir.join("profile.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value
        .get("type")
        .and_then(|value| value.as_str())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn compact_alnum(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn profile_type_matches(profile_type: &str, token: &str) -> bool {
    let compact = compact_alnum(profile_type);
    compact.contains(token) || (token == "fexcore" && compact.contains("fex"))
}

/// FEXCore UNIX-side libraries under `dir`, preferring files whose name or
/// directory marks them as FEX libraries.
fn fex_so_files(dir: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for (path, relative) in recursive_files(dir, 4) {
        if !extension_is(&path, "so") {
            continue;
        }
        let file_name = path
            .file_name()
            .map(|value| value.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let name_matches = file_name.contains("arm64fex")
            || file_name.contains("wow64fex")
            || file_name.contains("fex");
        let path_has_unix = relative.contains("unix");
        if name_matches || path_has_unix {
            candidates.push(path);
        }
    }
    dedup_by_file_name(candidates)
}

fn inject_translator(
    paths: &DeckPaths,
    container: &ContainerInfo,
    env: &BTreeMap<String, String>,
    report: &mut InjectionReport,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let Some(raw) = selector_value(env, ENV_TRANSLATOR) else {
        return Ok(());
    };
    let root = translators_dir(paths);
    let is_token = raw.eq_ignore_ascii_case("wowbox64") || raw.eq_ignore_ascii_case("fexcore");
    let mut matching_dirs: Vec<PathBuf> = Vec::new();
    let (name, dir, profile_type) = if is_token {
        let token = if raw.eq_ignore_ascii_case("wowbox64") {
            "wowbox64"
        } else {
            "fexcore"
        };
        let mut matches: Vec<(String, PathBuf, Option<String>)> = Vec::new();
        for dir in child_dirs(&root) {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let profile_type = profile_type_of(&dir);
            let name_matches = compact_alnum(&name).contains(token);
            let type_matches = profile_type
                .as_deref()
                .is_some_and(|value| profile_type_matches(value, token));
            if name_matches || type_matches {
                matches.push((name, dir, profile_type));
            }
        }
        if matches.is_empty() {
            return Err(Error::Driver(format!(
                "translator '{raw}' is not installed (expected a component under {} whose name or profile type matches)",
                root.display()
            )));
        }
        // Several components can claim the same translator type (for example a
        // DLL-only build and a build with the UNIX-side `.so` libraries). Pick
        // the one that actually carries the FEX UNIX libraries when possible.
        let chosen = if token == "fexcore" {
            matches
                .iter()
                .position(|(_, dir, _)| !fex_so_files(dir).is_empty())
                .unwrap_or(0)
        } else {
            0
        };
        matching_dirs = matches.iter().map(|(_, dir, _)| dir.clone()).collect();
        matches.remove(chosen)
    } else {
        let dir = root.join(raw);
        if !dir.is_dir() {
            return Err(Error::Driver(format!(
                "translator '{raw}' is not installed (expected {})",
                dir.display()
            )));
        }
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| raw.to_string());
        let profile_type = profile_type_of(&dir);
        (name, dir, profile_type)
    };
    log(&format!("translator: {name}"));

    // Translator components may keep their Windows DLLs under `system32`,
    // `aarch64-windows`, `x64`, the root, or nested trees such as
    // `wine/aarch64-windows`. Walk up to depth 4 and split 32-bit directories
    // (`syswow64`/`x32`) from the 64-bit bucket.
    let mut sys64_candidates = Vec::new();
    let mut sys32_candidates = Vec::new();
    for (path, relative) in recursive_files(&dir, 4) {
        if !extension_is(&path, "dll") {
            continue;
        }
        let is_wow_dir = relative.split('/').any(|component| {
            component.eq_ignore_ascii_case("syswow64") || component.eq_ignore_ascii_case("x32")
        });
        if is_wow_dir {
            sys32_candidates.push(path);
        } else {
            sys64_candidates.push(path);
        }
    }
    let dlls = dedup_by_file_name(sys64_candidates);
    copy_files(&dlls, &container.system32(), report, log)?;

    let wow_dlls = dedup_by_file_name(sys32_candidates);
    if !wow_dlls.is_empty() {
        copy_files(&wow_dlls, &container.syswow64(), report, log)?;
    } else {
        let fallback: Vec<PathBuf> = dlls
            .iter()
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.eq_ignore_ascii_case("wowbox64.dll")
                            || name.eq_ignore_ascii_case("libwow64fex.dll")
                    })
            })
            .cloned()
            .collect();
        copy_files(&fallback, &container.syswow64(), report, log)?;
    }

    let is_fex = raw.eq_ignore_ascii_case("fexcore")
        || compact_alnum(&name).contains("fex")
        || profile_type
            .as_deref()
            .is_some_and(|value| compact_alnum(value).contains("fex"));
    if is_fex {
        let mut libs = fex_so_files(&dir);
        if libs.is_empty() {
            // The chosen component may be a DLL-only variant; borrow the UNIX
            // libraries from another component that matched the same token.
            let mut borrowed = Vec::new();
            for other in &matching_dirs {
                if other != &dir {
                    borrowed.extend(fex_so_files(other));
                }
            }
            libs = dedup_by_file_name(borrowed);
        }
        if libs.is_empty() {
            log(&format!(
                "warning: no FEXCore libraries (.so) found under {}",
                dir.display()
            ));
        } else {
            let dest_dir = container.path.join(".tdeck-translator");
            match fs::create_dir_all(&dest_dir) {
                Ok(()) => {
                    for source in libs {
                        let Some(file_name) = source.file_name() else {
                            continue;
                        };
                        let target = dest_dir.join(file_name);
                        match crate::util::copy_file_replacing(&source, &target) {
                            Ok(()) => {
                                report.injected.push(target.clone());
                                log(&format!(
                                    "injected {} -> {}",
                                    source.display(),
                                    target.display()
                                ));
                            }
                            Err(err) => log(&format!(
                                "warning: could not copy {}: {err}",
                                source.display()
                            )),
                        }
                    }
                }
                Err(err) => log(&format!(
                    "warning: could not create {}: {err}",
                    dest_dir.display()
                )),
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::containers::create_container;
    use crate::models::WineArch;

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn fixture(tmp: &Path) -> (DeckPaths, ContainerInfo) {
        let paths = DeckPaths::new(tmp.join("deck"));
        paths.ensure_layout().unwrap();
        let container = create_container(&paths, "game", WineArch::Win64).unwrap();
        (paths, container)
    }

    #[test]
    fn injects_vkd3d_dlls_and_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, container) = fixture(tmp.path());
        write(
            &vkd3d_dir(&paths).join("vk1/system32/d3d12.dll"),
            b"vk64",
        );
        write(
            &vkd3d_dir(&paths).join("vk1/system32/d3d12core.dll"),
            b"core",
        );
        write(
            &vkd3d_dir(&paths).join("vk1/syswow64/d3d12.dll"),
            b"vk32",
        );

        let env = BTreeMap::from([(ENV_VKD3D.to_string(), "vk1".to_string())]);
        let mut logs = Vec::new();
        let report = inject_container_components(&paths, &container, &env, &mut |line| {
            logs.push(line.to_string())
        })
        .unwrap();

        assert!(container.system32().join("d3d12.dll").is_file());
        assert!(container.system32().join("d3d12core.dll").is_file());
        assert!(container.syswow64().join("d3d12.dll").is_file());
        assert_eq!(
            fs::read(container.syswow64().join("d3d12.dll")).unwrap(),
            b"vk32".to_vec()
        );
        assert!(report.overrides.contains(&"d3d12=n,b".to_string()));
        assert!(report.overrides.contains(&"d3d12core=n,b".to_string()));
        assert_eq!(report.injected.len(), 3);
        assert!(logs.iter().any(|line| line.contains("injected")));
    }

    #[test]
    fn injects_d7vk_dlls_and_override() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, container) = fixture(tmp.path());
        write(&paths.dxvk_dir().join("d7/system32/ddraw.dll"), b"d7-64");
        write(&paths.dxvk_dir().join("d7/x32/d3d9.dll"), b"d7-32");

        let env = BTreeMap::from([(ENV_D7VK.to_string(), "d7".to_string())]);
        let report =
            inject_container_components(&paths, &container, &env, &mut |_| {}).unwrap();

        assert!(container.system32().join("ddraw.dll").is_file());
        assert!(container.syswow64().join("d3d9.dll").is_file());
        assert_eq!(report.overrides, vec!["ddraw=n,b".to_string()]);
    }

    #[test]
    fn injects_translator_by_profile_type_and_falls_back_to_syswow64() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, container) = fixture(tmp.path());
        let dir = translators_dir(&paths).join("mybox");
        write(&dir.join("profile.json"), br#"{"type":"WOWBox64"}"#);
        write(&dir.join("system32/wowbox64.dll"), b"wow");

        let env = BTreeMap::from([(ENV_TRANSLATOR.to_string(), "wowbox64".to_string())]);
        let report =
            inject_container_components(&paths, &container, &env, &mut |_| {}).unwrap();

        assert!(container.system32().join("wowbox64.dll").is_file());
        assert!(container.syswow64().join("wowbox64.dll").is_file());
        assert!(report.overrides.is_empty());
        assert_eq!(report.injected.len(), 2);
    }

    #[test]
    fn injects_fexcore_libraries_best_effort() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, container) = fixture(tmp.path());
        let dir = translators_dir(&paths).join("fex-1.0");
        write(&dir.join("profile.json"), br#"{"type":"FEXCore"}"#);
        write(&dir.join("system32/libwow64fex.dll"), b"fex-dll");
        write(&dir.join("aarch64-unix/libwow64fex.so"), b"fex-so");

        let env = BTreeMap::from([(ENV_TRANSLATOR.to_string(), "fexcore".to_string())]);
        let report =
            inject_container_components(&paths, &container, &env, &mut |_| {}).unwrap();

        assert!(container.system32().join("libwow64fex.dll").is_file());
        assert!(container.syswow64().join("libwow64fex.dll").is_file());
        assert!(container
            .path
            .join(".tdeck-translator/libwow64fex.so")
            .is_file());
        assert!(report.overrides.is_empty());
    }

    #[test]
    fn injects_nested_translator_dlls_and_fexcore_libraries() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, container) = fixture(tmp.path());
        let dir = translators_dir(&paths).join("winhub-arihany");
        write(&dir.join("profile.json"), br#"{"type":"FEXCore"}"#);
        write(
            &dir.join("wine/aarch64-windows/libarm64ecfex.dll"),
            b"arm64ec",
        );
        write(
            &dir.join("wine/aarch64-windows/libwow64fex.dll"),
            b"wow64fex",
        );
        write(&dir.join("wine/aarch64-unix/libfexcore.so"), b"fex-so");
        write(
            &dir.join("wine/aarch64-windows/libwow64fex.so"),
            b"fex-so-win",
        );
        write(&dir.join("wine/aarch64-unix/unrelated.txt"), b"skip");
        write(&dir.join("other/unrelated.so"), b"skip");

        let env = BTreeMap::from([(ENV_TRANSLATOR.to_string(), "fexcore".to_string())]);
        let report =
            inject_container_components(&paths, &container, &env, &mut |_| {}).unwrap();

        assert!(container.system32().join("libarm64ecfex.dll").is_file());
        assert!(container.system32().join("libwow64fex.dll").is_file());
        assert!(container.syswow64().join("libwow64fex.dll").is_file());
        assert!(!container.syswow64().join("libarm64ecfex.dll").exists());
        let dest = container.path.join(".tdeck-translator");
        assert!(dest.join("libfexcore.so").is_file());
        assert!(dest.join("libwow64fex.so").is_file());
        assert!(!dest.join("unrelated.txt").exists());
        assert_eq!(fs::read(dest.join("libfexcore.so")).unwrap(), b"fex-so".to_vec());
        assert!(report.injected.len() >= 5);
    }

    #[test]
    fn fexcore_token_uses_unix_libraries_when_preferred_dir_is_missing_them() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, container) = fixture(tmp.path());
        let first = translators_dir(&paths).join("a-fexcore-dllonly");
        write(&first.join("profile.json"), br#"{"type":"FEXCore"}"#);
        write(&first.join("system32/libwow64fex.dll"), b"dll-only");
        let second = translators_dir(&paths).join("z-fexcore-unix");
        write(&second.join("profile.json"), br#"{"type":"FEXCore"}"#);
        write(&second.join("system32/libwow64fex.dll"), b"dll");
        write(&second.join("aarch64-unix/libwow64fex.so"), b"so");

        let env = BTreeMap::from([(ENV_TRANSLATOR.to_string(), "fexcore".to_string())]);
        inject_container_components(&paths, &container, &env, &mut |_| {}).unwrap();

        assert!(container.system32().join("libwow64fex.dll").is_file());
        assert!(container
            .path
            .join(".tdeck-translator/libwow64fex.so")
            .is_file());
    }

    #[test]
    fn missing_component_reports_an_actionable_error() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, container) = fixture(tmp.path());
        let env = BTreeMap::from([(ENV_VKD3D.to_string(), "ghost".to_string())]);
        let err = inject_container_components(&paths, &container, &env, &mut |_| {})
            .unwrap_err();
        match err {
            Error::Driver(message) => {
                assert!(message.contains("vkd3d 'ghost' is not installed"));
                assert!(message.contains("expected"));
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn disabled_selectors_do_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, container) = fixture(tmp.path());
        let env = BTreeMap::from([
            (ENV_VKD3D.to_string(), "none".to_string()),
            (ENV_D7VK.to_string(), "off".to_string()),
            (ENV_TRANSLATOR.to_string(), " none ".to_string()),
        ]);
        let report =
            inject_container_components(&paths, &container, &env, &mut |_| {}).unwrap();
        assert_eq!(report, InjectionReport::default());
    }

    #[test]
    fn merge_overrides_deduplicates_and_preserves_existing() {
        let mut env = BTreeMap::from([(
            "WINEDLLOVERRIDES".to_string(),
            "d3d11=n,b;foo=n,b".to_string(),
        )]);
        merge_overrides(
            &mut env,
            &[
                "foo=n,b".to_string(),
                "d3d12=n,b".to_string(),
                "d3d12=n,b".to_string(),
            ],
        );
        assert_eq!(
            env["WINEDLLOVERRIDES"],
            "d3d11=n,b;foo=n,b;d3d12=n,b"
        );

        let mut empty = BTreeMap::new();
        merge_overrides(&mut empty, &[]);
        assert!(!empty.contains_key("WINEDLLOVERRIDES"));
    }
}
