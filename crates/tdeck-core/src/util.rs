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

/// Copy `source` over `target`, unlinking the destination first.
///
/// Prefix templates hard-link `drive_c/windows` files between containers; an
/// in-place overwrite would corrupt the template and every linked copy, so
/// replacements must unlink before writing.
pub fn copy_file_replacing(source: &Path, target: &Path) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| Error::io(format!("create {}", parent.display()), e))?;
    }
    remove_file_if_exists(target)?;
    fs::copy(source, target)
        .map_err(|e| Error::io(format!("copy {} -> {}", source.display(), target.display()), e))?;
    Ok(())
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

/// Album resolution used when the display size cannot be detected.
pub const DEFAULT_ALBUM_RESOLUTION: &str = "1600x720";

/// Parse one `WIDTHxHEIGHT` token.
fn parse_dimensions(token: &str) -> Option<(u32, u32)> {
    let (width, height) = token.split_once(['x', 'X'])?;
    let width = width.parse().ok()?;
    let height = height.parse().ok()?;
    Some((width, height))
}

/// Extract the resolution from `wm size` output, rotated to landscape.
///
/// Prefers an `Override size` line, then `Physical size`, then any parsable
/// `WIDTHxHEIGHT` token. Returns `WIDTHxHEIGHT` with the larger dimension first
/// so portrait screens become album-shaped.
pub fn parse_wm_size(output: &str) -> Option<String> {
    let parse_line = |line: &str| {
        line.split_whitespace()
            .find_map(parse_dimensions)
    };

    let mut physical = None;
    let mut any = None;
    for line in output.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("override size") {
            if let Some(dimensions) = parse_line(line) {
                return Some(format_dimensions(dimensions));
            }
        } else if lower.contains("physical size") && physical.is_none() {
            physical = parse_line(line);
        }
        if any.is_none() {
            any = parse_line(line);
        }
    }
    physical.or(any).map(format_dimensions)
}

fn format_dimensions((width, height): (u32, u32)) -> String {
    format!("{}x{}", width.max(height), width.min(height))
}

/// Detect the active Android display resolution.
///
/// Uses `wm size` from `$PATH` (or `$PREFIX/bin/wm`) and falls back to
/// [`DEFAULT_ALBUM_RESOLUTION`] when it cannot be spawned or parsed.
pub fn detect_screen_resolution() -> String {
    let wm = crate::runners::which("wm").or_else(|| {
        let candidate = crate::paths::prefix_dir().join("bin/wm");
        candidate.is_file().then_some(candidate)
    });
    let Some(wm) = wm else {
        return DEFAULT_ALBUM_RESOLUTION.to_string();
    };
    let Ok(output) = std::process::Command::new(wm).arg("size").output() else {
        return DEFAULT_ALBUM_RESOLUTION.to_string();
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_wm_size(&stdout).unwrap_or_else(|| DEFAULT_ALBUM_RESOLUTION.to_string())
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
    fn copy_file_replacing_replaces_content_without_touching_links() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.dll");
        let original = tmp.path().join("original.dll");
        let target = tmp.path().join("target.dll");
        fs::write(&source, b"new").unwrap();
        fs::write(&original, b"old").unwrap();
        // Android/Termux storage often forbids hardlinks; when they work, make
        // sure replacing the linked path does not touch its sibling.
        let linked = fs::hard_link(&original, &target).is_ok();

        copy_file_replacing(&source, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new".to_vec());
        assert_eq!(fs::read(&original).unwrap(), b"old".to_vec());
        if linked {
            let other = tmp.path().join("other.dll");
            let replacement = tmp.path().join("replacement.dll");
            fs::write(&replacement, b"replaced").unwrap();
            fs::hard_link(&original, &other).unwrap();
            copy_file_replacing(&replacement, &other).unwrap();
            assert_eq!(fs::read(&other).unwrap(), b"replaced".to_vec());
            assert_eq!(fs::read(&original).unwrap(), b"old".to_vec());
        }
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

    #[test]
    fn parse_wm_size_prefers_override_over_physical() {
        let output = "Physical size: 1080x2400\nOverride size: 1600x720\n";
        assert_eq!(parse_wm_size(output).as_deref(), Some("1600x720"));
    }

    #[test]
    fn parse_wm_size_rotates_portrait_to_landscape() {
        let output = "Physical size: 1080x2400\n";
        assert_eq!(parse_wm_size(output).as_deref(), Some("2400x1080"));
    }

    #[test]
    fn parse_wm_size_falls_back_to_any_token_and_ignores_malformed() {
        let output =
            "Display: mDisplayId=0\n  weird 12x\n  init=1080x2400 dpi=420\n 1080x2400\n";
        assert_eq!(parse_wm_size(output).as_deref(), Some("2400x1080"));
        assert_eq!(parse_wm_size("no dimensions here"), None);
        assert_eq!(parse_wm_size("Physical size: ?x?\n"), None);
    }

    #[test]
    fn default_album_resolution_is_landscape() {
        let (width, height) = parse_dimensions(DEFAULT_ALBUM_RESOLUTION).unwrap();
        assert!(width > height);
    }
}
