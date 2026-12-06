//! Wine prefix (`WINEPREFIX`) management under `containers/`.
//!
//! Every container is an independent prefix. Games may share one, or each get
//! its own; TermuxDeck only ever scaffolds the directory and lets Wine own the
//! registry. A small `.tdeck-container.toml` records the architecture.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::models::{validate_id, ContainerInfo, GameConfig, WineArch};
use crate::paths::DeckPaths;
use crate::util::{ensure_symlink, list_dirs, now_unix};

/// Metadata file written at the root of every container.
pub const META_FILE: &str = ".tdeck-container.toml";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ContainerMeta {
    #[serde(default)]
    arch: WineArch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wine_version: Option<String>,
    #[serde(default)]
    created_at: u64,
}

/// Create a prefix skeleton, or return the existing one unchanged.
pub fn create_container(
    paths: &DeckPaths,
    name: &str,
    arch: WineArch,
) -> Result<ContainerInfo> {
    validate_id(name, "container")?;
    let path = paths.containers_dir().join(name);
    if path.join("drive_c/windows").is_dir() || path.join(META_FILE).is_file() {
        return load_container(paths, name);
    }

    paths.ensure_layout()?;
    for dir in [
        path.join("drive_c/windows/system32"),
        path.join("drive_c/windows"),
        path.join("drive_c/users/Public"),
        path.join("dosdevices"),
    ] {
        fs::create_dir_all(&dir)
            .map_err(|e| Error::io(format!("create {}", dir.display()), e))?;
    }
    if arch == WineArch::Win64 {
        fs::create_dir_all(path.join("drive_c/windows/syswow64"))
            .map_err(|e| Error::io(format!("create {}", path.join("drive_c/windows/syswow64").display()), e))?;
    }
    ensure_symlink(Path::new("../drive_c"), &path.join("dosdevices/c:"))?;
    ensure_symlink(Path::new("../drive_c"), &path.join("dosdevices/d:"))?;

    let meta = ContainerMeta {
        arch,
        wine_version: None,
        created_at: now_unix(),
    };
    write_meta(&path, &meta)?;
    load_container(paths, name)
}

fn write_meta(path: &Path, meta: &ContainerMeta) -> Result<()> {
    let text = toml::to_string_pretty(meta).map_err(|source| Error::TomlSer {
        path: path.join(META_FILE),
        source,
    })?;
    crate::util::atomic_write(&path.join(META_FILE), text)
}

fn read_meta(path: &Path) -> Option<ContainerMeta> {
    let file = path.join(META_FILE);
    let text = fs::read_to_string(file).ok()?;
    toml::from_str(&text).ok()
}

fn infer_arch(path: &Path) -> WineArch {
    if path.join("drive_c/windows/syswow64").is_dir() {
        WineArch::Win64
    } else {
        WineArch::Win32
    }
}

/// Load one existing container.
pub fn load_container(paths: &DeckPaths, name: &str) -> Result<ContainerInfo> {
    validate_id(name, "container")?;
    let path = paths.containers_dir().join(name);
    if !path.is_dir() {
        return Err(Error::NotFound {
            kind: "container",
            name: name.to_string(),
        });
    }
    let meta = read_meta(&path);
    let arch = meta
        .as_ref()
        .map(|m| m.arch)
        .unwrap_or_else(|| infer_arch(&path));
    Ok(ContainerInfo {
        name: name.to_string(),
        path,
        arch,
        wine_version: meta.and_then(|m| m.wine_version),
        game_count: 0,
    })
}

/// Every container, with the number of game profiles that use it.
pub fn scan_containers(paths: &DeckPaths, games: &[GameConfig]) -> Vec<ContainerInfo> {
    let mut containers: Vec<ContainerInfo> = list_dirs(&paths.containers_dir())
        .into_iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy().to_string();
            let mut info = load_container(paths, &name).ok()?;
            info.game_count = games.iter().filter(|g| g.container == info.name).count();
            Some(info)
        })
        .collect();
    containers.sort_by(|a, b| a.name.cmp(&b.name));
    containers
}

/// Ensure a prefix exists before launch.
pub fn ensure_container(
    paths: &DeckPaths,
    name: &str,
    arch: WineArch,
) -> Result<ContainerInfo> {
    let path = paths.containers_dir().join(name);
    if path.is_dir() {
        load_container(paths, name)
    } else {
        create_container(paths, name, arch)
    }
}

/// Update the recorded Wine version after a runner has booted the prefix.
pub fn set_wine_version(paths: &DeckPaths, name: &str, version: &str) -> Result<()> {
    let info = load_container(paths, name)?;
    let mut meta = read_meta(&info.path).unwrap_or(ContainerMeta {
        arch: info.arch,
        wine_version: None,
        created_at: now_unix(),
    });
    meta.wine_version = Some(version.to_string());
    write_meta(&info.path, &meta)
}

/// Path of a container, without checking that it exists.
pub fn container_path(paths: &DeckPaths, name: &str) -> PathBuf {
    paths.containers_dir().join(name)
}

/// Does this directory look like a Wine prefix?
pub fn looks_like_prefix(path: &Path) -> bool {
    path.join("drive_c").is_dir() || path.join("system.reg").is_file()
}

/// Delete a container directory.
///
/// Refuses to remove a prefix that any game profile still references unless
/// `force` is set. Returns [`Error::NotFound`] when the container is absent.
pub fn delete_container(
    paths: &DeckPaths,
    name: &str,
    force: bool,
    games: &[GameConfig],
) -> Result<()> {
    let info = load_container(paths, name)?;
    if !force {
        let users: Vec<&str> = games
            .iter()
            .filter(|game| game.container == name)
            .map(|game| game.id.as_str())
            .collect();
        if !users.is_empty() {
            return Err(Error::Container(format!(
                "container '{name}' is used by game(s) {} (use --force to delete)",
                users.join(", ")
            )));
        }
    }
    fs::remove_dir_all(&info.path)
        .map_err(|e| Error::io(format!("remove {}", info.path.display()), e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_wow64_prefix_scaffold() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "witcher", WineArch::Win64).unwrap();

        assert!(info.path.join("drive_c/windows/system32").is_dir());
        assert!(info.path.join("drive_c/windows/syswow64").is_dir());
        assert!(info.path.join(META_FILE).is_file());
        assert_eq!(
            fs::read_link(info.path.join("dosdevices/c:")).unwrap(),
            PathBuf::from("../drive_c")
        );
        assert_eq!(info.arch, WineArch::Win64);
    }

    #[test]
    fn create_is_idempotent_and_keeps_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        create_container(&paths, "shared", WineArch::Win64).unwrap();
        set_wine_version(&paths, "shared", "9.0").unwrap();

        let again = create_container(&paths, "shared", WineArch::Win32).unwrap();
        assert_eq!(again.arch, WineArch::Win64);
        assert_eq!(again.wine_version.as_deref(), Some("9.0"));
    }

    #[test]
    fn scan_counts_games_per_container() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        create_container(&paths, "a", WineArch::Win64).unwrap();
        create_container(&paths, "b", WineArch::Win32).unwrap();
        let mut one = GameConfig::sample("one");
        one.container = "a".into();
        let mut two = GameConfig::sample("two");
        two.container = "a".into();
        let containers = scan_containers(&paths, &[one, two]);
        assert_eq!(containers.len(), 2);
        assert_eq!(containers[0].game_count, 2);
        assert_eq!(containers[1].game_count, 0);
        assert_eq!(containers[1].arch, WineArch::Win32);
    }

    #[test]
    fn rejects_unknown_container() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        match load_container(&paths, "ghost").unwrap_err() {
            Error::NotFound { kind, .. } => assert_eq!(kind, "container"),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn ensure_creates_missing_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = ensure_container(&paths, "fresh", WineArch::Win64).unwrap();
        assert!(looks_like_prefix(&info.path));
    }

    #[test]
    fn delete_refuses_containers_used_by_games() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "shared", WineArch::Win64).unwrap();
        let mut game = GameConfig::sample("one");
        game.container = "shared".into();

        let err = delete_container(&paths, "shared", false, &[game.clone()]).unwrap_err();
        assert!(matches!(err, Error::Container(_)));
        assert!(info.path.is_dir());

        delete_container(&paths, "shared", true, &[game]).unwrap();
        assert!(!info.path.exists());
    }

    #[test]
    fn delete_unused_container_succeeds() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "unused", WineArch::Win64).unwrap();
        delete_container(&paths, "unused", false, &[]).unwrap();
        assert!(!info.path.exists());
    }

    #[test]
    fn delete_missing_container_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        match delete_container(&paths, "ghost", false, &[]).unwrap_err() {
            Error::NotFound { kind, name } => {
                assert_eq!(kind, "container");
                assert_eq!(name, "ghost");
            }
            other => panic!("unexpected error: {other}"),
        }
    }
}
