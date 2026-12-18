//! Wine / Proton-GE / Box64 / FEX-Emu runner discovery under `runners/`.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::models::{validate_id, RunnerKind};
use crate::paths::{prefix_dir, DeckPaths};
use crate::util::{copy_dir_all, ensure_symlink};

/// Architecture of an ELF executable, as recorded in its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryArch {
    X86,
    X86_64,
    Aarch64,
    Other(u16),
}

impl BinaryArch {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::X86 => "x86",
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
            Self::Other(_) => "other",
        }
    }

    pub fn is_x86(self) -> bool {
        matches!(self, Self::X86 | Self::X86_64)
    }
}

/// Read the `e_machine` field of an ELF header.
///
/// Returns `None` for non-ELF files and unreadable paths.
pub fn detect_binary_arch(path: &Path) -> Option<BinaryArch> {
    use std::io::Read;

    let mut header = [0u8; 20];
    let mut file = fs::File::open(path).ok()?;
    file.read_exact(&mut header).ok()?;
    if !header.starts_with(b"\x7fELF") {
        return None;
    }
    let machine = u16::from_le_bytes([header[18], header[19]]);
    Some(match machine {
        0x03 => BinaryArch::X86,
        0x3E => BinaryArch::X86_64,
        0xB7 => BinaryArch::Aarch64,
        other => BinaryArch::Other(other),
    })
}

fn read_uint(bytes: &[u8], offset: usize, width: usize, little_endian: bool) -> Option<u64> {
    let slice = bytes.get(offset..offset.checked_add(width)?)?;
    let mut value = 0u64;
    if little_endian {
        for (index, byte) in slice.iter().enumerate() {
            value |= (*byte as u64) << (index * 8);
        }
    } else {
        for byte in slice {
            value = (value << 8) | (*byte as u64);
        }
    }
    Some(value)
}

/// Read the `PT_INTERP` string of an ELF64 or ELF32 executable.
///
/// Returns `None` for non-ELF files, scripts, unreadable paths and binaries
/// without an interpreter segment.
pub fn elf_interpreter(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = fs::File::open(path).ok()?;
    let mut ident = [0u8; 16];
    file.read_exact(&mut ident).ok()?;
    if !ident.starts_with(b"\x7fELF") {
        return None;
    }
    let is64 = match ident[4] {
        1 => false,
        2 => true,
        _ => return None,
    };
    let little_endian = match ident[5] {
        1 => true,
        2 => false,
        _ => return None,
    };
    let header_len = if is64 { 64usize } else { 52usize };
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut header = vec![0u8; header_len];
    file.read_exact(&mut header).ok()?;

    let (phoff, phentsize, phnum, min_phentsize) = if is64 {
        (
            read_uint(&header, 32, 8, little_endian)?,
            read_uint(&header, 54, 2, little_endian)? as usize,
            read_uint(&header, 56, 2, little_endian)? as usize,
            56usize,
        )
    } else {
        (
            read_uint(&header, 28, 4, little_endian)?,
            read_uint(&header, 42, 2, little_endian)? as usize,
            read_uint(&header, 44, 2, little_endian)? as usize,
            32usize,
        )
    };
    if phentsize < min_phentsize || phnum == 0 || phnum > 1024 {
        return None;
    }

    for index in 0..phnum {
        let offset = phoff.checked_add((index as u64).checked_mul(phentsize as u64)?)?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut entry = vec![0u8; phentsize];
        file.read_exact(&mut entry).ok()?;
        let p_type = read_uint(&entry, 0, 4, little_endian)?;
        if p_type != 3 {
            continue;
        }
        let (p_offset, p_filesz) = if is64 {
            (
                read_uint(&entry, 8, 8, little_endian)?,
                read_uint(&entry, 32, 8, little_endian)?,
            )
        } else {
            (
                read_uint(&entry, 4, 4, little_endian)?,
                read_uint(&entry, 16, 4, little_endian)?,
            )
        };
        let len = p_filesz.min(4096) as usize;
        if len == 0 {
            return None;
        }
        file.seek(SeekFrom::Start(p_offset)).ok()?;
        let mut bytes = vec![0u8; len];
        file.read_exact(&mut bytes).ok()?;
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        let value = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
        return if value.is_empty() { None } else { Some(value) };
    }
    None
}

/// Is this ELF interpreter Termux's glibc loader rather than Android's Bionic?
fn is_glibc_interpreter(interpreter: &str) -> bool {
    let interpreter = interpreter.trim();
    if interpreter.is_empty() {
        return false;
    }
    if interpreter.contains("/system/bin/linker") {
        return false;
    }
    if interpreter.starts_with("/system") || interpreter.contains("/system/") {
        return false;
    }
    interpreter.contains("ld-linux")
}

/// Loader prefix for a glibc-linked program, using Termux's glibc loader.
///
/// Returns `None` when the program is native (Bionic/script/not ELF), not
/// glibc-linked, or when the glibc loader is not installed.
fn glibc_prefix(program: &Path) -> Option<Vec<String>> {
    let interpreter = elf_interpreter(program)?;
    if !is_glibc_interpreter(&interpreter) {
        return None;
    }
    let prefix = prefix_dir();
    let loader = prefix.join("glibc/lib/ld-linux-aarch64.so.1");
    if !loader.is_file() {
        return None;
    }
    let mut libs: Vec<String> = Vec::new();
    if let Some(parent) = program.parent() {
        for dir in [
            parent.join("../lib"),
            parent.join("../lib64"),
            prefix.join("glibc/lib"),
        ] {
            if !dir.is_dir() {
                continue;
            }
            let value = dir.to_string_lossy().to_string();
            if !value.is_empty() && !libs.contains(&value) {
                libs.push(value);
            }
        }
    }
    Some(vec![
        loader.to_string_lossy().to_string(),
        "--inhibit-cache".to_string(),
        "--library-path".to_string(),
        libs.join(":"),
        program.to_string_lossy().to_string(),
    ])
}

/// Prefix for a program that may be glibc-linked: returns `[ld_loader, "--inhibit-cache", "--library-path", libs, program]`
/// when the program needs Termux's glibc loader, otherwise `[program]`.
pub fn program_with_loader(program: &Path) -> Vec<String> {
    glibc_prefix(program).unwrap_or_else(|| vec![program.to_string_lossy().to_string()])
}

/// Everything needed to start Wine for a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WineRuntime {
    /// Wine launcher (`wine`, `wine64`, or inside `runners/`).
    pub wine: PathBuf,
    /// `wineserver` belonging to the same build, if found.
    pub wineserver: Option<PathBuf>,
    /// Optional CPU translator that wraps Wine (Box64, FEXInterpreter).
    pub wrapper: Option<PathBuf>,
    /// Architecture of the Wine binary, when it is an ELF executable.
    pub arch: Option<BinaryArch>,
    /// Optional translator needed to run an x86/x86_64 `wineserver`.
    pub wineserver_wrapper: Option<PathBuf>,
    pub label: String,
}

/// Build the invocation prefix for `binary`, optionally wrapped by a CPU
/// translator (Box64/FEXInterpreter), inserting Termux's glibc loader in front
/// of whichever binary is glibc-linked.
pub fn wrapped_command(wrapper: Option<&Path>, binary: &Path) -> Vec<String> {
    let binary_string = binary.to_string_lossy().to_string();
    if let Some(wrapper) = wrapper {
        if let Some(mut parts) = glibc_prefix(wrapper) {
            parts.push(binary_string);
            return parts;
        }
        let mut parts = vec![wrapper.to_string_lossy().to_string()];
        if let Some(prefix) = glibc_prefix(binary) {
            parts.extend(prefix);
        } else {
            parts.push(binary_string);
        }
        return parts;
    }
    glibc_prefix(binary).unwrap_or_else(|| vec![binary_string])
}

impl WineRuntime {
    /// Command line prefix: `[wrapper] wine`, with Termux's glibc loader in
    /// front of whichever binary is glibc-linked.
    pub fn command_prefix(&self) -> Vec<String> {
        wrapped_command(self.wrapper.as_deref(), &self.wine)
    }

    /// Full `wineserver` command, wrapped when the binary needs Box64.
    pub fn wineserver_command(&self) -> Option<Vec<String>> {
        let wineserver = self.wineserver.as_ref()?;
        Some(wrapped_command(
            self.wineserver_wrapper.as_deref(),
            wineserver,
        ))
    }
}

/// A Wine installation provided by the host prefix rather than `runners/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemWine {
    /// Stable identifier used by the `runner` field.
    pub name: String,
    /// Human-readable label, e.g. `system hangover-wine`.
    pub label: String,
    pub wine: PathBuf,
    pub wineserver: Option<PathBuf>,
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

/// The `wineserver` that belongs to a system Wine binary.
///
/// Prefers the binary's own directory, then the well-known Termux prefix
/// locations.
fn existing_wineserver(prefix: &Path, wine: &Path) -> Option<PathBuf> {
    let same_dir = wine.parent().map(|dir| dir.join("wineserver"));
    let candidates: Vec<PathBuf> = same_dir
        .into_iter()
        .chain([
            prefix.join("bin/wineserver"),
            prefix.join("glibc/bin/wineserver"),
            prefix.join("opt/hangover-wine/bin/wineserver"),
        ])
        .collect();
    first_file(&candidates)
}

/// Discover Wine installations provided by `prefix`, in preference order.
///
/// Entries are only returned when the Wine binary exists, and each `name`
/// appears once (the first match wins).
pub fn system_wine_candidates_in(prefix: &Path) -> Vec<SystemWine> {
    let mut entries: Vec<(&str, PathBuf)> = vec![
        (
            "hangover-wine",
            prefix.join("opt/hangover-wine/bin/hangover-wine"),
        ),
        ("hangover-wine", prefix.join("bin/hangover-wine")),
        ("glibc-wine", prefix.join("glibc/bin/wine")),
        ("system-wine", prefix.join("bin/wine")),
    ];
    if !prefix.join("bin/wine").is_file() {
        entries.push(("system-wine", prefix.join("bin/wine64")));
    }

    let mut candidates: Vec<SystemWine> = Vec::new();
    for (name, wine) in entries {
        if !wine.is_file() || candidates.iter().any(|c| c.name == name) {
            continue;
        }
        let wineserver = existing_wineserver(prefix, &wine);
        let label = match name {
            "system-wine" => "system wine".to_string(),
            other => format!("system {other}"),
        };
        candidates.push(SystemWine {
            name: name.to_string(),
            label,
            wine,
            wineserver,
        });
    }
    candidates
}

/// [`system_wine_candidates_in`] for the live Termux prefix.
pub fn system_wine_candidates() -> Vec<SystemWine> {
    system_wine_candidates_in(&crate::paths::prefix_dir())
}

const BOX64_REQUIRED: &str =
    "x86_64 Wine runner requires Box64. Install 'box64' from Remote Hub first";

/// Termux install command for a system Box64, shown by the UIs.
pub const BOX64_INSTALL_HINT: &str = "pkg install tur-repo && pkg install box64";

/// Sorted `runners/box64*` directories.
fn box64_runner_dirs(paths: &DeckPaths) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(paths.runners_dir())
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.to_ascii_lowercase().starts_with("box64") {
                return None;
            }
            entry.path().is_dir().then_some(entry.path())
        })
        .collect();
    dirs.sort();
    dirs
}

/// Whether a `runners/box64*/bin/box64` entry already exists (including a
/// dangling symlink).
fn has_box64_runner(paths: &DeckPaths) -> bool {
    box64_runner_dirs(paths)
        .iter()
        .any(|dir| dir.join("bin/box64").symlink_metadata().is_ok())
}

/// Find Box64 in a dedicated `runners/box64*` directory, then on `PATH`.
///
/// The scan is sorted so the same installation wins on every launch. A Box64
/// bundled inside an unrelated Wine runner is deliberately ignored.
pub fn find_box64(paths: &DeckPaths) -> Option<PathBuf> {
    for dir in box64_runner_dirs(paths) {
        let candidate = dir.join("bin/box64");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    which("box64")
}

/// Expose an already-installed system Box64 under `runners/box64-system`.
///
/// Returns the created link, or `None` when no system Box64 exists or a Box64
/// runner is already present. Best effort: callers may ignore failures.
pub fn adopt_system_box64(paths: &DeckPaths) -> Result<Option<PathBuf>> {
    let Some(system) = which("box64") else {
        return Ok(None);
    };
    if has_box64_runner(paths) {
        return Ok(None);
    }
    let link = paths.runners_dir().join("box64-system/bin/box64");
    ensure_symlink(&system, &link)?;
    Ok(Some(link))
}

/// Pick Box64 wrappers for Wine and `wineserver` based on their ELF headers.
fn box64_wrappers(
    paths: &DeckPaths,
    wine_arch: Option<BinaryArch>,
    wineserver_arch: Option<BinaryArch>,
) -> Result<(Option<PathBuf>, Option<PathBuf>)> {
    let wine_needs_box64 = wine_arch.is_some_and(BinaryArch::is_x86);
    let wineserver_needs_box64 = wineserver_arch.is_some_and(BinaryArch::is_x86);
    if !wine_needs_box64 && !wineserver_needs_box64 {
        return Ok((None, None));
    }
    let box64 = find_box64(paths).ok_or_else(|| Error::Launch(BOX64_REQUIRED.to_string()))?;
    Ok((
        wine_needs_box64.then(|| box64.clone()),
        wineserver_needs_box64.then_some(box64),
    ))
}

fn detect_kind(name: &str) -> RunnerKind {
    let name = name.to_ascii_lowercase();
    if name.contains("box64") {
        RunnerKind::Box64
    } else if name.contains("fex") {
        RunnerKind::Fex
    } else if name.contains("proton") {
        RunnerKind::Proton
    } else if name.contains("hangover") {
        // Hangover is a Wine build for Termux; the release name has no "wine".
        RunnerKind::Wine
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
        return proton_runtime(paths, &proton);
    }

    if paths.runners_dir().join(name).is_dir() {
        return resolve_named(paths, name);
    }

    if let Some(candidate) = system_wine_candidates()
        .into_iter()
        .find(|candidate| candidate.name == name)
    {
        let mut runtime = resolve_system(paths, Some(candidate.wine), candidate.wineserver)?;
        runtime.label = candidate.label;
        return Ok(runtime);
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
        let wine_arch = detect_binary_arch(&wine);
        let wineserver_arch = wineserver.as_deref().and_then(detect_binary_arch);
        let (wrapper, wineserver_wrapper) = box64_wrappers(paths, wine_arch, wineserver_arch)?;
        return Ok(WineRuntime {
            wine,
            wineserver,
            wrapper,
            arch: wine_arch,
            wineserver_wrapper,
            label: "system wine".to_string(),
        });
    }

    if let Some(runtime) = first_installed_runner(paths) {
        return Ok(runtime);
    }

    Err(Error::Launch(
        "no Wine runner found: system wine is not on PATH. \
         Download a runner from the Remote Hub (for example: \
         tdeck hub install hangover-termux) or import/install a runner."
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
        dir.join("dist/bin/wine"),
        dir.join("dist/bin/wine64"),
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
        dir.join("dist/bin/wineserver"),
        dir.join("wineserver"),
    ]);

    let kind = detect_kind(name);
    let wine_arch = detect_binary_arch(&wine);
    let wineserver_arch = wineserver.as_deref().and_then(detect_binary_arch);
    let (mut wrapper, wineserver_wrapper) = box64_wrappers(paths, wine_arch, wineserver_arch)?;
    if wrapper.is_none()
        && wineserver_wrapper.is_none()
        && kind == RunnerKind::Fex
        && matches!(wine_arch, Some(BinaryArch::Other(_)))
    {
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
        arch: wine_arch,
        wineserver_wrapper,
        label: format!("{name} ({})", kind_label(kind)),
    })
}

/// Derive the Wine runtime from a Proton installation's `proton` script.
pub(crate) fn proton_runtime(paths: &DeckPaths, proton: &Path) -> Result<WineRuntime> {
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
    let wine_arch = detect_binary_arch(&wine);
    let wineserver_arch = wineserver.as_deref().and_then(detect_binary_arch);
    let (wrapper, wineserver_wrapper) = box64_wrappers(paths, wine_arch, wineserver_arch)?;
    Ok(WineRuntime {
        wine,
        wineserver,
        wrapper,
        arch: wine_arch,
        wineserver_wrapper,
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

/// One runner shown in the UIs, with the architecture details that matter
/// for Box64 wrapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerInfo {
    pub name: String,
    pub kind: RunnerKind,
    pub wineserver: Option<PathBuf>,
    pub arch: Option<BinaryArch>,
    pub box64: Option<PathBuf>,
}

impl RunnerInfo {
    /// Human-readable label, e.g. `wine-builds-11.23 [x86_64 -> box64]`.
    pub fn display_label(&self) -> String {
        match self.arch {
            Some(arch) if arch.is_x86() && self.box64.is_some() => {
                format!("{} [{} -> box64]", self.name, arch.as_str())
            }
            Some(arch) => format!("{} [{}]", self.name, arch.as_str()),
            None => self.name.clone(),
        }
    }
}

/// Scan `runners/` for every resolvable runner with detailed architecture info.
pub fn scan_runner_info(paths: &DeckPaths) -> Vec<RunnerInfo> {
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
            let arch = runtime.arch;
            let box64 = runtime
                .wrapper
                .clone()
                .or_else(|| runtime.wineserver_wrapper.clone())
                .or_else(|| {
                    if arch.is_some_and(BinaryArch::is_x86) {
                        find_box64(paths)
                    } else {
                        None
                    }
                })
                .filter(|path| path.file_name().and_then(|name| name.to_str()) == Some("box64"));
            runners.push(RunnerInfo {
                name: name.clone(),
                kind: detect_kind(&name),
                wineserver: runtime.wineserver,
                arch,
                box64,
            });
        }
    }
    runners.sort_by(|a, b| a.name.cmp(&b.name));
    runners
}

/// Scan `runners/` for directories with a Wine binary (used by the UIs).
pub fn scan_runners(paths: &DeckPaths) -> Vec<(String, RunnerKind, Option<PathBuf>)> {
    scan_runner_info(paths)
        .into_iter()
        .map(|info| (info.name, info.kind, info.wineserver))
        .collect()
}

/// System Wine candidates followed by every installed runner.
///
/// A system candidate is skipped when a `runners/<name>` directory already
/// provides the same name.
pub fn scan_all_runner_info(paths: &DeckPaths) -> Vec<RunnerInfo> {
    let mut runners = Vec::new();
    for candidate in system_wine_candidates() {
        if paths.runners_dir().join(&candidate.name).is_dir() {
            continue;
        }
        let arch = detect_binary_arch(&candidate.wine);
        let box64 = if arch.is_some_and(BinaryArch::is_x86) {
            find_box64(paths)
        } else {
            None
        };
        runners.push(RunnerInfo {
            name: candidate.name,
            kind: RunnerKind::Wine,
            wineserver: candidate.wineserver,
            arch,
            box64,
        });
    }
    runners.extend(scan_runner_info(paths));
    runners
}

/// [`scan_all_runner_info`] reduced to `(name, kind, wineserver)`.
pub fn scan_all_runners(paths: &DeckPaths) -> Vec<(String, RunnerKind, Option<PathBuf>)> {
    scan_all_runner_info(paths)
        .into_iter()
        .map(|info| (info.name, info.kind, info.wineserver))
        .collect()
}

/// Locate a runner's 32-bit Windows builtin DLL directory (`i386-windows`).
pub fn i386_windows_builtin_dir(wine: &Path) -> Option<PathBuf> {
    wine.ancestors().skip(1).find_map(|ancestor| {
        [
            ancestor.join("lib/wine/i386-windows"),
            ancestor.join("files/lib/wine/i386-windows"),
            ancestor.join("dist/lib/wine/i386-windows"),
        ]
        .into_iter()
        .find(|candidate| candidate.is_dir())
    })
}

/// Ensure an x86_64 Wine prefix's `syswow64` has the runner's 32-bit builtin
/// libraries linked in.
///
/// Box64/Android x86_64 Wine builds copy their 64-bit builtins into
/// `system32` but not the 32-bit ones into `syswow64`, which makes 32-bit PE
/// programs fail with `could not load kernel32.dll`. Existing files (for
/// example DXVK symlinks) are preserved; a marker skips repeat work.
pub fn ensure_syswow64_builtins(runtime: &WineRuntime, prefix: &Path) -> usize {
    if runtime.arch != Some(BinaryArch::X86_64) {
        return 0;
    }
    let Some(source_dir) = i386_windows_builtin_dir(&runtime.wine) else {
        return 0;
    };
    let syswow64 = prefix.join("drive_c/windows/syswow64");
    if !syswow64.is_dir() {
        return 0;
    }
    let marker = prefix.join(".tdeck-wow64");
    let marker_value = format!("{}\n", source_dir.display());
    if fs::read_to_string(&marker).ok().as_deref() == Some(marker_value.as_str()) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(&source_dir) else {
        return 0;
    };
    let mut linked = 0;
    for entry in entries.flatten() {
        let source = entry.path();
        if !source.is_file() {
            continue;
        }
        if source
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("a"))
        {
            continue;
        }
        let Some(name) = source.file_name() else {
            continue;
        };
        let target = syswow64.join(name);
        if target.symlink_metadata().is_ok() {
            continue;
        }
        if ensure_symlink(&source, &target).is_ok() {
            linked += 1;
        }
    }
    let _ = fs::write(&marker, marker_value);
    linked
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

    fn write_elf(path: &Path, machine: u16) {
        let mut header = [0u8; 20];
        header[..4].copy_from_slice(b"\x7fELF");
        header[18..20].copy_from_slice(&machine.to_le_bytes());
        fs::write(path, header).unwrap();
    }

    fn write_script(path: &Path) {
        fs::write(path, b"#!/bin/sh\n").unwrap();
    }

    fn write_elf_with_interp(path: &Path, machine: u16, interpreter: &str) {
        let interp = interpreter.as_bytes();
        let header_len: u64 = 64;
        let ph_len: u16 = 56;
        let phoff: u64 = header_len;
        let data_offset: u64 = header_len + ph_len as u64;
        let mut bytes = vec![0u8; data_offset as usize];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2; // ELF64
        bytes[5] = 1; // little-endian
        bytes[6] = 1; // version
        bytes[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
        bytes[32..40].copy_from_slice(&phoff.to_le_bytes());
        bytes[52..54].copy_from_slice(&64u16.to_le_bytes());
        bytes[54..56].copy_from_slice(&ph_len.to_le_bytes());
        bytes[56..58].copy_from_slice(&1u16.to_le_bytes());
        // Program header: PT_INTERP.
        let p = phoff as usize;
        bytes[p..p + 4].copy_from_slice(&3u32.to_le_bytes());
        bytes[p + 4..p + 8].copy_from_slice(&4u32.to_le_bytes());
        bytes[p + 8..p + 16].copy_from_slice(&data_offset.to_le_bytes());
        let filesz = (interp.len() + 1) as u64;
        bytes[p + 32..p + 40].copy_from_slice(&filesz.to_le_bytes());
        bytes[p + 40..p + 48].copy_from_slice(&filesz.to_le_bytes());
        bytes[p + 48..p + 56].copy_from_slice(&1u64.to_le_bytes());
        bytes.extend_from_slice(interp);
        bytes.push(0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn elf_interpreter_reads_pt_interp() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("glibc-elf");
        write_elf_with_interp(&path, 0xB7, "/lib/ld-linux-aarch64.so.1");
        assert_eq!(
            elf_interpreter(&path).as_deref(),
            Some("/lib/ld-linux-aarch64.so.1")
        );

        let script = tmp.path().join("script");
        write_script(&script);
        assert_eq!(elf_interpreter(&script), None);

        let truncated = tmp.path().join("truncated");
        fs::write(&truncated, b"\x7fELF").unwrap();
        assert_eq!(elf_interpreter(&truncated), None);
        assert_eq!(elf_interpreter(&tmp.path().join("missing")), None);
    }

    #[test]
    fn bionic_interpreter_is_not_glibc() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bionic-elf");
        write_elf_with_interp(&path, 0xB7, "/system/bin/linker64");
        assert_eq!(
            elf_interpreter(&path).as_deref(),
            Some("/system/bin/linker64")
        );
        let expected = vec![path.to_string_lossy().to_string()];
        assert_eq!(program_with_loader(&path), expected);

        let script = tmp.path().join("wine-script");
        write_script(&script);
        assert_eq!(
            program_with_loader(&script),
            vec![script.to_string_lossy().to_string()]
        );
    }

    #[test]
    fn glibc_program_gets_termux_loader() {
        let loader = prefix_dir().join("glibc/lib/ld-linux-aarch64.so.1");
        if !loader.is_file() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let wine = tmp.path().join("runner/bin/wine");
        fs::create_dir_all(tmp.path().join("runner/lib")).unwrap();
        write_elf_with_interp(&wine, 0xB7, "/lib/ld-linux-aarch64.so.1");
        let wine_string = wine.to_string_lossy().to_string();

        let prefix = program_with_loader(&wine);
        assert!(prefix[0].ends_with("ld-linux-aarch64.so.1"));
        assert!(prefix.iter().any(|arg| arg == "--inhibit-cache"));
        assert!(prefix.iter().any(|arg| arg == "--library-path"));
        assert_eq!(prefix.last().map(String::as_str), Some(wine_string.as_str()));

        let runtime = WineRuntime {
            wine: wine.clone(),
            wineserver: None,
            wrapper: None,
            arch: Some(BinaryArch::Aarch64),
            wineserver_wrapper: None,
            label: "glibc wine".into(),
        };
        let command = runtime.command_prefix();
        assert!(command[0].ends_with("ld-linux-aarch64.so.1"));
        assert_eq!(command.last().map(String::as_str), Some(wine_string.as_str()));

        let wrapper = tmp.path().join("runner/bin/box64");
        write_elf_with_interp(&wrapper, 0xB7, "/lib/ld-linux-aarch64.so.1");
        let wrapper_string = wrapper.to_string_lossy().to_string();
        let mut wrapped = runtime.clone();
        wrapped.wrapper = Some(wrapper);
        let command = wrapped.command_prefix();
        assert!(command[0].ends_with("ld-linux-aarch64.so.1"));
        assert_eq!(command.last().map(String::as_str), Some(wine_string.as_str()));
        let wrapper_index = command
            .iter()
            .position(|arg| arg == &wrapper_string)
            .expect("wrapper path in command");
        assert!(wrapper_index < command.len() - 1);
    }

    fn fake_runner_arch(
        root: &Path,
        name: &str,
        wine_machine: Option<u16>,
        wineserver_machine: Option<u16>,
        with_box64: bool,
    ) -> DeckPaths {
        let paths = DeckPaths::new(root.join("deck"));
        paths.ensure_layout().unwrap();
        let dir = paths.runners_dir().join(name);
        fs::create_dir_all(dir.join("bin")).unwrap();
        match wine_machine {
            Some(machine) => write_elf(&dir.join("bin/wine"), machine),
            None => write_script(&dir.join("bin/wine")),
        }
        match wineserver_machine {
            Some(machine) => write_elf(&dir.join("bin/wineserver"), machine),
            None => write_script(&dir.join("bin/wineserver")),
        }
        if with_box64 {
            let box64 = paths.runners_dir().join("box64-v0.3.6/bin");
            fs::create_dir_all(&box64).unwrap();
            write_elf(&box64.join("box64"), 0xB7);
        }
        paths
    }

    fn fake_runner(root: &Path, name: &str, with_box64: bool) -> DeckPaths {
        fake_runner_arch(root, name, None, None, with_box64)
    }

    #[test]
    fn detect_binary_arch_reads_elf_machine() {
        let tmp = tempfile::tempdir().unwrap();
        let cases = [
            (0x03, BinaryArch::X86),
            (0x3E, BinaryArch::X86_64),
            (0xB7, BinaryArch::Aarch64),
            (0x28, BinaryArch::Other(0x28)),
        ];
        for (machine, expected) in cases {
            let path = tmp.path().join(format!("elf-{machine}"));
            write_elf(&path, machine);
            assert_eq!(detect_binary_arch(&path), Some(expected));
        }

        let script = tmp.path().join("script");
        write_script(&script);
        assert_eq!(detect_binary_arch(&script), None);
        let short = tmp.path().join("short");
        fs::write(&short, b"\x7fELF").unwrap();
        assert_eq!(detect_binary_arch(&short), None);
        assert_eq!(detect_binary_arch(&tmp.path().join("missing")), None);
    }

    #[test]
    fn arch_strings_and_x86_check() {
        assert_eq!(BinaryArch::X86.as_str(), "x86");
        assert_eq!(BinaryArch::X86_64.as_str(), "x86_64");
        assert_eq!(BinaryArch::Aarch64.as_str(), "aarch64");
        assert_eq!(BinaryArch::Other(0x28).as_str(), "other");
        assert!(BinaryArch::X86.is_x86());
        assert!(BinaryArch::X86_64.is_x86());
        assert!(!BinaryArch::Aarch64.is_x86());
        assert!(!BinaryArch::Other(0x28).is_x86());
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
        let paths = fake_runner_arch(tmp.path(), "wine-box64", Some(0x3E), Some(0x3E), true);
        let runtime = resolve(&paths, "wine-box64").unwrap();
        assert_eq!(runtime.arch, Some(BinaryArch::X86_64));
        let prefix = runtime.command_prefix();
        assert_eq!(prefix.len(), 2);
        assert!(prefix[0].ends_with("box64"));
        assert!(prefix[1].ends_with("wine"));

        let wineserver = runtime.wineserver_command().unwrap();
        assert_eq!(wineserver.len(), 2);
        assert!(wineserver[0].ends_with("box64"));
        assert!(wineserver[1].ends_with("wineserver"));
    }

    #[test]
    fn wine_builds_x86_64_runner_uses_runners_box64_for_wine_and_wineserver() {
        let tmp = tempfile::tempdir().unwrap();
        // Kron4ek Wine-Builds archive layout: bin/wine and bin/wineserver are
        // x86_64 ELF binaries and need the dedicated runners/box64-* wrapper.
        let paths = fake_runner_arch(
            tmp.path(),
            "wine-builds-11.23-staging-tkg",
            Some(0x3E),
            Some(0x3E),
            true,
        );
        let box64 = paths.runners_dir().join("box64-v0.3.6/bin/box64");
        assert!(box64.is_file());

        let runtime = resolve(&paths, "wine-builds-11.23-staging-tkg").unwrap();
        assert_eq!(runtime.arch, Some(BinaryArch::X86_64));
        assert_eq!(runtime.wrapper.as_deref(), Some(box64.as_path()));
        assert_eq!(
            runtime.wineserver_wrapper.as_deref(),
            Some(box64.as_path())
        );

        let wine = runtime.wine.to_string_lossy().to_string();
        let wineserver = runtime
            .wineserver
            .as_ref()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let box64 = box64.to_string_lossy().to_string();
        assert_eq!(runtime.command_prefix(), vec![box64.clone(), wine]);
        assert_eq!(
            runtime.wineserver_command().unwrap(),
            vec![box64, wineserver]
        );
    }

    #[test]
    fn native_aarch64_runner_stays_direct_even_with_box64() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = fake_runner_arch(tmp.path(), "purple-turnip", Some(0xB7), Some(0xB7), true);
        let runtime = resolve(&paths, "purple-turnip").unwrap();
        assert_eq!(runtime.arch, Some(BinaryArch::Aarch64));
        assert!(runtime.wrapper.is_none());
        assert!(runtime.wineserver_wrapper.is_none());
        assert_eq!(runtime.command_prefix().len(), 1);
        assert_eq!(runtime.wineserver_command().unwrap().len(), 1);
    }

    #[test]
    fn x86_runner_without_box64_reports_the_install_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = fake_runner_arch(tmp.path(), "wine-builds", Some(0x3E), Some(0x3E), false);
        if find_box64(&paths).is_some() {
            // A Box64 on the host PATH satisfies the requirement already.
            return;
        }
        match resolve(&paths, "wine-builds").unwrap_err() {
            Error::Launch(message) => assert_eq!(
                message,
                "x86_64 Wine runner requires Box64. Install 'box64' from Remote Hub first"
            ),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn x86_wineserver_is_wrapped_even_when_wine_is_native() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = fake_runner_arch(tmp.path(), "mixed", Some(0xB7), Some(0x3E), true);
        let runtime = resolve(&paths, "mixed").unwrap();
        assert!(runtime.wrapper.is_none());
        assert!(runtime.wineserver_wrapper.is_some());
        let wineserver = runtime.wineserver_command().unwrap();
        assert_eq!(wineserver.len(), 2);
        assert!(wineserver[0].ends_with("box64"));
    }

    #[test]
    fn runner_local_box64_is_not_used_for_native_runners() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = fake_runner_arch(tmp.path(), "native", Some(0xB7), Some(0xB7), false);
        let local = paths.runners_dir().join("native/bin");
        write_elf(&local.join("box64"), 0xB7);
        let runtime = resolve(&paths, "native").unwrap();
        assert!(runtime.wrapper.is_none());
        assert!(runtime.wineserver_wrapper.is_none());
    }

    #[test]
    fn box64_install_hint_is_the_termux_apt_command() {
        assert_eq!(
            BOX64_INSTALL_HINT,
            "pkg install tur-repo && pkg install box64"
        );
    }

    #[test]
    fn detects_an_existing_box64_runner_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        assert!(!has_box64_runner(&paths));

        let bin = paths.runners_dir().join("box64-system/bin");
        fs::create_dir_all(&bin).unwrap();
        assert!(!has_box64_runner(&paths));
        write_elf(&bin.join("box64"), 0xB7);
        assert!(has_box64_runner(&paths));
    }

    #[test]
    fn scan_runner_info_labels_arches_and_sorts() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = fake_runner_arch(
            tmp.path(),
            "wine-builds-11.23",
            Some(0x3E),
            Some(0x3E),
            true,
        );
        let info = scan_runner_info(&paths);
        assert_eq!(info.len(), 1);
        assert_eq!(
            info[0].display_label(),
            "wine-builds-11.23 [x86_64 -> box64]"
        );
        assert_eq!(
            info[0].box64.as_ref().map(|p| p.ends_with("box64")),
            Some(true)
        );

        // Add a native runner to the same deck and confirm stable sorting.
        let native_dir = paths.runners_dir().join("purple-turnip-v26.1.0");
        fs::create_dir_all(native_dir.join("bin")).unwrap();
        write_elf(&native_dir.join("bin/wine"), 0xB7);
        write_elf(&native_dir.join("bin/wineserver"), 0xB7);
        let info = scan_runner_info(&paths);
        assert_eq!(info.len(), 2);
        assert_eq!(info[0].name, "purple-turnip-v26.1.0");
        assert_eq!(info[0].display_label(), "purple-turnip-v26.1.0 [aarch64]");
        assert_eq!(info[1].name, "wine-builds-11.23");
        assert_eq!(
            scan_runners(&paths)
                .into_iter()
                .map(|(name, _, _)| name)
                .collect::<Vec<_>>(),
            vec!["purple-turnip-v26.1.0", "wine-builds-11.23"]
        );
    }

    #[test]
    fn hangover_runner_is_a_wine_runner() {
        assert_eq!(detect_kind("hangover-termux-9.22"), RunnerKind::Wine);
        assert_eq!(detect_kind("proton-hangover"), RunnerKind::Proton);
        assert_eq!(detect_kind("box64-hangover"), RunnerKind::Box64);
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
                assert!(message.contains("tdeck hub install hangover-termux"));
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
    fn resolves_dist_proton_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let dir = paths.runners_dir().join("proton-dist");
        fs::create_dir_all(dir.join("dist/bin")).unwrap();
        fs::write(dir.join("dist/bin/wine"), b"#!/bin/sh\n").unwrap();
        fs::write(dir.join("dist/bin/wineserver"), b"#!/bin/sh\n").unwrap();

        let runtime = resolve(&paths, "proton-dist").unwrap();
        assert_eq!(runtime.wine, dir.join("dist/bin/wine"));
        assert_eq!(
            runtime.wineserver.as_deref(),
            Some(dir.join("dist/bin/wineserver").as_path())
        );
    }

    #[test]
    fn syswow64_builtins_are_linked_for_x86_64_runners_only() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = tmp.path().join("wine-x64");
        let builtins = runner.join("lib/wine/i386-windows");
        fs::create_dir_all(&builtins).unwrap();
        fs::write(builtins.join("kernel32.dll"), b"pe32").unwrap();
        fs::write(builtins.join("libkernel32.a"), b"archive").unwrap();
        fs::create_dir_all(runner.join("bin")).unwrap();
        fs::write(runner.join("bin/wine"), b"#!/bin/sh\n").unwrap();

        let prefix = tmp.path().join("prefix");
        let syswow64 = prefix.join("drive_c/windows/syswow64");
        fs::create_dir_all(&syswow64).unwrap();
        fs::write(syswow64.join("d3d11.dll"), b"dxvk").unwrap();

        let runtime = WineRuntime {
            wine: runner.join("bin/wine"),
            wineserver: None,
            wrapper: None,
            arch: Some(BinaryArch::X86_64),
            wineserver_wrapper: None,
            label: "x64".into(),
        };
        assert_eq!(ensure_syswow64_builtins(&runtime, &prefix), 1);
        assert!(syswow64.join("kernel32.dll").symlink_metadata().is_ok());
        assert_eq!(fs::read(syswow64.join("d3d11.dll")).unwrap(), b"dxvk");
        assert!(syswow64.join("libkernel32.a").symlink_metadata().is_err());
        assert_eq!(ensure_syswow64_builtins(&runtime, &prefix), 0);

        let mut arm = runtime.clone();
        arm.arch = Some(BinaryArch::Aarch64);
        assert_eq!(ensure_syswow64_builtins(&arm, &prefix), 0);
        assert!(i386_windows_builtin_dir(&runner.join("bin/wine")).is_some());
    }

    #[test]
    fn proton_runtime_finds_wine_and_wineserver() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        let proton = tmp.path().join("proton");
        fs::create_dir_all(tmp.path().join("files/bin")).unwrap();
        fs::write(&proton, b"#!/bin/sh\n").unwrap();
        fs::write(tmp.path().join("files/bin/wine"), b"#!/bin/sh\n").unwrap();
        fs::write(tmp.path().join("files/bin/wineserver"), b"#!/bin/sh\n").unwrap();

        let runtime = proton_runtime(&paths, &proton).unwrap();
        assert!(runtime.wine.ends_with("files/bin/wine"));
        assert!(runtime
            .wineserver
            .unwrap()
            .ends_with("files/bin/wineserver"));
        assert!(runtime.wrapper.is_none());
        assert_eq!(runtime.label, "system proton");
    }

    #[test]
    fn proton_runtime_wraps_x86_binaries() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let box64 = paths.runners_dir().join("box64-v0.3.6/bin");
        fs::create_dir_all(&box64).unwrap();
        write_elf(&box64.join("box64"), 0xB7);

        let proton = tmp.path().join("proton");
        fs::create_dir_all(tmp.path().join("files/bin")).unwrap();
        fs::write(&proton, b"#!/bin/sh\n").unwrap();
        write_elf(&tmp.path().join("files/bin/wine"), 0x3E);
        write_elf(&tmp.path().join("files/bin/wineserver"), 0x3E);

        let runtime = proton_runtime(&paths, &proton).unwrap();
        assert_eq!(runtime.arch, Some(BinaryArch::X86_64));
        assert!(runtime.wrapper.is_some());
        assert!(runtime.wineserver_wrapper.is_some());
    }

    #[test]
    fn proton_runtime_without_wine_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        let proton = tmp.path().join("proton");
        fs::write(&proton, b"#!/bin/sh\n").unwrap();
        assert!(matches!(
            proton_runtime(&paths, &proton).unwrap_err(),
            Error::Launch(_)
        ));
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"#!/bin/sh\n").unwrap();
    }

    #[test]
    fn system_wine_candidates_discover_hangover_glibc_and_system() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("usr");
        touch(&prefix.join("opt/hangover-wine/bin/hangover-wine"));
        // A second hangover-wine in `bin/` must not replace the opt one.
        touch(&prefix.join("bin/hangover-wine"));
        touch(&prefix.join("glibc/bin/wine"));
        touch(&prefix.join("bin/wine"));
        // Ignored because `bin/wine` exists.
        touch(&prefix.join("bin/wine64"));
        // Fallback wineserver for the glibc binary (and the system one).
        touch(&prefix.join("bin/wineserver"));

        let candidates = system_wine_candidates_in(&prefix);
        let names: Vec<&str> = candidates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["hangover-wine", "glibc-wine", "system-wine"]);

        assert_eq!(
            candidates[0].wine,
            prefix.join("opt/hangover-wine/bin/hangover-wine")
        );
        assert_eq!(candidates[0].label, "system hangover-wine");
        assert_eq!(
            candidates[0].wineserver.as_deref(),
            Some(prefix.join("bin/wineserver").as_path())
        );

        assert_eq!(candidates[1].label, "system glibc-wine");
        assert_eq!(
            candidates[1].wineserver.as_deref(),
            Some(prefix.join("bin/wineserver").as_path())
        );

        assert_eq!(candidates[2].label, "system wine");
        assert_eq!(
            candidates[2].wineserver.as_deref(),
            Some(prefix.join("bin/wineserver").as_path())
        );
    }

    #[test]
    fn system_wine_candidates_prefer_wine64_only_without_wine() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("usr");
        touch(&prefix.join("bin/wine64"));
        touch(&prefix.join("glibc/bin/wineserver"));

        let candidates = system_wine_candidates_in(&prefix);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].name, "system-wine");
        assert_eq!(candidates[0].wine, prefix.join("bin/wine64"));
        // Same-directory wineserver is missing, then `bin/`, then `glibc/bin/`.
        assert_eq!(
            candidates[0].wineserver.as_deref(),
            Some(prefix.join("glibc/bin/wineserver").as_path())
        );
    }

    #[test]
    fn scan_all_runner_info_includes_installed_runners() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = fake_runner(tmp.path(), "proton-wine", false);
        let info = scan_all_runner_info(&paths);
        assert!(
            info.iter().any(|runner| runner.name == "proton-wine"),
            "installed runner missing from {info:?}"
        );
        let all = scan_all_runners(&paths);
        assert!(all.iter().any(|(name, _, _)| name == "proton-wine"));
    }
}
