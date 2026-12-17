//! DXVK / VKD3D-Proton DLL switching.
//!
//! Before every launch TermuxDeck points the container's `system32` and
//! `syswow64` at the DLLs of the selected DXVK build. A marker file records
//! which DLLs TermuxDeck owns, so switching builds replaces exactly those
//! files and never touches unrelated system DLLs.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::models::{validate_id, ContainerInfo, DxvkProfile};
use crate::paths::DeckPaths;
use crate::util::{atomic_write, copy_dir_all, list_dirs, now_unix, remove_file_if_exists};

/// Marker written at the root of the Wine prefix.
pub const MARKER_FILE: &str = ".tdeck-dxvk.toml";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DxvkMarker {
    #[serde(default)]
    profile: String,
    #[serde(default)]
    dlls: Vec<String>,
    #[serde(default)]
    generated_at: u64,
}

/// What a sync did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DxvkSyncReport {
    pub profile: String,
    pub changed: bool,
    pub installed: Vec<String>,
    pub removed: Vec<String>,
    pub x64: bool,
    pub x32: bool,
}

fn has_dlls(dir: &Path) -> bool {
    !collect_dlls(dir).is_empty()
}

fn collect_dlls(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dlls: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("dll"))
                    .unwrap_or(false)
        })
        .collect();
    dlls.sort();
    dlls
}

/// Find the 64-bit and 32-bit DLL directories of a release.
pub fn load_dxvk(dxvk_dir: &Path, name: &str) -> Result<DxvkProfile> {
    validate_id(name, "dxvk")?;
    let path = dxvk_dir.join(name);
    if !path.is_dir() {
        return Err(Error::NotFound {
            kind: "dxvk",
            name: name.to_string(),
        });
    }
    let x64_dir = ["x64", "x86_64", "system32"]
        .iter()
        .map(|sub| path.join(sub))
        .find(|dir| has_dlls(dir))
        .or_else(|| has_dlls(&path).then(|| path.clone()));
    let x32_dir = ["x32", "x86", "win32", "syswow64"]
        .iter()
        .map(|sub| path.join(sub))
        .find(|dir| has_dlls(dir));
    Ok(DxvkProfile {
        name: name.to_string(),
        path,
        x64_dir,
        x32_dir,
    })
}

pub fn scan_dxvk(dxvk_dir: &Path) -> Vec<DxvkProfile> {
    list_dirs(dxvk_dir)
        .into_iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy().to_string();
            load_dxvk(dxvk_dir, &name).ok()
        })
        .collect()
}

/// Copy a DXVK / VKD3D-Proton tree into `dxvk/<name>` and verify it has
/// 64-bit DLLs.
///
/// Existing releases are only replaced with `force`. A source without a
/// 64-bit DLL directory is copied, rejected, then removed again.
pub fn import_dxvk(
    paths: &DeckPaths,
    name: &str,
    source: &Path,
    force: bool,
) -> Result<DxvkProfile> {
    validate_id(name, "dxvk")?;
    if !source.is_dir() {
        return Err(Error::Driver(format!(
            "dxvk source is not a directory: {}",
            source.display()
        )));
    }
    paths.ensure_layout()?;
    let target = paths.dxvk_dir().join(name);
    if target.exists() {
        if !force {
            return Err(Error::Driver(format!(
                "dxvk '{name}' already exists (use --force to replace)"
            )));
        }
        fs::remove_dir_all(&target)
            .map_err(|e| Error::io(format!("remove {}", target.display()), e))?;
    }
    copy_dir_all(source, &target)?;
    match load_dxvk(&paths.dxvk_dir(), name) {
        Ok(profile) if profile.x64_dir.is_some() => Ok(profile),
        Ok(_) => {
            let _ = fs::remove_dir_all(&target);
            Err(Error::Driver(format!(
                "dxvk '{name}' has no 64-bit DLL directory"
            )))
        }
        Err(err) => {
            let _ = fs::remove_dir_all(&target);
            Err(err)
        }
    }
}

fn marker_path(container: &ContainerInfo) -> PathBuf {
    container.path.join(MARKER_FILE)
}

fn read_marker(container: &ContainerInfo) -> Option<DxvkMarker> {
    let text = fs::read_to_string(marker_path(container)).ok()?;
    toml::from_str(&text).ok()
}

/// Put `source` into `target_dir` as a symlink, falling back to a copy when
/// the filesystem refuses symlinks.
fn install_dll(source: &Path, target_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(target_dir)
        .map_err(|e| Error::io(format!("create {}", target_dir.display()), e))?;
    let name = source
        .file_name()
        .ok_or_else(|| Error::Driver(format!("invalid DLL path {}", source.display())))?;
    let target = target_dir.join(name);
    remove_file_if_exists(&target)?;
    let absolute = fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    if std::os::unix::fs::symlink(&absolute, &target).is_err() {
        fs::copy(&absolute, &target).map_err(|e| {
            Error::io(
                format!("copy {} -> {}", absolute.display(), target.display()),
                e,
            )
        })?;
    }
    Ok(target)
}

/// Compare the marker with the expected DLL set and verify every target exists.
fn already_synced(container: &ContainerInfo, profile: &DxvkProfile, marker: &DxvkMarker) -> bool {
    if marker.profile != profile.name {
        return false;
    }
    let mut expected = BTreeSet::new();
    if let Some(dir) = &profile.x64_dir {
        for dll in collect_dlls(dir) {
            expected.insert((
                "system32",
                dll.file_name().unwrap().to_string_lossy().to_string(),
            ));
        }
    }
    if container.syswow64().is_dir() {
        if let Some(dir) = &profile.x32_dir {
            for dll in collect_dlls(dir) {
                expected.insert((
                    "syswow64",
                    dll.file_name().unwrap().to_string_lossy().to_string(),
                ));
            }
        }
    }
    !expected.is_empty()
        && expected.iter().all(|(sub, name)| {
            container
                .path
                .join("drive_c/windows")
                .join(sub)
                .join(name)
                .exists()
        })
}

/// Install the selected DXVK build into a container.
///
/// With `force = false` an up-to-date prefix is left untouched. Returns a
/// report describing what changed so the UI can log it.
pub fn sync_dxvk(
    container: &ContainerInfo,
    profile: &DxvkProfile,
    force: bool,
) -> Result<DxvkSyncReport> {
    let system32 = container.system32();
    if !system32.is_dir() {
        fs::create_dir_all(&system32)
            .map_err(|e| Error::io(format!("create {}", system32.display()), e))?;
    }
    let syswow64 = container.syswow64();
    let wow64 = syswow64.is_dir();

    let x64_sources = profile
        .x64_dir
        .as_deref()
        .map(collect_dlls)
        .unwrap_or_default();
    if x64_sources.is_empty() {
        return Err(Error::Driver(format!(
            "DXVK '{}' has no 64-bit DLLs",
            profile.name
        )));
    }

    let marker = read_marker(container).unwrap_or_default();
    if !force && already_synced(container, profile, &marker) {
        return Ok(DxvkSyncReport {
            profile: profile.name.clone(),
            changed: false,
            installed: marker.dlls,
            removed: Vec::new(),
            x64: true,
            x32: wow64 && profile.x32_dir.is_some(),
        });
    }

    // Remove only DLLs that a previous TermuxDeck sync installed.
    let mut removed = Vec::new();
    for name in &marker.dlls {
        for dir in [&system32, &syswow64] {
            let target = dir.join(name);
            if target.symlink_metadata().is_ok() {
                remove_file_if_exists(&target)?;
                removed.push(name.clone());
            }
        }
    }

    let mut installed = BTreeSet::new();
    for source in &x64_sources {
        let name = source.file_name().unwrap().to_string_lossy().to_string();
        install_dll(source, &system32)?;
        installed.insert(name);
    }
    if wow64 {
        if let Some(x32_dir) = &profile.x32_dir {
            for source in collect_dlls(x32_dir) {
                let name = source.file_name().unwrap().to_string_lossy().to_string();
                install_dll(&source, &syswow64)?;
                installed.insert(name);
            }
        }
    }

    let new_marker = DxvkMarker {
        profile: profile.name.clone(),
        dlls: installed.iter().cloned().collect(),
        generated_at: now_unix(),
    };
    let text = toml::to_string_pretty(&new_marker).map_err(|source| Error::TomlSer {
        path: marker_path(container),
        source,
    })?;
    atomic_write(&marker_path(container), text)?;

    removed.sort();
    removed.dedup();
    Ok(DxvkSyncReport {
        profile: profile.name.clone(),
        changed: true,
        installed: installed.into_iter().collect(),
        removed,
        x64: true,
        x32: wow64 && profile.x32_dir.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::containers::create_container;
    use crate::paths::DeckPaths;
    use crate::WineArch;

    fn make_release(root: &Path, name: &str, marker: &str) {
        let release = root.join(name);
        fs::create_dir_all(release.join("x64")).unwrap();
        fs::create_dir_all(release.join("x32")).unwrap();
        fs::write(release.join("x64/d3d11.dll"), marker).unwrap();
        fs::write(release.join("x64/dxgi.dll"), marker).unwrap();
        fs::write(release.join("x32/d3d11.dll"), marker).unwrap();
    }

    fn container(tmp: &Path) -> (DeckPaths, ContainerInfo) {
        let paths = DeckPaths::new(tmp.join("deck"));
        paths.ensure_layout().unwrap();
        let info = create_container(&paths, "game", WineArch::Win64).unwrap();
        (paths, info)
    }

    #[test]
    fn scans_windows_system_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let release = tmp.path().join("wcp");
        fs::create_dir_all(release.join("system32")).unwrap();
        fs::create_dir_all(release.join("syswow64")).unwrap();
        fs::write(release.join("system32/d3d11.dll"), b"one").unwrap();
        fs::write(release.join("syswow64/ddraw.dll"), b"two").unwrap();

        let profile = load_dxvk(tmp.path(), "wcp").unwrap();
        assert!(profile.x64_dir.unwrap().ends_with("system32"));
        assert!(profile.x32_dir.unwrap().ends_with("syswow64"));
    }

    #[test]
    fn scans_release_layout() {
        let tmp = tempfile::tempdir().unwrap();
        make_release(tmp.path(), "2.5.3", "one");
        let profile = load_dxvk(tmp.path(), "2.5.3").unwrap();
        assert!(profile.x64_dir.unwrap().ends_with("x64"));
        assert!(profile.x32_dir.unwrap().ends_with("x32"));
        assert_eq!(scan_dxvk(tmp.path()).len(), 1);
    }

    #[test]
    fn installs_symlinks_and_writes_marker() {
        let tmp = tempfile::tempdir().unwrap();
        make_release(tmp.path(), "2.5.3", "v1");
        let (_, info) = container(tmp.path());
        let profile = load_dxvk(tmp.path(), "2.5.3").unwrap();

        let report = sync_dxvk(&info, &profile, false).unwrap();
        assert!(report.changed);
        assert!(report.x64);
        assert!(report.x32);
        assert_eq!(report.installed, vec!["d3d11.dll", "dxgi.dll"]);

        let d3d11 = info.system32().join("d3d11.dll");
        assert!(d3d11.exists());
        let target = fs::read_link(&d3d11).unwrap();
        assert!(target.ends_with("2.5.3/x64/d3d11.dll"));
        assert!(info.syswow64().join("d3d11.dll").exists());
        assert!(marker_path(&info).is_file());
    }

    #[test]
    fn second_sync_is_a_no_op() {
        let tmp = tempfile::tempdir().unwrap();
        make_release(tmp.path(), "2.5.3", "v1");
        let (_, info) = container(tmp.path());
        let profile = load_dxvk(tmp.path(), "2.5.3").unwrap();
        sync_dxvk(&info, &profile, false).unwrap();

        let report = sync_dxvk(&info, &profile, false).unwrap();
        assert!(!report.changed);
        assert!(report.removed.is_empty());
    }

    #[test]
    fn switching_release_replaces_managed_dlls() {
        let tmp = tempfile::tempdir().unwrap();
        make_release(tmp.path(), "2.4", "old");
        make_release(tmp.path(), "2.5.3", "new");
        let (_, info) = container(tmp.path());
        let old = load_dxvk(tmp.path(), "2.4").unwrap();
        let new = load_dxvk(tmp.path(), "2.5.3").unwrap();

        sync_dxvk(&info, &old, false).unwrap();
        let report = sync_dxvk(&info, &new, false).unwrap();
        assert!(report.changed);
        assert_eq!(report.removed, vec!["d3d11.dll", "dxgi.dll"]);
        let target = fs::read_link(info.system32().join("d3d11.dll")).unwrap();
        assert!(target.ends_with("2.5.3/x64/d3d11.dll"));
    }

    #[test]
    fn missing_dll_triggers_resync() {
        let tmp = tempfile::tempdir().unwrap();
        make_release(tmp.path(), "2.5.3", "v1");
        let (_, info) = container(tmp.path());
        let profile = load_dxvk(tmp.path(), "2.5.3").unwrap();
        sync_dxvk(&info, &profile, false).unwrap();
        fs::remove_file(info.system32().join("dxgi.dll")).unwrap();
        assert!(sync_dxvk(&info, &profile, false).unwrap().changed);
    }

    #[test]
    fn rejects_release_without_64_bit_dlls() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("empty")).unwrap();
        let (_, info) = container(tmp.path());
        let profile = load_dxvk(tmp.path(), "empty").unwrap();
        assert!(sync_dxvk(&info, &profile, false).is_err());
    }

    #[test]
    fn import_dxvk_copies_a_release_with_64_bit_dlls() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        let source = tmp.path().join("incoming");
        make_release(tmp.path(), "incoming", "v1");

        let profile = import_dxvk(&paths, "2.5.3", &source, false).unwrap();
        assert!(profile.x64_dir.is_some());
        assert!(paths.dxvk_dir().join("2.5.3/x64/d3d11.dll").is_file());

        assert!(import_dxvk(&paths, "2.5.3", &source, false).is_err());
        import_dxvk(&paths, "2.5.3", &source, true).unwrap();
    }

    #[test]
    fn import_dxvk_rejects_and_removes_release_without_dlls() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        let source = tmp.path().join("incoming-empty");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("README"), b"nothing").unwrap();

        assert!(import_dxvk(&paths, "empty", &source, false).is_err());
        assert!(!paths.dxvk_dir().join("empty").exists());
    }
}
