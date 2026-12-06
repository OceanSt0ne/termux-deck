//! Small filesystem helpers shared by drivers, containers and DXVK sync.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Write a file atomically via a sibling temp file and `rename`.
pub fn atomic_write(path: &Path, contents: impl AsRef<[u8]>) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| Error::io(format!("create {}", parent.display()), e))?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("file")
    ));
    fs::write(&tmp, contents).map_err(|e| Error::io(format!("write {}", tmp.display()), e))?;
    fs::rename(&tmp, path).map_err(|e| Error::io(format!("rename {}", path.display()), e))?;
    Ok(())
}

/// Recursively copy a directory, recreating symlinks instead of following them.
pub fn copy_dir_all(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)
        .map_err(|e| Error::io(format!("create {}", destination.display()), e))?;

    let entries = fs::read_dir(source)
        .map_err(|e| Error::io(format!("read {}", source.display()), e))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io(format!("read {}", source.display()), e))?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(&from)
            .map_err(|e| Error::io(format!("stat {}", from.display()), e))?;

        if metadata.file_type().is_symlink() {
            let target = fs::read_link(&from)
                .map_err(|e| Error::io(format!("readlink {}", from.display()), e))?;
            let _ = fs::remove_file(&to);
            std::os::unix::fs::symlink(target, &to)
                .map_err(|e| Error::io(format!("symlink {}", to.display()), e))?;
        } else if metadata.is_dir() {
            copy_dir_all(&from, &to)?;
        } else {
            fs::copy(&from, &to)
                .map_err(|e| Error::io(format!("copy {} -> {}", from.display(), to.display()), e))?;
        }
    }
    Ok(())
}

/// Create a symlink if nothing exists at `link`.
pub fn ensure_symlink(original: &Path, link: &Path) -> Result<()> {
    if link.symlink_metadata().is_ok() {
        return Ok(());
    }
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| Error::io(format!("create {}", parent.display()), e))?;
    }
    std::os::unix::fs::symlink(original, link)
        .map_err(|e| Error::io(format!("symlink {} -> {}", link.display(), original.display()), e))
}

/// Remove a file or symlink, ignoring "not found".
pub fn remove_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(format!("remove {}", path.display()), e)),
    }
}

/// Sorted directory names, ignoring dot-directories.
pub fn list_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return dirs;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let hidden = entry
            .file_name()
            .to_string_lossy()
            .starts_with('.');
        if hidden {
            continue;
        }
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    dirs
}

/// Number of seconds since the UNIX epoch.
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_content() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested/file.json");
        atomic_write(&path, "one").unwrap();
        atomic_write(&path, "two").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
    }

    #[test]
    fn copy_dir_recreates_the_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("lib/sub")).unwrap();
        fs::write(src.join("lib/a.so"), b"a").unwrap();
        fs::write(src.join("lib/sub/b.so"), b"b").unwrap();
        copy_dir_all(&src, &tmp.path().join("dst")).unwrap();
        assert_eq!(
            fs::read(tmp.path().join("dst/lib/a.so")).unwrap(),
            b"a".to_vec()
        );
        assert!(tmp.path().join("dst/lib/sub/b.so").is_file());
    }

    #[test]
    fn ensure_symlink_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join("dosdevices/c:");
        ensure_symlink(Path::new("../drive_c"), &link).unwrap();
        ensure_symlink(Path::new("../drive_c"), &link).unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("../drive_c"));
    }

    #[test]
    fn list_dirs_skips_hidden_entries() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("visible")).unwrap();
        fs::create_dir(tmp.path().join(".hidden")).unwrap();
        fs::write(tmp.path().join("file"), b"x").unwrap();
        let dirs = list_dirs(tmp.path());
        assert_eq!(dirs, vec![tmp.path().join("visible")]);
    }
}
