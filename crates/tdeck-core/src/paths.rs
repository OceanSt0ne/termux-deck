//! The single on-disk home of TermuxDeck.
//!
//! Everything the launcher owns lives under `~/.local/share/termux-deck`:
//!
//! ```text
//! drivers/<name>/lib + icd.json
//! runners/<name>/
//! dxvk/<name>/{x64,x32}
//! containers/<name>/          (a WINEPREFIX)
//! games/<id>.toml
//! cache/                       (downloads and extracted archives)
//! logs/
//! ```

use std::env;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Environment variable that overrides the data root (used by tests and by
/// users who keep their library on external storage).
pub const ROOT_ENV: &str = "TERMUX_DECK_HOME";

/// Traditional Termux prefix, used when `$PREFIX` is somehow absent.
pub const DEFAULT_PREFIX: &str = "/data/data/com.termux/files/usr";
/// Traditional Termux runtime directory used for X11 / Wayland sockets.
pub const DEFAULT_RUNTIME_DIR: &str = "/data/data/com.termux/files/usr/tmp";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeckPaths {
    root: PathBuf,
}

impl DeckPaths {
    /// Use an explicit root.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Resolve `$TERMUX_DECK_HOME`, else `$HOME/.local/share/termux-deck`,
    /// else `$PREFIX/var/lib/termux-deck` as a last resort.
    pub fn discover() -> Result<Self> {
        if let Some(root) = env::var_os(ROOT_ENV).filter(|v| !v.is_empty()) {
            return Ok(Self::new(root));
        }
        if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Ok(Self::new(
                PathBuf::from(home).join(".local/share/termux-deck"),
            ));
        }
        Ok(Self::new(prefix_dir().join("var/lib/termux-deck")))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn drivers_dir(&self) -> PathBuf {
        self.root.join("drivers")
    }

    pub fn runners_dir(&self) -> PathBuf {
        self.root.join("runners")
    }

    pub fn dxvk_dir(&self) -> PathBuf {
        self.root.join("dxvk")
    }

    pub fn containers_dir(&self) -> PathBuf {
        self.root.join("containers")
    }

    pub fn games_dir(&self) -> PathBuf {
        self.root.join("games")
    }

    /// Scratch space for downloads and extracted archives.
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Deck-private runtime data (soname shims, generated ICD wrappers).
    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join("runtime")
    }

    /// Library directory holding the Bionic soname shims.
    pub fn runtime_lib_dir(&self) -> PathBuf {
        self.runtime_dir().join("lib")
    }

    /// Create the whole directory tree. Idempotent.
    pub fn ensure_layout(&self) -> Result<()> {
        for dir in [
            self.root.clone(),
            self.drivers_dir(),
            self.runners_dir(),
            self.dxvk_dir(),
            self.containers_dir(),
            self.games_dir(),
            self.cache_dir(),
            self.logs_dir(),
        ] {
            std::fs::create_dir_all(&dir)
                .map_err(|e| Error::io(format!("create {}", dir.display()), e))?;
        }
        // Best effort: runtime shims are optional and a read-only home must not
        // stop the rest of the layout from being usable.
        for dir in [self.runtime_dir(), self.runtime_lib_dir()] {
            let _ = std::fs::create_dir_all(&dir);
        }
        Ok(())
    }
}

/// `$PREFIX` or the well-known Termux location.
pub fn prefix_dir() -> PathBuf {
    env::var_os("PREFIX")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_PREFIX))
}

/// `$XDG_RUNTIME_DIR`, else `$PREFIX/tmp`.
///
/// Termux has no `/dev/shm` and no login session, so X11 and Wayland sockets
/// normally live in the prefix temp directory.
pub fn runtime_dir() -> PathBuf {
    env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let prefix_tmp = prefix_dir().join("tmp");
            if prefix_tmp.is_dir() {
                prefix_tmp
            } else {
                PathBuf::from(DEFAULT_RUNTIME_DIR)
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_paths_are_relative_to_root() {
        let paths = DeckPaths::new("/tmp/deck");
        assert_eq!(paths.games_dir(), PathBuf::from("/tmp/deck/games"));
        assert_eq!(
            paths.containers_dir(),
            PathBuf::from("/tmp/deck/containers")
        );
        assert_eq!(paths.root(), Path::new("/tmp/deck"));
    }

    #[test]
    fn ensure_layout_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        paths.ensure_layout().unwrap();
        paths.ensure_layout().unwrap();
        for dir in [
            paths.drivers_dir(),
            paths.runners_dir(),
            paths.dxvk_dir(),
            paths.containers_dir(),
            paths.games_dir(),
            paths.cache_dir(),
            paths.logs_dir(),
        ] {
            assert!(dir.is_dir(), "{} should exist", dir.display());
        }
    }

    #[test]
    fn runtime_dirs_are_created_with_the_layout() {
        let paths = DeckPaths::new("/tmp/deck");
        assert_eq!(paths.runtime_dir(), PathBuf::from("/tmp/deck/runtime"));
        assert_eq!(
            paths.runtime_lib_dir(),
            PathBuf::from("/tmp/deck/runtime/lib")
        );

        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        paths.ensure_layout().unwrap();
        assert!(paths.runtime_dir().is_dir());
        assert!(paths.runtime_lib_dir().is_dir());
    }

    #[test]
    fn runtime_dir_is_absolute() {
        assert!(runtime_dir().is_absolute());
    }
}
