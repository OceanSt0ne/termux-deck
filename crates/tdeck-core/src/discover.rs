//! Local component discovery and archive import.
//!
//! TermuxDeck scans a few conventional download locations for driver, runner
//! and DXVK / VKD3D-Proton trees and copies anything it recognises into the
//! launcher's own data root. Archive files are extracted into `cache/` first.
//! No network access happens here.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::drivers::{import_driver, is_vulkan_library_name};
use crate::dxvk::import_dxvk;
use crate::error::{Error, Result};
use crate::paths::{prefix_dir, DeckPaths};
use crate::runners::{import_runner, which};

/// Archive suffixes that can be imported.
const ARCHIVE_SUFFIXES: &[&str] = &[
    ".wcp.xz", ".wcp.zst", ".wcp", ".tar.zst", ".tzst", ".tar.xz", ".txz", ".tar.gz", ".tgz",
    ".zip", ".deb", ".adpkg",
];

/// What kind of component a directory contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentKind {
    Driver,
    Runner,
    Dxvk,
}

impl ComponentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Driver => "driver",
            Self::Runner => "runner",
            Self::Dxvk => "dxvk",
        }
    }
}

/// One component found by discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub kind: ComponentKind,
    pub name: String,
    pub source: PathBuf,
    /// `false` when an equal component was already installed.
    pub imported: bool,
    pub message: String,
}

/// Result of a discovery run.
#[derive(Debug, Clone, Default)]
pub struct DiscoverReport {
    /// Roots that existed and were walked.
    pub scanned: Vec<PathBuf>,
    pub items: Vec<Discovered>,
    /// Non-fatal failures, one human-readable line each.
    pub errors: Vec<String>,
    /// System Wine installations found in the live prefix.
    pub system_runners: Vec<String>,
}

/// Conventional locations that may contain unpacked components.
///
/// Only directories that actually exist are returned, without duplicates.
pub fn default_scan_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    add_root(&mut roots, PathBuf::from("/sdcard/Download"));

    if let Some(home) = home_dir() {
        add_root(&mut roots, home.clone());
        add_root(&mut roots, home.join("TermuxDeck"));

        if let Ok(entries) = fs::read_dir(&home) {
            let mut extra: Vec<PathBuf> = entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    let path = entry.path();
                    if (name.starts_with("mesa") || name.starts_with("kgsl")) && path.is_dir() {
                        Some(path)
                    } else {
                        None
                    }
                })
                .collect();
            extra.sort();
            for path in extra {
                add_root(&mut roots, path);
            }
        }
    }

    let prefix = prefix_dir();
    add_root(&mut roots, prefix.join("lib"));
    add_root(&mut roots, prefix.join("opt"));
    roots
}

/// Scan [`default_scan_roots`] and import everything recognised.
pub fn auto_discover(paths: &DeckPaths) -> Result<DiscoverReport> {
    auto_discover_in(paths, &default_scan_roots())
}

/// Scan explicit roots and import everything recognised.
///
/// Existing components are reported with `imported = false`; they are not an
/// error. Real failures are collected in [`DiscoverReport::errors`].
pub fn auto_discover_in(paths: &DeckPaths, roots: &[PathBuf]) -> Result<DiscoverReport> {
    paths.ensure_layout()?;
    let own_root = fs::canonicalize(paths.root()).unwrap_or_else(|_| paths.root().to_path_buf());
    let home = home_dir();

    let mut report = DiscoverReport {
        system_runners: crate::runners::system_wine_candidates()
            .into_iter()
            .map(|candidate| candidate.name)
            .collect(),
        ..DiscoverReport::default()
    };
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        report.scanned.push(root.clone());
        let limit = if home
            .as_deref()
            .map(|home| same_path(home, root))
            .unwrap_or(false)
        {
            3
        } else {
            4
        };
        walk(paths, root, 0, limit, &own_root, &mut report);
    }
    Ok(report)
}

/// Import one path: either a component directory or a supported archive.
pub fn import_path(
    paths: &DeckPaths,
    source: &Path,
    name_hint: Option<&str>,
) -> Result<Discovered> {
    if source.is_dir() {
        let (kind, component_source, default_name) = classify(source).ok_or_else(|| {
            Error::Discover(format!(
                "no driver, runner or DXVK found in {}",
                source.display()
            ))
        })?;
        let name = name_hint
            .map(sanitize_name)
            .unwrap_or(default_name);
        return import_discovered(paths, kind, component_source, name);
    }

    if source.is_file() && is_archive(source) {
        let extracted = extract_to_cache(paths, source)?;
        let outcome = match first_component(&extracted) {
            Some((kind, component_source, default_name)) => {
                let name = name_hint
                    .map(sanitize_name)
                    .unwrap_or(default_name);
                import_discovered(paths, kind, component_source, name)
            }
            None => Err(Error::Discover(format!(
                "no driver, runner or DXVK found in archive {}",
                source.display()
            ))),
        };
        let _ = fs::remove_dir_all(&extracted);
        return outcome;
    }

    Err(Error::Discover(format!(
        "not a component directory or supported archive: {}",
        source.display()
    )))
}

/// Extract `archive` into `destination`.
///
/// Dispatches to `unzip`, `tar` and `ar`; missing or failing tools become
/// [`Error::Discover`].
pub fn extract_archive(archive: &Path, destination: &Path) -> Result<()> {
    if !archive.is_file() {
        return Err(Error::Discover(format!(
            "archive not found: {}",
            archive.display()
        )));
    }
    fs::create_dir_all(destination)
        .map_err(|e| Error::io(format!("create {}", destination.display()), e))?;

    let name = archive
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if name.ends_with(".zip") || name.ends_with(".adpkg") {
        let archive_s = archive.to_string_lossy().into_owned();
        let destination_s = destination.to_string_lossy().into_owned();
        command_tool(
            "unzip",
            &["-oq", &archive_s, "-d", &destination_s],
            None,
            archive,
        )
    } else if name.ends_with(".tar.zst") || name.ends_with(".tzst") {
        extract_tar("--zstd", archive, destination)
    } else if name.ends_with(".tar.xz") || name.ends_with(".txz") {
        extract_tar("-xJf", archive, destination)
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        extract_tar("-xzf", archive, destination)
    } else if name.ends_with(".deb") {
        extract_deb(archive, destination)
    } else {
        Err(Error::Discover(format!(
            "unsupported archive type: {}",
            archive.display()
        )))
    }
}

fn extract_tar(compression: &str, archive: &Path, destination: &Path) -> Result<()> {
    let archive_s = archive.to_string_lossy().into_owned();
    let destination_s = destination.to_string_lossy().into_owned();
    let args: Vec<String> = if compression == "--zstd" {
        vec![
            "--zstd".to_string(),
            "-xf".to_string(),
            archive_s,
            "-C".to_string(),
            destination_s,
        ]
    } else {
        vec![
            compression.to_string(),
            archive_s,
            "-C".to_string(),
            destination_s,
        ]
    };
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    command_tool("tar", &refs, None, archive)
}

fn extract_deb(archive: &Path, destination: &Path) -> Result<()> {
    let staging = destination.join(".deb");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)
        .map_err(|e| Error::io(format!("create {}", staging.display()), e))?;

    let archive_s = archive.to_string_lossy().into_owned();
    command_tool("ar", &["x", &archive_s], Some(&staging), archive)?;

    let mut payload = None;
    if let Ok(entries) = fs::read_dir(&staging) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("data.tar") {
                payload = Some(entry.path());
                break;
            }
        }
    }
    let payload = payload.ok_or_else(|| {
        Error::Discover(format!(
            "no data.tar.* payload in Debian package {}",
            archive.display()
        ))
    })?;

    let name = payload
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let result = if name.ends_with(".zst") {
        extract_tar("--zstd", &payload, destination)
    } else if name.ends_with(".xz") {
        extract_tar("-xJf", &payload, destination)
    } else if name.ends_with(".gz") {
        extract_tar("-xzf", &payload, destination)
    } else {
        extract_tar("-xf", &payload, destination)
    };

    let _ = fs::remove_dir_all(&staging);
    result
}

fn command_tool(program: &str, args: &[&str], cwd: Option<&Path>, subject: &Path) -> Result<()> {
    if which(program).is_none() {
        return Err(Error::Discover(format!(
            "required tool '{program}' not found (needed for {})",
            subject.display()
        )));
    }
    let mut command = Command::new(program);
    command.args(args);
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    let output = command
        .output()
        .map_err(|e| Error::Discover(format!("failed to run {program}: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr.to_string()
        };
        return Err(Error::Discover(format!(
            "{program} failed for {}: {detail}",
            subject.display()
        )));
    }
    Ok(())
}

fn walk(
    paths: &DeckPaths,
    dir: &Path,
    depth: usize,
    limit: usize,
    own_root: &Path,
    report: &mut DiscoverReport,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) => {
            report
                .errors
                .push(format!("read {}: {err}", dir.display()));
            return;
        }
    };

    let mut children = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_file() {
            if is_archive(&path) {
                process_archive(paths, &path, report);
            }
            continue;
        }
        if !file_type.is_dir() {
            continue;
        }
        if name.starts_with('.')
            || name == "target"
            || name == "node_modules"
            || name == ".git"
        {
            continue;
        }
        if same_path(&path, own_root) {
            continue;
        }
        children.push(path);
    }
    children.sort();

    let child_depth = depth + 1;
    if child_depth > limit {
        return;
    }
    for child in children {
        if let Some((kind, source, default_name)) = classify(&child) {
            process_component(paths, kind, source, default_name, report);
            continue;
        }
        if child_depth < limit {
            walk(paths, &child, child_depth, limit, own_root, report);
        }
    }
}

fn process_component(
    paths: &DeckPaths,
    kind: ComponentKind,
    source: PathBuf,
    default_name: String,
    report: &mut DiscoverReport,
) {
    let name = sanitize_name(&default_name);
    let source_label = source.display().to_string();
    match import_discovered(paths, kind, source, name) {
        Ok(item) => report.items.push(item),
        Err(err) => report.errors.push(format!("{source_label}: {err}")),
    }
}

fn process_archive(paths: &DeckPaths, archive: &Path, report: &mut DiscoverReport) {
    let extracted = match extract_to_cache(paths, archive) {
        Ok(path) => path,
        Err(err) => {
            report.errors.push(format!("{}: {err}", archive.display()));
            return;
        }
    };
    match first_component(&extracted) {
        Some((kind, source, default_name)) => {
            let name = sanitize_name(&default_name);
            match import_discovered(paths, kind, source, name) {
                Ok(item) => report.items.push(item),
                Err(err) => report
                    .errors
                    .push(format!("{}: {err}", archive.display())),
            }
        }
        None => report.errors.push(format!(
            "no driver, runner or DXVK found in archive {}",
            archive.display()
        )),
    }
    let _ = fs::remove_dir_all(&extracted);
}

fn import_discovered(
    paths: &DeckPaths,
    kind: ComponentKind,
    source: PathBuf,
    name: String,
) -> Result<Discovered> {
    let target = component_target(paths, kind, &name);
    if target.exists() {
        let message = format!("{} '{}' already installed", kind.as_str(), name);
        return Ok(Discovered {
            kind,
            name,
            source,
            imported: false,
            message,
        });
    }
    install_component(paths, kind, &source, &name, false)?;
    let message = format!("imported {} '{}'", kind.as_str(), name);
    Ok(Discovered {
        kind,
        name,
        source,
        imported: true,
        message,
    })
}

fn component_target(paths: &DeckPaths, kind: ComponentKind, name: &str) -> PathBuf {
    match kind {
        ComponentKind::Driver => paths.drivers_dir().join(name),
        ComponentKind::Runner => paths.runners_dir().join(name),
        ComponentKind::Dxvk => paths.dxvk_dir().join(name),
    }
}

pub(crate) fn install_component(
    paths: &DeckPaths,
    kind: ComponentKind,
    source: &Path,
    name: &str,
    force: bool,
) -> Result<PathBuf> {    match kind {
        ComponentKind::Driver => import_driver(paths, name, source, force).map(|p| p.path),
        ComponentKind::Runner => import_runner(paths, name, source, force),
        ComponentKind::Dxvk => import_dxvk(paths, name, source, force).map(|p| p.path),
    }
}

fn classify(dir: &Path) -> Option<(ComponentKind, PathBuf, String)> {
    if let Some(source) = driver_source(dir) {
        let name = source.file_name()?.to_string_lossy().to_string();
        return Some((ComponentKind::Driver, source, name));
    }
    if is_runner_dir(dir) {
        let name = dir.file_name()?.to_string_lossy().to_string();
        return Some((ComponentKind::Runner, dir.to_path_buf(), name));
    }
    if is_dxvk_dir(dir) {
        let name = dir.file_name()?.to_string_lossy().to_string();
        return Some((ComponentKind::Dxvk, dir.to_path_buf(), name));
    }
    None
}

fn driver_source(dir: &Path) -> Option<PathBuf> {
    if has_libvulkan(dir) {
        if dir.file_name().and_then(|n| n.to_str()) == Some("lib") {
            if let Some(parent) = dir.parent() {
                return Some(parent.to_path_buf());
            }
        }
        return Some(dir.to_path_buf());
    }
    if has_libvulkan(&dir.join("lib")) {
        return Some(dir.to_path_buf());
    }
    None
}

fn has_libvulkan(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_string();
        entry.file_type().map(|t| t.is_file()).unwrap_or(false)
            && is_vulkan_library_name(&name)
    })
}

fn is_runner_dir(dir: &Path) -> bool {
    ["bin/wine", "bin/wine64", "wine", "wine64"]
        .iter()
        .any(|candidate| dir.join(candidate).is_file())
}

fn is_dxvk_dir(dir: &Path) -> bool {
    dir.join("x64/d3d11.dll").is_file()
        || (dir.join("d3d11.dll").is_file() && dir.join("dxgi.dll").is_file())
}

pub(crate) fn first_component(root: &Path) -> Option<(ComponentKind, PathBuf, String)> {
    fn visit(dir: &Path, depth: usize) -> Option<(ComponentKind, PathBuf, String)> {
        if let Some(found) = classify(dir) {
            return Some(found);
        }
        if depth == 0 {
            return None;
        }
        let entries = fs::read_dir(dir).ok()?;
        let mut children: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') || name == "target" || name == "node_modules" {
                    return None;
                }
                let file_type = entry.file_type().ok()?;
                (file_type.is_dir() && !file_type.is_symlink()).then_some(path)
            })
            .collect();
        children.sort();
        for child in children {
            if let Some(found) = visit(&child, depth - 1) {
                return Some(found);
            }
        }
        None
    }
    visit(root, 6)
}

fn extract_to_cache(paths: &DeckPaths, archive: &Path) -> Result<PathBuf> {
    let stem = archive
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("archive");
    let destination = paths.cache_dir().join(format!(
        "extract-{}-{}",
        sanitize_name(stem),
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&destination);
    fs::create_dir_all(&destination)
        .map_err(|e| Error::io(format!("create {}", destination.display()), e))?;
    extract_archive(archive, &destination)?;
    Ok(destination)
}

fn is_archive(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    is_archive_name(&name)
}

pub(crate) fn is_archive_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ARCHIVE_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

pub(crate) fn sanitize_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() {
        "component".to_string()
    } else {
        out.to_string()
    }
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn add_root(roots: &mut Vec<PathBuf>, path: PathBuf) {
    if !path.is_dir() {
        return;
    }
    if roots.iter().any(|existing| same_path(existing, &path)) {
        return;
    }
    roots.push(path);
}

fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_driver(root: &Path, name: &str) {
        let lib = root.join(name).join("lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("libvulkan_freedreno.so"), b"ELF").unwrap();
    }

    fn fake_runner(root: &Path, name: &str) {
        let bin = root.join(name).join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("wine"), b"#!/bin/sh\n").unwrap();
    }

    fn fake_dxvk(root: &Path, name: &str) {
        let x64 = root.join(name).join("x64");
        fs::create_dir_all(&x64).unwrap();
        fs::write(x64.join("d3d11.dll"), b"MZ").unwrap();
        fs::write(x64.join("dxgi.dll"), b"MZ").unwrap();
    }

    fn scan_tree(root: &Path) {
        fake_driver(root, "my-driver");
        fake_runner(root, "my-runner");
        fake_dxvk(root, "my-dxvk");
    }

    #[test]
    fn auto_discover_imports_each_component_kind() {
        let tmp = tempfile::tempdir().unwrap();
        let scan = tmp.path().join("scan");
        scan_tree(&scan);
        let paths = DeckPaths::new(tmp.path().join("deck"));

        let report = auto_discover_in(&paths, std::slice::from_ref(&scan)).unwrap();
        assert_eq!(report.scanned, vec![scan]);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 3);
        assert!(report.items.iter().all(|item| item.imported));

        assert!(paths.drivers_dir().join("my-driver/lib/libvulkan_freedreno.so").is_file());
        assert!(paths.runners_dir().join("my-runner/bin/wine").is_file());
        assert!(paths.dxvk_dir().join("my-dxvk/x64/d3d11.dll").is_file());
    }

    #[test]
    fn second_discovery_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let scan = tmp.path().join("scan");
        scan_tree(&scan);
        let paths = DeckPaths::new(tmp.path().join("deck"));

        auto_discover_in(&paths, std::slice::from_ref(&scan)).unwrap();
        let report = auto_discover_in(&paths, std::slice::from_ref(&scan)).unwrap();
        assert_eq!(report.items.len(), 3);
        assert!(report.items.iter().all(|item| !item.imported));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn import_path_reports_unrecognised_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let empty = tmp.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        assert!(matches!(
            import_path(&paths, &empty, None).unwrap_err(),
            Error::Discover(_)
        ));
    }

    #[test]
    fn sanitize_name_keeps_safe_characters() {
        assert_eq!(sanitize_name("turnip 25 (aarch64)"), "turnip-25--aarch64");
        assert_eq!(sanitize_name(""), "component");
        assert!(sanitize_name(&"x".repeat(200)).len() <= 64);
    }

    #[test]
    fn extracts_zip_when_tool_is_available() {
        if which("zip").is_none() || which("unzip").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        fake_dxvk(&work, "dxvk-build");

        let archive = tmp.path().join("dxvk.zip");
        let status = Command::new("zip")
            .args(["-qr"])
            .arg(&archive)
            .arg("dxvk-build")
            .current_dir(&work)
            .status()
            .unwrap();
        assert!(status.success());

        let paths = DeckPaths::new(tmp.path().join("deck"));
        let item = import_path(&paths, &archive, Some("zipped-dxvk")).unwrap();
        assert_eq!(item.kind, ComponentKind::Dxvk);
        assert_eq!(item.name, "zipped-dxvk");
        assert!(item.imported);
        assert!(paths.dxvk_dir().join("zipped-dxvk/x64/d3d11.dll").is_file());
    }

    #[test]
    fn extracts_adpkg_archive_and_imports_driver() {
        if which("zip").is_none() || which("unzip").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let driver = work.join("purple-adpkg");
        fs::create_dir_all(&driver).unwrap();
        fs::write(
            driver.join("meta.json"),
            br#"{"name":"Purple","packageVersion":"T31","libraryName":"vulkan.purple.so"}"#,
        )
        .unwrap();
        fs::write(driver.join("vulkan.purple.so"), b"ELF").unwrap();

        let archive = tmp.path().join("purple.adpkg");
        let status = Command::new("zip")
            .args(["-qr"])
            .arg(&archive)
            .arg("purple-adpkg")
            .current_dir(&work)
            .status()
            .unwrap();
        assert!(status.success());

        let paths = DeckPaths::new(tmp.path().join("deck"));
        let item = import_path(&paths, &archive, Some("purple-adpkg")).unwrap();
        assert_eq!(item.kind, ComponentKind::Driver);
        assert!(item.imported);
        let lib = paths.drivers_dir().join("purple-adpkg/lib");
        assert!(lib.join("meta.json").is_file());
        assert!(lib.join("vulkan.purple.so").is_file());
    }

    #[test]
    fn extracts_tar_gz_when_tool_is_available() {
        if which("tar").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        fake_runner(&work, "wine-runner");

        let archive = tmp.path().join("runner.tar.gz");
        let status = Command::new("tar")
            .args(["-czf"])
            .arg(&archive)
            .arg("wine-runner")
            .current_dir(&work)
            .status()
            .unwrap();
        assert!(status.success());

        let paths = DeckPaths::new(tmp.path().join("deck"));
        let item = import_path(&paths, &archive, None).unwrap();
        assert_eq!(item.kind, ComponentKind::Runner);
        assert_eq!(item.name, "wine-runner");
        assert!(item.imported);
        assert!(paths.runners_dir().join("wine-runner/bin/wine").is_file());
    }
}
