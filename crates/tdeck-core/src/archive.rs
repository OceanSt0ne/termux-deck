//! Universal WinHub archive extraction (`.wcp`, `.wcp.xz`, `.tzst`, `.tar.zst`, `.zip`)
//! and `profile.json` driven component installation.
//!
//! Implemented by the WinHub work; public API is shared with `hub.rs`.

use std::collections::VecDeque;
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::drivers::{import_driver, is_vulkan_library_name};
use crate::error::{Error, Result};
use crate::hub::{HubKind, InstalledComponent};
use crate::paths::DeckPaths;
use crate::util::copy_dir_all;

/// File name of the component metadata inside an extracted WCP archive.
pub const PROFILE_FILE: &str = "profile.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WcpFile {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub target: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WcpProfile {
    #[serde(rename = "type", default)]
    pub content_type: Option<String>,
    #[serde(alias = "versionName", alias = "verName", default)]
    pub version_name: Option<String>,
    #[serde(alias = "versionCode", alias = "verCode", default)]
    pub version_code: Option<serde_json::Value>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub files: Vec<WcpFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WcpKind {
    Dxvk,
    D7vk,
    Vkd3d,
    Box64,
    WowBox64,
    FexCore,
    Wine,
    Proton,
    Driver,
    Other,
}

/// Classify a Winlator / GameNative WCP `type` string.
pub fn wcp_kind(type_name: &str) -> WcpKind {
    let lower = type_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return WcpKind::Other;
    }
    if lower.contains("wowbox64") || lower.contains("wow-box64") || lower.contains("wow box64") {
        WcpKind::WowBox64
    } else if lower.contains("box64") {
        WcpKind::Box64
    } else if lower.contains("d7vk") {
        WcpKind::D7vk
    } else if lower.contains("dxvk") {
        WcpKind::Dxvk
    } else if lower.contains("vkd3d") {
        WcpKind::Vkd3d
    } else if lower.contains("fexcore") || lower.contains("fex") {
        WcpKind::FexCore
    } else if lower.contains("proton") {
        WcpKind::Proton
    } else if lower.contains("wine") {
        WcpKind::Wine
    } else if lower.contains("turnip")
        || lower.contains("gpu")
        || lower.contains("adreno")
        || lower.contains("driver")
    {
        WcpKind::Driver
    } else {
        WcpKind::Other
    }
}

/// `<root>/vkd3d`
pub fn vkd3d_dir(paths: &DeckPaths) -> PathBuf {
    paths.root().join("vkd3d")
}

/// `<root>/translators`
pub fn translators_dir(paths: &DeckPaths) -> PathBuf {
    paths.root().join("translators")
}

/// Parse a `profile.json` payload.
pub fn parse_profile(json: &str) -> Result<WcpProfile> {
    serde_json::from_str(json).map_err(|source| Error::Json {
        path: PathBuf::from(PROFILE_FILE),
        source,
    })
}

/// Read `profile.json` from `dir`, returning `None` when it does not exist.
pub fn read_profile(dir: &Path) -> Result<Option<WcpProfile>> {
    let path = dir.join(PROFILE_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let text =
        fs::read_to_string(&path).map_err(|e| Error::io(format!("read {}", path.display()), e))?;
    parse_profile(&text).map(Some)
}

/// Extract `archive` into `dest`, detecting the format from magic bytes.
pub fn extract_archive(archive: &Path, dest: &Path) -> Result<()> {
    if !archive.is_file() {
        return Err(Error::Hub(format!(
            "archive not found: {}",
            archive.display()
        )));
    }
    fs::create_dir_all(dest).map_err(|e| Error::io(format!("create {}", dest.display()), e))?;

    let mut magic = [0u8; 6];
    let read_len = {
        let mut file = fs::File::open(archive)
            .map_err(|e| Error::io(format!("open {}", archive.display()), e))?;
        file.read(&mut magic)
            .map_err(|e| Error::io(format!("read {}", archive.display()), e))?
    };
    let magic = &magic[..read_len];

    let mut command = if magic.starts_with(b"PK\x03\x04") {
        let mut cmd = Command::new("unzip");
        cmd.arg("-oq").arg(archive).arg("-d").arg(dest);
        cmd
    } else if magic.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
        let mut cmd = Command::new("tar");
        cmd.arg("-xJf").arg(archive).arg("-C").arg(dest);
        cmd
    } else if magic.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        let mut cmd = Command::new("tar");
        cmd.arg("--zstd")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(dest);
        cmd
    } else if magic.starts_with(&[0x1f, 0x8b]) {
        let mut cmd = Command::new("tar");
        cmd.arg("-xzf").arg(archive).arg("-C").arg(dest);
        cmd
    } else if magic.starts_with(b"BZh") {
        let mut cmd = Command::new("tar");
        cmd.arg("-xjf").arg(archive).arg("-C").arg(dest);
        cmd
    } else {
        let mut cmd = Command::new("tar");
        cmd.arg("-xf").arg(archive).arg("-C").arg(dest);
        cmd
    };

    let program = command.get_program().to_string_lossy().to_string();
    let output = command
        .output()
        .map_err(|e| Error::io(format!("run {program} on {}", archive.display()), e))?;
    if !output.status.success() {
        let code = output
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string());
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        return Err(Error::Driver(format!(
            "failed to extract {} with {program} (exit {code}): {stderr}",
            archive.display()
        )));
    }

    let has_entries = fs::read_dir(dest)
        .map_err(|e| Error::io(format!("read {}", dest.display()), e))?
        .next()
        .is_some();
    if !has_entries {
        return Err(Error::Driver(format!(
            "archive extracted no files: {}",
            archive.display()
        )));
    }
    Ok(())
}

/// Extract a WCP archive into a scratch directory, then install it.
///
/// A directory `archive` is treated as an already-extracted tree and handed
/// straight to [`install_extracted`].
pub fn install_wcp(
    paths: &DeckPaths,
    archive: &Path,
    name_hint: Option<&str>,
    type_hint: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    if archive.is_dir() {
        return install_extracted(paths, archive, name_hint, type_hint, log);
    }
    if !archive.is_file() {
        return Err(Error::Hub(format!(
            "archive not found: {}",
            archive.display()
        )));
    }
    paths.ensure_layout()?;
    static EXTRACT_COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = EXTRACT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = paths
        .cache_dir()
        .join(format!("extract-wcp-{}-{counter}", std::process::id()));
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(&temp).map_err(|e| Error::io(format!("create {}", temp.display()), e))?;

    let result = (|| {
        extract_archive(archive, &temp)?;
        install_extracted(paths, &temp, name_hint, type_hint, log)
    })();
    let _ = fs::remove_dir_all(&temp);
    result
}

/// Install a component from an already extracted WCP directory tree.
pub fn install_extracted(
    paths: &DeckPaths,
    extracted: &Path,
    name_hint: Option<&str>,
    type_hint: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    if !extracted.is_dir() {
        return Err(Error::Hub(format!(
            "extracted component is not a directory: {}",
            extracted.display()
        )));
    }
    paths.ensure_layout()?;
    let root = locate_work_root(extracted);
    let profile = read_profile(&root)?;

    let profile_type = profile
        .as_ref()
        .and_then(|p| p.content_type.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let hint_type = type_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let effective_type = profile_type.or(hint_type).or_else(|| infer_type(&root));
    let kind = effective_type
        .as_deref()
        .map(wcp_kind)
        .unwrap_or(WcpKind::Other);

    let raw_name = name_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            profile
                .as_ref()
                .and_then(|p| p.version_name.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            effective_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("component");
    let name = sanitize_component(raw_name);

    match kind {
        WcpKind::Dxvk | WcpKind::D7vk => install_dxvk_component(paths, &root, &name, log),
        WcpKind::Vkd3d => install_vkd3d_component(paths, &root, &name, log),
        WcpKind::Box64 | WcpKind::WowBox64 | WcpKind::FexCore => {
            install_translator_component(paths, &root, &name, profile.as_ref(), kind, log)
        }
        WcpKind::Wine | WcpKind::Proton => install_runner_component(paths, &root, &name, log),
        WcpKind::Driver => install_driver_component(paths, &root, &name, log),
        WcpKind::Other => {
            if let Some(inferred) = infer_kind_from_files(profile.as_ref()) {
                return match inferred {
                    WcpKind::Box64 => install_translator_component(
                        paths,
                        &root,
                        &name,
                        profile.as_ref(),
                        inferred,
                        log,
                    ),
                    _ => install_dxvk_component(paths, &root, &name, log),
                };
            }
            if find_driver_dir(&root, 6).is_some() {
                return install_driver_component(paths, &root, &name, log);
            }
            Err(Error::Hub(format!(
                "unsupported WCP component type '{}'",
                effective_type.as_deref().unwrap_or("unknown")
            )))
        }
    }
}

/// If an archive wraps everything in one top-level folder, install from it.
fn locate_work_root(extracted: &Path) -> PathBuf {
    if extracted.join(PROFILE_FILE).is_file() {
        return extracted.to_path_buf();
    }
    let Ok(entries) = fs::read_dir(extracted) else {
        return extracted.to_path_buf();
    };
    let paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    if paths.len() == 1 && paths[0].is_dir() {
        paths[0].clone()
    } else {
        extracted.to_path_buf()
    }
}

fn infer_type(root: &Path) -> Option<String> {
    if find_driver_dir(root, 4).is_some() {
        return Some("Turnip".to_string());
    }
    if find_runner_root(root, 4).is_some() {
        return Some("Wine".to_string());
    }
    if root.join("system32/d3d11.dll").is_file() {
        return Some("DXVK".to_string());
    }
    if root.join("system32/d3d12.dll").is_file() {
        return Some("VKD3D".to_string());
    }
    None
}

fn infer_kind_from_files(profile: Option<&WcpProfile>) -> Option<WcpKind> {
    let profile = profile?;
    for file in &profile.files {
        let target = file.target.to_ascii_lowercase();
        if target.contains("${system32}") || target.contains("${syswow64}") {
            return Some(WcpKind::Dxvk);
        }
        if target.contains("${libdir}/wine") || target.contains("${bindir}") {
            return Some(WcpKind::Box64);
        }
    }
    None
}

fn sanitize_component(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '.' || lower == '_' {
            if out.len() < 64 {
                out.push(lower);
            }
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            if out.len() < 64 {
                out.push('-');
            }
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').trim_matches('.');
    if trimmed.is_empty() {
        "component".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn replace_dir(dest: &Path) -> Result<()> {
    if dest.exists() {
        if dest.is_dir() {
            fs::remove_dir_all(dest)
                .map_err(|e| Error::io(format!("remove {}", dest.display()), e))?;
        } else {
            fs::remove_file(dest)
                .map_err(|e| Error::io(format!("remove {}", dest.display()), e))?;
        }
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| Error::io(format!("create {}", parent.display()), e))?;
    }
    Ok(())
}

fn make_executable(path: &Path) -> Result<()> {
    let metadata =
        fs::metadata(path).map_err(|e| Error::io(format!("stat {}", path.display()), e))?;
    let mut permissions = metadata.permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    fs::set_permissions(path, permissions)
        .map_err(|e| Error::io(format!("chmod {}", path.display()), e))
}

fn link_or_copy(source: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| Error::io(format!("create {}", parent.display()), e))?;
    }
    if dest.symlink_metadata().is_ok() {
        let _ = fs::remove_file(dest);
    }
    let absolute = fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    if std::os::unix::fs::symlink(&absolute, dest).is_err() {
        fs::copy(&absolute, dest).map_err(|e| {
            Error::io(
                format!("copy {} -> {}", absolute.display(), dest.display()),
                e,
            )
        })?;
    }
    Ok(())
}

fn sorted_child_dirs(dir: &Path) -> Vec<PathBuf> {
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

fn sorted_child_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    files
}

fn find_file_named(root: &Path, name: &str, max_depth: usize) -> Option<PathBuf> {
    let mut queue = VecDeque::from([(root.to_path_buf(), 0usize)]);
    while let Some((dir, depth)) = queue.pop_front() {
        for file in sorted_child_files(&dir) {
            if file.file_name().and_then(|n| n.to_str()) == Some(name) {
                return Some(file);
            }
        }
        if depth >= max_depth {
            continue;
        }
        for child in sorted_child_dirs(&dir) {
            queue.push_back((child, depth + 1));
        }
    }
    None
}

fn install_dxvk_component(
    paths: &DeckPaths,
    root: &Path,
    name: &str,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    let dest = paths.dxvk_dir().join(name);
    replace_dir(&dest)?;
    copy_dir_all(root, &dest)?;
    normalize_dxvk(&dest)?;
    log(&format!("installed dxvk '{}' -> {}", name, dest.display()));
    Ok(InstalledComponent {
        kind: HubKind::Dxvk,
        name: name.to_string(),
        path: dest,
    })
}

fn normalize_dxvk(dest: &Path) -> Result<()> {
    for (source_sub, target_sub) in [("system32", "x64"), ("syswow64", "x32")] {
        let source = dest.join(source_sub);
        if source.is_dir() {
            let target = dest.join(target_sub);
            copy_dir_all(&source, &target)?;
        }
    }
    Ok(())
}

fn install_vkd3d_component(
    paths: &DeckPaths,
    root: &Path,
    name: &str,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    let dest = vkd3d_dir(paths).join(name);
    replace_dir(&dest)?;
    copy_dir_all(root, &dest)?;
    normalize_vkd3d(&dest)?;
    log(&format!("installed vkd3d '{}' -> {}", name, dest.display()));
    Ok(InstalledComponent {
        kind: HubKind::Dxvk,
        name: name.to_string(),
        path: dest,
    })
}

fn normalize_vkd3d(dest: &Path) -> Result<()> {
    let flat: Vec<PathBuf> = sorted_child_files(dest)
        .into_iter()
        .filter(|path| {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            name.starts_with("d3d12") && name.ends_with(".dll")
        })
        .collect();
    if flat.is_empty() {
        return Ok(());
    }
    for sub in ["system32", "syswow64"] {
        let target_dir = dest.join(sub);
        fs::create_dir_all(&target_dir)
            .map_err(|e| Error::io(format!("create {}", target_dir.display()), e))?;
        for dll in &flat {
            if let Some(file_name) = dll.file_name() {
                let target = target_dir.join(file_name);
                fs::copy(dll, &target).map_err(|e| {
                    Error::io(format!("copy {} -> {}", dll.display(), target.display()), e)
                })?;
            }
        }
    }
    Ok(())
}

fn install_translator_component(
    paths: &DeckPaths,
    root: &Path,
    name: &str,
    profile: Option<&WcpProfile>,
    kind: WcpKind,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    let dest = translators_dir(paths).join(name);
    replace_dir(&dest)?;
    copy_dir_all(root, &dest)?;

    let mut box64_source: Option<PathBuf> = None;
    if let Some(profile) = profile {
        for file in &profile.files {
            let target = file.target.to_ascii_lowercase();
            if target.contains("${bindir}/box64") {
                let source = root.join(file.source.trim_start_matches('/'));
                if source.is_file() {
                    box64_source = Some(source);
                    break;
                }
            }
        }
    }
    if box64_source.is_none() && matches!(kind, WcpKind::Box64 | WcpKind::WowBox64) {
        box64_source = find_file_named(root, "box64", 4);
    }
    if let Some(source) = box64_source {
        let target = dest.join("box64");
        if source != target {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| Error::io(format!("create {}", parent.display()), e))?;
            }
            fs::copy(&source, &target).map_err(|e| {
                Error::io(
                    format!("copy {} -> {}", source.display(), target.display()),
                    e,
                )
            })?;
        }
        make_executable(&target)?;
        log(&format!("installed box64 binary -> {}", target.display()));
    }

    log(&format!(
        "installed translator '{}' -> {}",
        name,
        dest.display()
    ));
    Ok(InstalledComponent {
        kind: HubKind::Runner,
        name: name.to_string(),
        path: dest,
    })
}

fn is_runner_root(dir: &Path) -> bool {
    [
        "bin/wine",
        "bin/wine64",
        "files/bin/wine",
        "files/bin/wine64",
        "dist/bin/wine",
        "dist/bin/wine64",
        "wine",
        "wine64",
    ]
    .iter()
    .any(|relative| dir.join(relative).is_file())
}

fn find_runner_root(root: &Path, max_depth: usize) -> Option<PathBuf> {
    let mut queue = VecDeque::from([(root.to_path_buf(), 0usize)]);
    while let Some((dir, depth)) = queue.pop_front() {
        if is_runner_root(&dir) {
            return Some(dir);
        }
        if depth >= max_depth {
            continue;
        }
        for child in sorted_child_dirs(&dir) {
            queue.push_back((child, depth + 1));
        }
    }
    None
}

fn install_runner_component(
    paths: &DeckPaths,
    root: &Path,
    name: &str,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    let runner_root = find_runner_root(root, 4).ok_or_else(|| {
        Error::Driver(format!(
            "no Wine runner binary (bin/wine, wine or wine64) found in {}",
            root.display()
        ))
    })?;
    let dest = paths.runners_dir().join(name);
    replace_dir(&dest)?;
    copy_dir_all(&runner_root, &dest)?;
    ensure_runner_binaries(&dest)?;
    log(&format!(
        "installed runner '{}' -> {}",
        name,
        dest.display()
    ));
    Ok(InstalledComponent {
        kind: HubKind::Runner,
        name: name.to_string(),
        path: dest,
    })
}

fn ensure_runner_binaries(dest: &Path) -> Result<()> {
    let wine_candidates = [
        dest.join("bin/wine"),
        dest.join("wine"),
        dest.join("wine64"),
        dest.join("bin/wine64"),
        dest.join("files/bin/wine"),
        dest.join("files/bin/wine64"),
        dest.join("dist/bin/wine"),
    ];
    let mut chosen_wine: Option<PathBuf> = None;
    for candidate in &wine_candidates {
        if candidate.is_file() {
            make_executable(candidate)?;
            if chosen_wine.is_none() {
                chosen_wine = Some(candidate.clone());
            }
        }
    }
    if let Some(wine) = chosen_wine {
        let bin_wine = dest.join("bin/wine");
        if !bin_wine.is_file() {
            link_or_copy(&wine, &bin_wine)?;
            make_executable(&bin_wine)?;
        }
    }

    let wineserver_candidates = [
        dest.join("bin/wineserver"),
        dest.join("wineserver"),
        dest.join("files/bin/wineserver"),
        dest.join("dist/bin/wineserver"),
    ];
    let mut chosen_server: Option<PathBuf> = None;
    for candidate in &wineserver_candidates {
        if candidate.is_file() {
            make_executable(candidate)?;
            if chosen_server.is_none() {
                chosen_server = Some(candidate.clone());
            }
        }
    }
    if let Some(server) = chosen_server {
        let bin_server = dest.join("bin/wineserver");
        if !bin_server.is_file() {
            link_or_copy(&server, &bin_server)?;
            make_executable(&bin_server)?;
        }
    }
    Ok(())
}

fn is_driver_dir(dir: &Path) -> bool {
    let has_meta = dir.join("meta.json").is_file();
    let mut has_top_vulkan = false;
    let mut has_top_dot_vulkan = false;
    for file in sorted_child_files(dir) {
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if is_vulkan_library_name(&name) {
            has_top_vulkan = true;
        }
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("vulkan") && lower.ends_with(".so") {
            has_top_dot_vulkan = true;
        }
    }
    if has_meta && has_top_dot_vulkan {
        return true;
    }
    if has_top_vulkan {
        return true;
    }
    let lib = dir.join("lib");
    lib.is_dir()
        && sorted_child_files(&lib).iter().any(|file| {
            file.file_name()
                .map(|n| is_vulkan_library_name(&n.to_string_lossy()))
                .unwrap_or(false)
        })
}

fn find_driver_dir(root: &Path, max_depth: usize) -> Option<PathBuf> {
    let mut queue = VecDeque::from([(root.to_path_buf(), 0usize)]);
    while let Some((dir, depth)) = queue.pop_front() {
        if is_driver_dir(&dir) {
            return Some(dir);
        }
        if depth >= max_depth {
            continue;
        }
        for child in sorted_child_dirs(&dir) {
            queue.push_back((child, depth + 1));
        }
    }
    None
}

fn install_driver_component(
    paths: &DeckPaths,
    root: &Path,
    name: &str,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    let source = find_driver_dir(root, 6).ok_or_else(|| {
        Error::Driver(format!(
            "no Vulkan driver (meta.json + vulkan.*.so or libvulkan_*.so) found in {}",
            root.display()
        ))
    })?;
    let profile = import_driver(paths, name, &source, true)?;
    log(&format!("installed driver '{}'", name));
    Ok(InstalledComponent {
        kind: HubKind::Driver,
        name: name.to_string(),
        path: profile.path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxvk::load_dxvk;
    use crate::runners::which;

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn parse_profile_accepts_winlator_json() {
        let profile = parse_profile(
            r#"{
                "type": "DXVK",
                "versionName": "DXVK 2.4.1",
                "versionCode": 241,
                "description": "Direct3D",
                "files": [
                    {"source": "system32/d3d11.dll", "target": "${system32}/d3d11.dll"}
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(profile.content_type.as_deref(), Some("DXVK"));
        assert_eq!(profile.version_name.as_deref(), Some("DXVK 2.4.1"));
        assert_eq!(
            profile.version_code.as_ref().and_then(|v| v.as_i64()),
            Some(241)
        );
        assert_eq!(profile.description.as_deref(), Some("Direct3D"));
        assert_eq!(profile.files.len(), 1);
        assert_eq!(profile.files[0].target, "${system32}/d3d11.dll");

        let aliases = parse_profile(r#"{"type":"Box64","verName":"Box64","verCode":"7"}"#).unwrap();
        assert_eq!(aliases.version_name.as_deref(), Some("Box64"));
        assert_eq!(
            aliases.version_code.as_ref().and_then(|v| v.as_str()),
            Some("7")
        );
    }

    #[test]
    fn wcp_kind_maps_types() {
        assert_eq!(wcp_kind("DXVK"), WcpKind::Dxvk);
        assert_eq!(wcp_kind("dxvk"), WcpKind::Dxvk);
        assert_eq!(wcp_kind("D7VK"), WcpKind::D7vk);
        assert_eq!(wcp_kind("VKD3D"), WcpKind::Vkd3d);
        assert_eq!(wcp_kind("vkd3d-proton"), WcpKind::Vkd3d);
        assert_eq!(wcp_kind("Box64"), WcpKind::Box64);
        assert_eq!(wcp_kind("WOWBox64"), WcpKind::WowBox64);
        assert_eq!(wcp_kind("FEXCore"), WcpKind::FexCore);
        assert_eq!(wcp_kind("Wine"), WcpKind::Wine);
        assert_eq!(wcp_kind("Proton"), WcpKind::Proton);
        assert_eq!(wcp_kind("Turnip"), WcpKind::Driver);
        assert_eq!(wcp_kind("GPU"), WcpKind::Driver);
        assert_eq!(wcp_kind("Adreno"), WcpKind::Driver);
        assert_eq!(wcp_kind("Driver"), WcpKind::Driver);
        assert_eq!(wcp_kind("Mystery"), WcpKind::Other);
    }

    #[test]
    fn extract_and_install_dxvk_wcp() {
        if which("tar").is_none() || which("zstd").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        write(
            &work.join("profile.json"),
            br#"{
            "type": "DXVK",
            "versionName": "DXVK 2.4.1",
            "versionCode": 241,
            "files": []
        }"#,
        );
        write(&work.join("system32/d3d11.dll"), b"x64-dll");
        write(&work.join("syswow64/d3d11.dll"), b"x32-dll");

        let tar_path = tmp.path().join("dxvk.tar");
        let status = Command::new("tar")
            .arg("-cf")
            .arg(&tar_path)
            .arg("-C")
            .arg(&work)
            .arg(".")
            .status()
            .unwrap();
        assert!(status.success());
        let archive = tmp.path().join("dxvk.wcp.zst");
        let status = Command::new("zstd")
            .args(["-q", "-f", "-o"])
            .arg(&archive)
            .arg(&tar_path)
            .status()
            .unwrap();
        assert!(status.success());

        let paths = DeckPaths::new(tmp.path().join("deck"));
        let mut logs = Vec::new();
        let installed = install_wcp(&paths, &archive, None, None, &mut |line| {
            logs.push(line.to_string())
        })
        .unwrap();
        assert_eq!(installed.kind, HubKind::Dxvk);
        assert_eq!(installed.name, "dxvk-2.4.1");
        let dest = paths.dxvk_dir().join("dxvk-2.4.1");
        assert!(dest.join("profile.json").is_file());
        assert!(dest.join("x64/d3d11.dll").is_file());
        assert!(dest.join("x32/d3d11.dll").is_file());
        let profile = load_dxvk(&paths.dxvk_dir(), "dxvk-2.4.1").unwrap();
        assert!(profile.x64_dir.unwrap().ends_with("x64"));
        assert!(profile.x32_dir.unwrap().ends_with("x32"));
        assert!(logs.iter().any(|line| line.contains("installed dxvk")));
    }

    #[test]
    fn install_extracted_vkd3d_routes_to_vkd3d_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let extracted = tmp.path().join("extracted");
        write(
            &extracted.join("profile.json"),
            br#"{"type":"VKD3D","versionName":"VKD3D Proton 3.0"}"#,
        );
        write(&extracted.join("system32/d3d12.dll"), b"vkd3d-64");
        write(&extracted.join("syswow64/d3d12.dll"), b"vkd3d-32");
        write(&extracted.join("d3d12core.dll"), b"net-64");

        let paths = DeckPaths::new(tmp.path().join("deck"));
        let mut logs = Vec::new();
        let installed = install_extracted(&paths, &extracted, None, None, &mut |line| {
            logs.push(line.to_string())
        })
        .unwrap();
        assert_eq!(installed.kind, HubKind::Dxvk);
        assert_eq!(installed.name, "vkd3d-proton-3.0");
        let dest = vkd3d_dir(&paths).join("vkd3d-proton-3.0");
        assert_eq!(installed.path, dest);
        assert!(dest.join("system32/d3d12.dll").is_file());
        assert!(dest.join("syswow64/d3d12.dll").is_file());
        assert!(dest.join("system32/d3d12core.dll").is_file());
        assert!(dest.join("profile.json").is_file());
        assert!(logs.iter().any(|line| line.contains("installed vkd3d")));
    }

    #[test]
    fn install_extracted_translator_routes_to_translators() {
        let tmp = tempfile::tempdir().unwrap();
        let extracted = tmp.path().join("extracted");
        write(
            &extracted.join("profile.json"),
            br#"{"type":"Box64","versionName":"Box64 0.3.6"}"#,
        );
        write(&extracted.join("box64"), b"#!/bin/sh\n");
        write(&extracted.join("wowbox64.dll"), b"dll");

        let paths = DeckPaths::new(tmp.path().join("deck"));
        let mut logs = Vec::new();
        let installed = install_extracted(&paths, &extracted, None, None, &mut |line| {
            logs.push(line.to_string())
        })
        .unwrap();
        assert_eq!(installed.kind, HubKind::Runner);
        assert_eq!(installed.name, "box64-0.3.6");
        let dest = translators_dir(&paths).join("box64-0.3.6");
        assert_eq!(installed.path, dest);
        assert!(dest.join("box64").is_file());
        assert!(dest.join("wowbox64.dll").is_file());
        let mode = fs::metadata(dest.join("box64"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
        assert!(logs
            .iter()
            .any(|line| line.contains("installed translator")));

        let fex = tmp.path().join("fex");
        write(
            &fex.join("profile.json"),
            br#"{"type":"FEXCore","versionName":"FEX 1.0"}"#,
        );
        write(&fex.join("aarch64-unix/libwow64fex.so"), b"so");
        let installed = install_extracted(&paths, &fex, None, None, &mut |_| {}).unwrap();
        assert_eq!(installed.name, "fex-1.0");
        assert!(translators_dir(&paths)
            .join("fex-1.0/aarch64-unix/libwow64fex.so")
            .is_file());
    }

    #[test]
    fn install_extracted_driver_zip_imports_driver() {
        if which("zip").is_none() || which("unzip").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        write(
            &work.join("meta.json"),
            br#"{"name":"turnip","libraryName":"vulkan.purple.so"}"#,
        );
        write(&work.join("vulkan.purple.so"), b"not-really-elf");
        let archive = tmp.path().join("turnip.adpkg");
        let status = Command::new("zip")
            .arg("-qr")
            .arg(&archive)
            .arg(".")
            .current_dir(&work)
            .status()
            .unwrap();
        assert!(status.success());

        let paths = DeckPaths::new(tmp.path().join("deck"));
        let mut logs = Vec::new();
        let installed = install_wcp(&paths, &archive, Some("turnip-test"), None, &mut |line| {
            logs.push(line.to_string())
        })
        .unwrap();
        assert_eq!(installed.kind, HubKind::Driver);
        assert_eq!(installed.name, "turnip-test");
        let driver_dir = paths.drivers_dir().join("turnip-test");
        assert_eq!(installed.path, driver_dir);
        assert!(driver_dir.join("icd.json").is_file());
        assert!(driver_dir.join("lib/vulkan.purple.so").is_file());
        assert!(logs
            .iter()
            .any(|line| line.contains("installed driver 'turnip-test'")));
    }
}
