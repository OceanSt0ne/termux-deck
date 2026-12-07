//! Wine / Proton-GE / Box64 / FEX-Emu runner discovery under `runners/`.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::models::{validate_id, RunnerKind};
use crate::paths::DeckPaths;
use crate::util::copy_dir_all;

/// Everything needed to start Wine for a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WineRuntime {
    /// Wine launcher (`wine`, `wine64`, or inside `runners/`).
    pub wine: PathBuf,
    /// `wineserver` belonging to the same build, if found.
    pub wineserver: Option<PathBuf>,
    /// Optional CPU translator that wraps Wine (Box64, FEXInterpreter).
    pub wrapper: Option<PathBuf>,
    pub label: String,
}

impl WineRuntime {
    /// Command line prefix: `[wrapper] wine`.
    pub fn command_prefix(&self) -> Vec<String> {
        let mut parts = Vec::new();
        if let Some(wrapper) = &self.wrapper {
            parts.push(wrapper.to_string_lossy().to_string());
        }
        parts.push(self.wine.to_string_lossy().to_string());
        parts
    }
}

/// Locate an executable on `PATH` without spawning `which`.
pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let path = PathBuf::from(program);
        return path.is_file().then_some(path);
    }
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn first_file(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.is_file()).cloned()
}

fn detect_kind(name: &str) -> RunnerKind {
    let name = name.to_ascii_lowercase();
    if name.contains("box64") {
        RunnerKind::Box64
    } else if name.contains("fex") {
        RunnerKind::Fex
    } else if name.contains("proton") {
        RunnerKind::Proton
    } else if name.contains("wine") {
        RunnerKind::Wine
    } else {
        RunnerKind::Custom
    }
}

/// Resolve a game's `runner` field to a concrete Wine invocation.
///
/// `wine` / `system` use the Wine binary from `$PATH`; when no system Wine is
/// installed they fall back to the first valid runner under `runners/`.
/// `proton` / `system-proton` use the `proton` on `$PATH`; any other name must
/// exist under `runners/<name>`.
pub fn resolve(paths: &DeckPaths, name: &str) -> Result<WineRuntime> {
    if name == "wine" || name == "system" {
        return resolve_system(paths, which("wine"), which("wineserver"));
    }

    if name == "proton" || name == "system-proton" {
        let proton = which("proton").ok_or_else(|| Error::NotFound {
            kind: "runner",
            name: name.to_string(),
        })?;
        return proton_runtime(&proton);
    }

    resolve_named(paths, name)
}

/// Resolve the system Wine branch, falling back to an installed runner.
fn resolve_system(
    paths: &DeckPaths,
    wine: Option<PathBuf>,
    wineserver: Option<PathBuf>,
) -> Result<WineRuntime> {
    if let Some(wine) = wine {
        return Ok(WineRuntime {
            wine,
            wineserver,
            wrapper: None,
            label: "system wine".to_string(),
        });
    }

    if let Some(runtime) = first_installed_runner(paths) {
        return Ok(runtime);
    }

    Err(Error::Launch(
        "no Wine runner found: system wine is not on PATH. \
         Download a runner from the Remote Hub (for example: \
         tdeck hub install proton-wine) or import/install a runner."
            .to_string(),
    ))
}

/// First valid installed runner, with deterministic (sorted) selection.
fn first_installed_runner(paths: &DeckPaths) -> Option<WineRuntime> {
    let entries = fs::read_dir(paths.runners_dir()).ok()?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
        .into_iter()
        .find_map(|name| resolve_named(paths, &name).ok())
}

/// Resolve a named runner under `runners/<name>` without any fallback.
fn resolve_named(paths: &DeckPaths, name: &str) -> Result<WineRuntime> {
    let dir = paths.runners_dir().join(name);
    if !dir.is_dir() {
        return Err(Error::NotFound {
            kind: "runner",
            name: name.to_string(),
        });
    }

    let wine = first_file(&[
        dir.join("bin/wine"),
        dir.join("bin/wine64"),
        dir.join("files/bin/wine"),
        dir.join("files/bin/wine64"),
        dir.join("wine"),
        dir.join("wine64"),
    ])
    .ok_or_else(|| {
        Error::Launch(format!(
            "runner '{name}' has no Wine binary (looked in {}/bin)",
            dir.display()
        ))
    })?;

    let wineserver = first_file(&[
        dir.join("bin/wineserver"),
        dir.join("files/bin/wineserver"),
        dir.join("wineserver"),
    ]);

    let mut kind = detect_kind(name);
    let mut wrapper = None;
    let box64 = first_file(&[
        dir.join("bin/box64"),
        dir.join("box64"),
        dir.join("files/bin/box64"),
    ])
    .or_else(|| which("box64"));
    if let Some(box64) = box64 {
        kind = RunnerKind::Box64;
        wrapper = Some(box64);
    } else if kind == RunnerKind::Fex {
        wrapper = first_file(&[
            dir.join("bin/FEXInterpreter"),
            dir.join("FEXInterpreter"),
            dir.join("bin/fex"),
        ])
        .or_else(|| which("FEXInterpreter"));
    }

    Ok(WineRuntime {
        wine,
        wineserver,
        wrapper,
        label: format!("{name} ({})", kind_label(kind)),
    })
}

/// Derive the Wine runtime from a Proton installation's `proton` script.
pub(crate) fn proton_runtime(proton: &Path) -> Result<WineRuntime> {
    let install = proton.parent().unwrap_or_else(|| Path::new("."));
    let wine = first_file(&[
        install.join("files/bin/wine"),
        install.join("files/bin/wine64"),
        install.join("dist/bin/wine"),
        install.join("dist/bin/wine64"),
        install.join("wine"),
    ])
    .ok_or_else(|| {
        Error::Launch(format!(
            "proton at {} has no Wine binary (looked in files/bin and dist/bin)",
            proton.display()
        ))
    })?;
    let wineserver = first_file(&[
        install.join("files/bin/wineserver"),
        install.join("dist/bin/wineserver"),
        install.join("wineserver"),
    ]);
    Ok(WineRuntime {
        wine,
        wineserver,
        wrapper: None,
        label: "system proton".to_string(),
    })
}

fn kind_label(kind: RunnerKind) -> &'static str {
    match kind {
        RunnerKind::Wine => "wine",
        RunnerKind::Proton => "proton",
        RunnerKind::Box64 => "box64",
        RunnerKind::Fex => "fex",
        RunnerKind::Custom => "custom",
    }
}

/// Scan `runners/` for directories with a Wine binary (used by the UIs).
pub fn scan_runners(paths: &DeckPaths) -> Vec<(String, RunnerKind, Option<PathBuf>)> {
    let mut runners = Vec::new();
    let Ok(entries) = fs::read_dir(paths.runners_dir()) else {
        return runners;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if let Ok(runtime) = resolve(paths, &name) {
            runners.push((name.clone(), detect_kind(&name), runtime.wineserver));
        }
    }
    runners.sort_by(|a, b| a.0.cmp(&b.0));
    runners
}

/// Build the `wineserver` environment from a prepared game environment.
pub fn wineserver_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    env.clone()
}

/// Copy a runner directory into `runners/<name>` and verify it resolves.
///
/// Existing runners are only replaced with `force`. A source that does not
/// contain a Wine binary is copied, rejected by [`resolve`], then removed again
/// so the runners directory is left untouched.
pub fn import_runner(
    paths: &DeckPaths,
    name: &str,
    source: &Path,
    force: bool,
) -> Result<PathBuf> {
    validate_id(name, "runner")?;
    if !source.is_dir() {
        return Err(Error::Launch(format!(
            "runner source is not a directory: {}",
            source.display()
        )));
    }
    paths.ensure_layout()?;
    let target = paths.runners_dir().join(name);
    if target.exists() {
        if !force {
            return Err(Error::Launch(format!(
                "runner '{name}' already exists (use --force to replace)"
            )));
        }
        fs::remove_dir_all(&target)
            .map_err(|e| Error::io(format!("remove {}", target.display()), e))?;
    }
    copy_dir_all(source, &target)?;
    match resolve(paths, name) {
        Ok(_) => Ok(target),
        Err(err) => {
            let _ = fs::remove_dir_all(&target);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fake_runner(root: &Path, name: &str, with_box64: bool) -> DeckPaths {
        let paths = DeckPaths::new(root.join("deck"));
        paths.ensure_layout().unwrap();
        let dir = paths.runners_dir().join(name);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/wine"), b"#!/bin/sh\n").unwrap();
        fs::write(dir.join("bin/wineserver"), b"#!/bin/sh\n").unwrap();
        if with_box64 {
            fs::write(dir.join("bin/box64"), b"#!/bin/sh\n").unwrap();
        }
        paths
    }

    #[test]
    fn resolves_wine_and_wineserver_from_runner() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = fake_runner(tmp.path(), "proton-ge-9-20", false);
        let runtime = resolve(&paths, "proton-ge-9-20").unwrap();
        assert!(runtime.wine.ends_with("bin/wine"));
        assert!(runtime.wineserver.unwrap().ends_with("bin/wineserver"));
        assert!(runtime.wrapper.is_none());
        assert!(runtime.label.contains("proton"));
    }

    #[test]
    fn box64_binary_becomes_the_wrapper() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = fake_runner(tmp.path(), "wine-box64", true);
        let runtime = resolve(&paths, "wine-box64").unwrap();
        let prefix = runtime.command_prefix();
        assert_eq!(prefix.len(), 2);
        assert!(prefix[0].ends_with("box64"));
        assert!(prefix[1].ends_with("wine"));
    }

    #[test]
    fn missing_runner_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        match resolve(&paths, "ghost").unwrap_err() {
            Error::NotFound { kind, .. } => assert_eq!(kind, "runner"),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn runner_without_wine_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        paths.ensure_layout().unwrap();
        fs::create_dir_all(paths.runners_dir().join("empty")).unwrap();
        assert!(matches!(
            resolve(&paths, "empty").unwrap_err(),
            Error::Launch(_)
        ));
    }

    #[test]
    fn system_runner_falls_back_to_an_installed_runner() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = fake_runner(tmp.path(), "proton-wine", false);
        // Simulate an absent system Wine without touching the global PATH.
        let runtime = resolve_system(&paths, None, None).unwrap();
        assert!(runtime.wine.ends_with("runners/proton-wine/bin/wine"));
        assert!(runtime
            .wineserver
            .as_ref()
            .is_some_and(|path| path.ends_with("runners/proton-wine/bin/wineserver")));
        assert!(runtime.label.contains("proton-wine"));
    }

    #[test]
    fn system_runner_without_wine_reports_a_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        match resolve_system(&paths, None, None).unwrap_err() {
            Error::Launch(message) => {
                assert!(message.contains("system wine is not on PATH"));
                assert!(message.contains("Remote Hub"));
                assert!(message.contains("tdeck hub install proton-wine"));
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn import_runner_copies_a_valid_runner() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        let source = tmp.path().join("incoming");
        fs::create_dir_all(source.join("bin")).unwrap();
        fs::write(source.join("bin/wine"), b"#!/bin/sh\n").unwrap();

        let target = import_runner(&paths, "proton-ge", &source, false).unwrap();
        assert_eq!(target, paths.runners_dir().join("proton-ge"));
        assert!(target.join("bin/wine").is_file());
        resolve(&paths, "proton-ge").unwrap();

        assert!(import_runner(&paths, "proton-ge", &source, false).is_err());
        import_runner(&paths, "proton-ge", &source, true).unwrap();
    }

    #[test]
    fn import_runner_removes_invalid_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        let source = tmp.path().join("incoming");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("README"), b"no wine here").unwrap();

        assert!(import_runner(&paths, "broken", &source, false).is_err());
        assert!(!paths.runners_dir().join("broken").exists());
    }

    #[test]
    fn proton_runtime_finds_wine_and_wineserver() {
        let tmp = tempfile::tempdir().unwrap();
        let proton = tmp.path().join("proton");
        fs::create_dir_all(tmp.path().join("files/bin")).unwrap();
        fs::write(&proton, b"#!/bin/sh\n").unwrap();
        fs::write(tmp.path().join("files/bin/wine"), b"#!/bin/sh\n").unwrap();
        fs::write(tmp.path().join("files/bin/wineserver"), b"#!/bin/sh\n").unwrap();

        let runtime = proton_runtime(&proton).unwrap();
        assert!(runtime.wine.ends_with("files/bin/wine"));
        assert!(runtime
            .wineserver
            .unwrap()
            .ends_with("files/bin/wineserver"));
        assert!(runtime.wrapper.is_none());
        assert_eq!(runtime.label, "system proton");
    }

    #[test]
    fn proton_runtime_without_wine_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let proton = tmp.path().join("proton");
        fs::write(&proton, b"#!/bin/sh\n").unwrap();
        assert!(matches!(
            proton_runtime(&proton).unwrap_err(),
            Error::Launch(_)
        ));
    }
}
