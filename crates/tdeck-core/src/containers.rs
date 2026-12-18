//! Wine prefix (`WINEPREFIX`) management under `containers/`.
//!
//! Every container is an independent prefix. Games may share one, or each get
//! its own; TermuxDeck only ever scaffolds the directory and lets Wine own the
//! registry. A small `.tdeck-container.toml` records the architecture.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::save_game_profile;
use crate::error::{Error, Result};
use crate::models::{
    validate_id, validate_resolution, ContainerInfo, DriveMap, GameConfig, WineArch,
};
use crate::paths::DeckPaths;
use crate::util::{
    atomic_write, copy_dir_all, ensure_symlink, list_dirs, now_unix, remove_file_if_exists,
};
use crate::x11::X11Backend;

/// Everything removed by [`clean_test_artifacts`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CleanReport {
    pub containers: Vec<String>,
    pub games: Vec<String>,
}

/// Metadata file written at the root of every container.
pub const META_FILE: &str = ".tdeck-container.toml";

/// Android storage locations mapped into a new container when present.
const ANDROID_DRIVE_MAPS: [(&str, &str); 2] = [
    ("d", "/sdcard/Download"),
    ("e", "/sdcard/Games"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ContainerMeta {
    #[serde(default)]
    arch: WineArch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wine_version: Option<String>,
    #[serde(default)]
    created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drive_maps: Vec<DriveMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_driver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_x11_backend: Option<X11Backend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_dxvk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_perf_preset: Option<crate::tweaks::PerfPreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_tweaks: Option<crate::tweaks::Tweaks>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub default_env: BTreeMap<String, String>,
}

/// Create a prefix skeleton, or return the existing one unchanged.
pub fn create_container(
    paths: &DeckPaths,
    name: &str,
    arch: WineArch,
) -> Result<ContainerInfo> {
    create_container_with(paths, name, arch, None, None)
}

/// Create a prefix skeleton with direct-launch defaults, or return the
/// existing one unchanged.
///
/// Driver and runner follow the same normalization as
/// [`set_container_driver`] and [`set_container_runner`]. Existing containers
/// are never overwritten, so their recorded defaults win.
pub fn create_container_with(
    paths: &DeckPaths,
    name: &str,
    arch: WineArch,
    driver: Option<String>,
    runner: Option<String>,
) -> Result<ContainerInfo> {
    validate_id(name, "container")?;
    let path = paths.containers_dir().join(name);
    if path.join("drive_c/windows").is_dir() || path.join(META_FILE).is_file() {
        return load_container(paths, name);
    }

    let driver = normalize_driver(driver.as_deref())?;
    let runner = normalize_runner(runner.as_deref())?;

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
    ensure_unix_drive(&path)?;

    let mut meta = ContainerMeta {
        arch,
        wine_version: None,
        created_at: now_unix(),
        windows_version: None,
        services_mode: None,
        drive_maps: Vec::new(),
        default_driver: driver,
        default_runner: runner,
        default_x11_backend: None,
        default_dxvk: None,
        default_resolution: None,
        default_perf_preset: None,
        default_tweaks: None,
        default_env: BTreeMap::new(),
    };
    link_auto_drives(&path, &auto_drive_candidates(), &mut meta);
    write_meta(&path, &meta)?;
    load_container(paths, name)
}

/// Ensure the standard `z:` drive (`/`) exists in a prefix.
///
/// Wine maps every Unix path outside `drive_c` through `z:`; without it,
/// starting a process with a working directory under `/data/data/...` logs
/// `could not open working directory` and falls back to `C:\windows`.
pub fn ensure_unix_drive(container: &Path) -> Result<()> {
    let dosdevices = container.join("dosdevices");
    fs::create_dir_all(&dosdevices)
        .map_err(|e| Error::io(format!("create {}", dosdevices.display()), e))?;
    ensure_symlink(Path::new("/"), &dosdevices.join("z:"))
}

/// Normalize a driver name: blank and `system` mean the host Vulkan setup.
fn normalize_driver(driver: Option<&str>) -> Result<Option<String>> {
    let driver = driver
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter(|value| !value.eq_ignore_ascii_case("system"))
        .map(str::to_string);
    if let Some(driver) = &driver {
        validate_id(driver, "driver")?;
    }
    Ok(driver)
}

/// Normalize a runner name: blank, `wine` and `system` mean system Wine.
fn normalize_runner(runner: Option<&str>) -> Result<Option<String>> {
    let runner = runner
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter(|value| {
            !value.eq_ignore_ascii_case("wine") && !value.eq_ignore_ascii_case("system")
        })
        .map(str::to_string);
    if let Some(runner) = &runner {
        validate_id(runner, "runner")?;
    }
    Ok(runner)
}

/// Host directories that exist and should be mapped into a fresh container.
fn auto_drive_candidates() -> Vec<(&'static str, PathBuf)> {
    // Unit tests must not depend on the host's `/sdcard` contents.
    if cfg!(test) {
        return Vec::new();
    }
    ANDROID_DRIVE_MAPS
        .iter()
        .map(|(letter, target)| (*letter, PathBuf::from(target)))
        .filter(|(_, target)| target.is_dir())
        .collect()
}

/// Best-effort links for existing host directories; absent targets are skipped.
fn link_auto_drives(path: &Path, candidates: &[(&str, PathBuf)], meta: &mut ContainerMeta) {
    for (letter, target) in candidates {
        if !target.is_dir() {
            continue;
        }
        let link = path.join("dosdevices").join(format!("{letter}:"));
        if link.symlink_metadata().is_ok() {
            continue;
        }
        if ensure_symlink(target, &link).is_ok() {
            meta.drive_maps.push(DriveMap {
                letter: (*letter).to_string(),
                target: target.display().to_string(),
            });
        }
    }
    meta.drive_maps.sort_by(|a, b| a.letter.cmp(&b.letter));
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
    let meta = meta.unwrap_or(ContainerMeta {
        arch,
        wine_version: None,
        created_at: 0,
        windows_version: None,
        services_mode: None,
        drive_maps: Vec::new(),
        default_driver: None,
        default_runner: None,
        default_x11_backend: None,
        default_dxvk: None,
        default_resolution: None,
        default_perf_preset: None,
        default_tweaks: None,
        default_env: BTreeMap::new(),
    });
    Ok(ContainerInfo {
        name: name.to_string(),
        path,
        arch,
        wine_version: meta.wine_version,
        game_count: 0,
        windows_version: meta.windows_version,
        services_mode: meta.services_mode,
        drive_maps: meta.drive_maps,
        default_driver: meta.default_driver,
        default_runner: meta.default_runner,
        default_x11_backend: meta.default_x11_backend,
        default_dxvk: meta.default_dxvk,
        default_resolution: meta.default_resolution,
        default_perf_preset: meta.default_perf_preset,
        default_tweaks: meta.default_tweaks,
        default_env: meta.default_env,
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
        windows_version: None,
        services_mode: None,
        drive_maps: Vec::new(),
        default_driver: None,
        default_runner: None,
        default_x11_backend: None,
        default_dxvk: None,
        default_resolution: None,
        default_perf_preset: None,
        default_tweaks: None,
        default_env: BTreeMap::new(),
    });
    meta.wine_version = Some(version.to_string());
    write_meta(&info.path, &meta)
}

/// Path of a container, without checking that it exists.
pub fn container_path(paths: &DeckPaths, name: &str) -> PathBuf {
    paths.containers_dir().join(name)
}

/// Defaults used when a container is launched without a game profile.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContainerDefaults {
    /// Driver name; `None` uses the system Vulkan setup.
    pub driver: Option<String>,
    /// DXVK build name; `None` leaves the prefix untouched.
    pub dxvk: Option<String>,
    /// Virtual-desktop resolution; `None` uses `1280x720`.
    pub resolution: Option<String>,
    /// Performance preset; `None` uses `Balanced`.
    pub perf_preset: Option<crate::tweaks::PerfPreset>,
    /// External Android X11 client; `None` uses Auto.
    pub x11_backend: Option<X11Backend>,
    /// Full tweak set; `None` falls back to the performance preset.
    pub tweaks: Option<crate::tweaks::Tweaks>,
    /// Extra environment variables applied to direct launches.
    pub env: BTreeMap<String, String>,
}

impl ContainerDefaults {
    /// Read the launch defaults recorded for a container.
    pub fn from_info(info: &ContainerInfo) -> Self {
        Self {
            driver: info.default_driver.clone(),
            dxvk: info.default_dxvk.clone(),
            resolution: info.default_resolution.clone(),
            perf_preset: info.default_perf_preset,
            x11_backend: info.default_x11_backend,
            tweaks: info.default_tweaks.clone(),
            env: info.default_env.clone(),
        }
    }
}

fn normalized_optional(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Store the defaults used when launching this container directly.
///
/// Empty driver / DXVK names mean "unset"; a resolution must look like
/// `WIDTHxHEIGHT`. All other metadata is preserved.
pub fn set_container_defaults(
    paths: &DeckPaths,
    name: &str,
    defaults: &ContainerDefaults,
) -> Result<()> {
    let resolution = match defaults
        .resolution
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => {
            validate_resolution(value)?;
            Some(value.to_string())
        }
        None => None,
    };
    let info = load_container(paths, name)?;
    let mut meta = read_or_new_meta(&info);
    meta.default_driver = normalized_optional(&defaults.driver);
    meta.default_dxvk = normalized_optional(&defaults.dxvk);
    meta.default_resolution = resolution;
    meta.default_perf_preset = defaults.perf_preset;
    meta.default_x11_backend = defaults.x11_backend;
    meta.default_tweaks = defaults.tweaks.clone();
    meta.default_env = defaults.env.clone();
    write_meta(&info.path, &meta)
}

/// Store the tweaks used for direct container launches.
///
/// `None` clears the override so the container's performance preset applies.
/// All other metadata is preserved.
pub fn set_container_tweaks(
    paths: &DeckPaths,
    name: &str,
    tweaks: Option<&crate::tweaks::Tweaks>,
) -> Result<()> {
    let info = load_container(paths, name)?;
    let mut meta = read_or_new_meta(&info);
    meta.default_tweaks = tweaks.cloned();
    write_meta(&info.path, &meta)
}

/// Store extra environment variables for direct container launches.
///
/// An empty map clears the override. All other metadata is preserved.
pub fn set_container_env(
    paths: &DeckPaths,
    name: &str,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    let info = load_container(paths, name)?;
    let mut meta = read_or_new_meta(&info);
    meta.default_env = env.clone();
    write_meta(&info.path, &meta)
}

/// Store the runner used for direct container launches.
///
/// `wine`/`system` are normalized to None (implicit system Wine); an empty
/// value clears the recorded runner. All other metadata is preserved.
pub fn set_container_runner(paths: &DeckPaths, name: &str, runner: Option<&str>) -> Result<()> {
    let runner = normalize_runner(runner)?;
    let info = load_container(paths, name)?;
    let mut meta = read_or_new_meta(&info);
    meta.default_runner = runner;
    write_meta(&info.path, &meta)
}

/// Store the driver used for direct container launches.
///
/// Blank and `system` are normalized to `None` (the host Vulkan setup). All
/// other metadata is preserved.
pub fn set_container_driver(
    paths: &DeckPaths,
    name: &str,
    driver: Option<&str>,
) -> Result<()> {
    let driver = normalize_driver(driver)?;
    let info = load_container(paths, name)?;
    let mut meta = read_or_new_meta(&info);
    meta.default_driver = driver;
    write_meta(&info.path, &meta)
}

/// Store the DXVK build used for direct container launches.
///
/// Blank, `none` and `off` are normalized to `None` (leave the prefix
/// untouched). All other metadata is preserved.
pub fn set_container_dxvk(paths: &DeckPaths, name: &str, dxvk: Option<&str>) -> Result<()> {
    let dxvk = dxvk
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter(|value| {
            !value.eq_ignore_ascii_case("none") && !value.eq_ignore_ascii_case("off")
        })
        .map(str::to_string);
    let info = load_container(paths, name)?;
    let mut meta = read_or_new_meta(&info);
    meta.default_dxvk = dxvk;
    write_meta(&info.path, &meta)
}

/// Copy an existing container's whole prefix to a new container id.
///
/// Symlinks are recreated rather than followed and the metadata file is copied
/// verbatim. Refuses to overwrite an existing target container.
pub fn clone_container(paths: &DeckPaths, source: &str, target: &str) -> Result<ContainerInfo> {
    validate_id(source, "container")?;
    validate_id(target, "container")?;
    let info = load_container(paths, source)?;
    let destination = paths.containers_dir().join(target);
    if destination.symlink_metadata().is_ok() {
        return Err(Error::Container(format!(
            "container '{target}' already exists"
        )));
    }
    copy_dir_all(&info.path, &destination)?;
    load_container(paths, target)
}

/// Record and, when possible, apply the Windows version a prefix reports.
pub fn set_windows_version(paths: &DeckPaths, name: &str, version: &str) -> Result<()> {
    let version = version.trim();
    let (current_version, current_build, product_name) = windows_registry_values(version)
        .ok_or_else(|| {
            Error::InvalidConfig(format!(
                "unsupported Windows version '{version}' (expected Windows 10, Windows 11, Windows 7 or Windows XP)"
            ))
        })?;
    let info = load_container(paths, name)?;
    let mut meta = read_or_new_meta(&info);
    meta.windows_version = Some(version.to_string());
    write_meta(&info.path, &meta)?;

    let registry = info.path.join("system.reg");
    if let Ok(text) = fs::read_to_string(&registry) {
        let updated = rewrite_system_reg(&text, current_version, current_build, product_name);
        if updated != text {
            let _ = atomic_write(&registry, updated);
        }
    }
    Ok(())
}

/// Set the services preset recorded for a prefix (`essential` or `full`).
pub fn set_services_mode(paths: &DeckPaths, name: &str, mode: &str) -> Result<()> {
    let normalized = if mode.eq_ignore_ascii_case("essential") {
        "essential"
    } else if mode.eq_ignore_ascii_case("full") {
        "full"
    } else {
        return Err(Error::InvalidConfig(format!(
            "invalid services mode '{mode}' (expected 'essential' or 'full')"
        )));
    };
    let info = load_container(paths, name)?;
    let mut meta = read_or_new_meta(&info);
    meta.services_mode = Some(normalized.to_string());
    write_meta(&info.path, &meta)
}

/// Map a drive letter to an absolute host path, replacing any existing map.
pub fn add_drive_map(
    paths: &DeckPaths,
    name: &str,
    letter: &str,
    target: &Path,
) -> Result<()> {
    set_drive_map(paths, name, letter, target)
}

/// Remove a drive mapping and its symlink; the host target is untouched.
pub fn remove_drive_map(paths: &DeckPaths, name: &str, letter: &str) -> Result<()> {
    let letter = validate_drive_letter(letter)?;
    let info = load_container(paths, name)?;
    remove_file_if_exists(&drive_link(&info, &letter))?;
    let mut meta = read_or_new_meta(&info);
    meta.drive_maps
        .retain(|map| !map.letter.eq_ignore_ascii_case(&letter));
    write_meta(&info.path, &meta)
}

/// Point an existing (or new) drive letter at another absolute host path.
pub fn set_drive_map(
    paths: &DeckPaths,
    name: &str,
    letter: &str,
    target: &Path,
) -> Result<()> {
    let letter = validate_drive_letter(letter)?;
    validate_drive_target(target)?;
    let info = load_container(paths, name)?;
    let link = drive_link(&info, &letter);
    remove_file_if_exists(&link)?;
    ensure_symlink(target, &link)?;
    store_drive_map(&info, &letter, target)
}

fn store_drive_map(info: &ContainerInfo, letter: &str, target: &Path) -> Result<()> {
    let mut meta = read_or_new_meta(info);
    meta.drive_maps
        .retain(|map| !map.letter.eq_ignore_ascii_case(letter));
    meta.drive_maps.push(DriveMap {
        letter: letter.to_string(),
        target: target.display().to_string(),
    });
    meta.drive_maps.sort_by(|a, b| a.letter.cmp(&b.letter));
    write_meta(&info.path, &meta)
}

fn read_or_new_meta(info: &ContainerInfo) -> ContainerMeta {
    read_meta(&info.path).unwrap_or(ContainerMeta {
        arch: info.arch,
        wine_version: info.wine_version.clone(),
        created_at: now_unix(),
        windows_version: info.windows_version.clone(),
        services_mode: info.services_mode.clone(),
        drive_maps: info.drive_maps.clone(),
        default_driver: info.default_driver.clone(),
        default_runner: info.default_runner.clone(),
        default_x11_backend: info.default_x11_backend,
        default_dxvk: info.default_dxvk.clone(),
        default_resolution: info.default_resolution.clone(),
        default_perf_preset: info.default_perf_preset,
        default_tweaks: info.default_tweaks.clone(),
        default_env: info.default_env.clone(),
    })
}

fn validate_drive_letter(letter: &str) -> Result<String> {
    let mut chars = letter.chars();
    let ch = chars
        .next()
        .ok_or_else(|| Error::InvalidConfig("drive letter is empty".into()))?;
    if chars.next().is_some() || !ch.is_ascii_alphabetic() {
        return Err(Error::InvalidConfig(format!(
            "invalid drive letter '{letter}': expected a single ASCII letter"
        )));
    }
    let lower = ch.to_ascii_lowercase();
    if lower == 'c' {
        return Err(Error::InvalidConfig(format!(
            "drive letter '{letter}' is reserved by the prefix"
        )));
    }
    Ok(lower.to_string())
}

fn validate_drive_target(target: &Path) -> Result<()> {
    if !target.is_absolute() {
        return Err(Error::InvalidConfig(format!(
            "drive target must be an absolute path: {}",
            target.display()
        )));
    }
    Ok(())
}

fn drive_link(info: &ContainerInfo, letter: &str) -> PathBuf {
    info.path.join("dosdevices").join(format!("{letter}:"))
}

fn windows_registry_values(version: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match version {
        "Windows 10" => Some(("10.0", "19045", "Microsoft Windows 10")),
        "Windows 11" => Some(("10.0", "22631", "Microsoft Windows 11")),
        "Windows 7" => Some(("6.1", "7601", "Microsoft Windows 7")),
        "Windows XP" => Some(("5.1", "2600", "Microsoft Windows XP")),
        _ => None,
    }
}

fn is_current_version_section(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') {
        return false;
    }
    let Some(end) = trimmed.find(']') else {
        return false;
    };
    let header = &trimmed[1..end];
    let normalized = header.replace("\\\\", "\\");
    normalized.eq_ignore_ascii_case("Software\\Microsoft\\Windows NT\\CurrentVersion")
}

fn rewrite_system_reg(
    text: &str,
    current_version: &str,
    current_build: &str,
    product_name: &str,
) -> String {
    let replacements = [
        ("CurrentVersion", current_version),
        ("CurrentBuild", current_build),
        ("ProductName", product_name),
    ];
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        out.push(line.to_string());
        if !is_current_version_section(line) {
            index += 1;
            continue;
        }
        index += 1;
        let mut seen = [false; 3];
        while index < lines.len() && !lines[index].trim_start().starts_with('[') {
            let body = lines[index];
            let trimmed = body.trim();
            let replacement = replacements
                .iter()
                .enumerate()
                .find(|(_, (key, _))| trimmed.starts_with(&format!("\"{key}\"=")))
                .map(|(slot, (key, value))| (slot, format!("\"{key}\"=\"{value}\"")));
            match replacement {
                Some((slot, mut rewritten)) => {
                    if body.ends_with('\r') {
                        rewritten.push('\r');
                    }
                    out.push(rewritten);
                    seen[slot] = true;
                }
                None => out.push(body.to_string()),
            }
            index += 1;
        }
        let mut trailing = Vec::new();
        while matches!(out.last(), Some(line) if line.trim().is_empty()) {
            if let Some(line) = out.pop() {
                trailing.push(line);
            }
        }
        trailing.reverse();
        for (slot, (key, value)) in replacements.iter().enumerate() {
            if !seen[slot] {
                out.push(format!("\"{key}\"=\"{value}\""));
            }
        }
        out.extend(trailing);
    }
    out.join("\n")
}

/// Does this directory look like a Wine prefix?
pub fn looks_like_prefix(path: &Path) -> bool {
    path.join("drive_c").is_dir() || path.join("system.reg").is_file()
}

/// Delete a container directory.
///
/// Unless `force` is set, every game profile that still references the
/// container is detached first: its `container` field is set to `default` and
/// the profile is saved back to disk. The `default` container is created when
/// it does not exist yet. Forcing the deletion leaves game profiles untouched.
///
/// Deleting `default` itself never rewrites game profiles. Returns
/// [`Error::NotFound`] when the container is absent.
pub fn delete_container(
    paths: &DeckPaths,
    name: &str,
    force: bool,
    games: &[GameConfig],
) -> Result<()> {
    let info = load_container(paths, name)?;
    if !force && name != "default" {
        let users: Vec<&GameConfig> = games
            .iter()
            .filter(|game| game.container == name)
            .collect();
        if !users.is_empty() {
            let default_path = paths.containers_dir().join("default");
            if !default_path.is_dir() {
                create_container(paths, "default", WineArch::Win64)?;
            }
            for game in users {
                let mut detached = game.clone();
                detached.container = "default".to_string();
                save_game_profile(&paths.games_dir(), &detached)?;
            }
        }
    }
    fs::remove_dir_all(&info.path)
        .map_err(|e| Error::io(format!("remove {}", info.path.display()), e))?;
    Ok(())
}

fn is_test_game_id(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    [
        "rt-", "rv", "wh-", "smoke-", "test-", "fresh-", "perf",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn is_test_game_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    lower.starts_with("rt ")
        || lower.starts_with("rv ")
        || lower.starts_with("wh ")
        || lower.starts_with("smoke")
        || lower.starts_with("test")
}

fn is_test_game(game: &GameConfig, file_stem: &str) -> bool {
    game.container != "default"
        || is_test_game_id(&game.id)
        || is_test_game_id(file_stem)
        || is_test_game_title(&game.title)
}

fn test_game_entries(paths: &DeckPaths) -> Result<Vec<(String, PathBuf)>> {
    let dir = paths.games_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(Error::io(format!("read {}", dir.display()), err)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| Error::io(format!("read {}", dir.display()), err))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|err| Error::io(format!("stat {}", path.display()), err))?;
        if !file_type.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("")
            .to_string();
        let (id, remove) = match crate::config::load_game_file(&path) {
            Ok(game) => {
                let id = if game.id.is_empty() {
                    stem.clone()
                } else {
                    game.id.clone()
                };
                (id, is_test_game(&game, &stem))
            }
            Err(_) => (stem.clone(), is_test_game_id(&stem)),
        };
        if remove {
            found.push((id, path));
        }
    }
    found.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    Ok(found)
}

fn test_container_entries(paths: &DeckPaths) -> Result<Vec<(String, PathBuf)>> {
    let dir = paths.containers_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(Error::io(format!("read {}", dir.display()), err)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| Error::io(format!("read {}", dir.display()), err))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "default" {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|err| Error::io(format!("stat {}", path.display()), err))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        found.push((name, path));
    }
    found.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(found)
}

/// List what [`clean_test_artifacts`] would remove, without deleting anything.
pub fn preview_test_artifacts(paths: &DeckPaths) -> Result<CleanReport> {
    Ok(CleanReport {
        containers: test_container_entries(paths)?
            .into_iter()
            .map(|(name, _)| name)
            .collect(),
        games: test_game_entries(paths)?
            .into_iter()
            .map(|(id, _)| id)
            .collect(),
    })
}

/// Remove leftover test containers and test game profiles from the deck root.
///
/// Keeps the `default` container, real games that target `default` (for
/// example `aio32.toml` / `aio64.toml`), and everything under `drivers/`,
/// `dxvk/`, `runners/`, `translators/`, `vkd3d/`, `runtime/`, `cache/` and
/// `logs/`. Games are removed before containers so `delete_container`'s
/// re-homing to `default` never preserves a test profile. Idempotent.
pub fn clean_test_artifacts(paths: &DeckPaths) -> Result<CleanReport> {
    let mut report = CleanReport::default();

    // Games first: deleting a container detaches games to `default`, which
    // would keep a test profile alive if containers were removed first.
    for (id, path) in test_game_entries(paths)? {
        fs::remove_file(&path)
            .map_err(|err| Error::io(format!("remove {}", path.display()), err))?;
        report.games.push(id);
    }

    for (name, path) in test_container_entries(paths)? {
        fs::remove_dir_all(&path)
            .map_err(|err| Error::io(format!("remove {}", path.display()), err))?;
        report.containers.push(name);
    }

    Ok(report)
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
    fn creates_the_unix_z_drive() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "witcher", WineArch::Win64).unwrap();

        let link = info.path.join("dosdevices/z:");
        assert!(link.symlink_metadata().is_ok());
        assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("/"));
    }

    #[test]
    fn ensure_unix_drive_repairs_an_old_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("legacy");
        fs::create_dir_all(prefix.join("drive_c")).unwrap();

        ensure_unix_drive(&prefix).unwrap();
        ensure_unix_drive(&prefix).unwrap();
        assert_eq!(
            fs::read_link(prefix.join("dosdevices/z:")).unwrap(),
            PathBuf::from("/")
        );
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
    fn delete_detaches_games_to_default_and_saves_them() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "shared", WineArch::Win64).unwrap();
        let mut game = GameConfig::sample("one");
        game.container = "shared".into();
        save_game_profile(&paths.games_dir(), &game).unwrap();

        delete_container(&paths, "shared", false, &[game]).unwrap();
        assert!(!info.path.exists());
        assert!(paths.containers_dir().join("default").is_dir());
        let saved = crate::config::find_game(&paths.games_dir(), "one").unwrap();
        assert_eq!(saved.container, "default");
    }

    #[test]
    fn force_delete_leaves_game_profiles_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "shared", WineArch::Win64).unwrap();
        let mut game = GameConfig::sample("one");
        game.container = "shared".into();
        save_game_profile(&paths.games_dir(), &game).unwrap();

        delete_container(&paths, "shared", true, &[game]).unwrap();
        assert!(!info.path.exists());
        assert!(!paths.containers_dir().join("default").exists());
        let saved = crate::config::find_game(&paths.games_dir(), "one").unwrap();
        assert_eq!(saved.container, "shared");
    }

    #[test]
    fn delete_default_does_not_rewrite_game_profiles() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "default", WineArch::Win64).unwrap();
        let mut game = GameConfig::sample("one");
        game.container = "default".into();
        save_game_profile(&paths.games_dir(), &game).unwrap();

        delete_container(&paths, "default", false, &[game]).unwrap();
        assert!(!info.path.exists());
        let saved = crate::config::find_game(&paths.games_dir(), "one").unwrap();
        assert_eq!(saved.container, "default");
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

    #[test]
    fn old_meta_without_new_fields_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let dir = paths.containers_dir().join("legacy");
        fs::create_dir_all(dir.join("drive_c/windows/system32")).unwrap();
        fs::write(dir.join(META_FILE), "arch = \"win64\"\ncreated_at = 1\n").unwrap();

        let info = load_container(&paths, "legacy").unwrap();
        assert_eq!(info.arch, WineArch::Win64);
        assert_eq!(info.windows_version, None);
        assert_eq!(info.services_mode, None);
        assert!(info.drive_maps.is_empty());
        assert_eq!(info.default_driver, None);
        assert_eq!(info.default_runner, None);
        assert_eq!(info.default_dxvk, None);
        assert_eq!(info.default_resolution, None);
        assert_eq!(info.default_perf_preset, None);
        assert_eq!(info.default_tweaks, None);
        assert!(info.default_env.is_empty());
    }

    #[test]
    fn clone_copies_prefix_files_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let source = create_container(&paths, "src", WineArch::Win64).unwrap();
        fs::write(source.path.join("drive_c/game.exe"), b"bin").unwrap();
        set_windows_version(&paths, "src", "Windows 11").unwrap();
        set_services_mode(&paths, "src", "FULL").unwrap();
        set_container_defaults(
            &paths,
            "src",
            &ContainerDefaults {
                driver: Some("turnip".into()),
                dxvk: Some("2.5.3".into()),
                resolution: Some("1600x720".into()),
                perf_preset: Some(crate::tweaks::PerfPreset::Battery),
                x11_backend: Some(X11Backend::TermuxX11Extra),
                tweaks: None,
                env: BTreeMap::new(),
            },
        )
        .unwrap();
        set_container_runner(&paths, "src", Some("proton-ge-9-20")).unwrap();

        let clone = clone_container(&paths, "src", "dst").unwrap();
        assert_eq!(
            fs::read(clone.path.join("drive_c/game.exe")).unwrap(),
            b"bin".to_vec()
        );
        assert_eq!(
            fs::read_link(clone.path.join("dosdevices/c:")).unwrap(),
            PathBuf::from("../drive_c")
        );
        assert_eq!(
            fs::read(clone.path.join(META_FILE)).unwrap(),
            fs::read(source.path.join(META_FILE)).unwrap()
        );
        assert_eq!(clone.windows_version.as_deref(), Some("Windows 11"));
        assert_eq!(clone.services_mode.as_deref(), Some("full"));
        assert_eq!(clone.default_driver.as_deref(), Some("turnip"));
        assert_eq!(clone.default_runner.as_deref(), Some("proton-ge-9-20"));
        assert_eq!(clone.default_dxvk.as_deref(), Some("2.5.3"));
        assert_eq!(clone.default_resolution.as_deref(), Some("1600x720"));
        assert_eq!(clone.default_x11_backend, Some(X11Backend::TermuxX11Extra));
        assert_eq!(
            clone.default_perf_preset,
            Some(crate::tweaks::PerfPreset::Battery)
        );
        assert!(clone_container(&paths, "src", "dst").is_err());
    }

    #[test]
    fn drive_map_adds_and_removes_link_without_touching_target() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "prefix", WineArch::Win64).unwrap();
        let target = tmp.path().join("games");
        fs::create_dir_all(&target).unwrap();

        add_drive_map(&paths, "prefix", "e", &target).unwrap();
        assert_eq!(
            fs::read_link(info.path.join("dosdevices/e:")).unwrap(),
            target
        );
        let loaded = load_container(&paths, "prefix").unwrap();
        assert_eq!(
            loaded.drive_maps,
            vec![DriveMap {
                letter: "e".into(),
                target: target.display().to_string(),
            }]
        );

        remove_drive_map(&paths, "prefix", "e").unwrap();
        assert!(info.path.join("dosdevices/e:").symlink_metadata().is_err());
        assert!(target.is_dir());
        assert!(load_container(&paths, "prefix").unwrap().drive_maps.is_empty());
        assert!(add_drive_map(&paths, "prefix", "c", &target).is_err());
    }

    #[test]
    fn set_drive_map_repoints_existing_letter() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "prefix", WineArch::Win64).unwrap();
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();

        add_drive_map(&paths, "prefix", "e", &first).unwrap();
        set_drive_map(&paths, "prefix", "E", &second).unwrap();
        assert_eq!(
            fs::read_link(info.path.join("dosdevices/e:")).unwrap(),
            second
        );
        let loaded = load_container(&paths, "prefix").unwrap();
        assert_eq!(loaded.drive_maps.len(), 1);
        assert_eq!(loaded.drive_maps[0].target, second.display().to_string());
    }

    #[test]
    fn drive_d_can_be_mapped_and_repointed() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "prefix", WineArch::Win64).unwrap();
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();

        add_drive_map(&paths, "prefix", "d", &first).unwrap();
        assert_eq!(
            fs::read_link(info.path.join("dosdevices/d:")).unwrap(),
            first
        );

        // `add_drive_map` replaces an existing link instead of failing.
        add_drive_map(&paths, "prefix", "D", &second).unwrap();
        assert_eq!(
            fs::read_link(info.path.join("dosdevices/d:")).unwrap(),
            second
        );
        let loaded = load_container(&paths, "prefix").unwrap();
        assert_eq!(loaded.drive_maps.len(), 1);
        assert_eq!(loaded.drive_maps[0].letter, "d");
        assert_eq!(loaded.drive_maps[0].target, second.display().to_string());
    }

    #[test]
    fn auto_drive_links_only_existing_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "auto", WineArch::Win64).unwrap();
        let download = tmp.path().join("Download");
        let missing = tmp.path().join("Games");
        fs::create_dir_all(&download).unwrap();

        let mut meta = read_or_new_meta(&info);
        link_auto_drives(
            &info.path,
            &[("d", download.clone()), ("e", missing)],
            &mut meta,
        );

        assert_eq!(
            fs::read_link(info.path.join("dosdevices/d:")).unwrap(),
            download
        );
        assert!(info.path.join("dosdevices/e:").symlink_metadata().is_err());
        assert_eq!(meta.drive_maps.len(), 1);
        assert_eq!(meta.drive_maps[0].letter, "d");
        assert_eq!(meta.drive_maps[0].target, download.display().to_string());
    }

    #[test]
    fn windows_version_stores_meta_and_rewrites_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "win", WineArch::Win64).unwrap();
        let registry = info.path.join("system.reg");
        fs::write(
            &registry,
            concat!(
                "[Software\\\\Microsoft\\\\Windows NT\\\\CurrentVersion]\r\n",
                "\"CurrentVersion\"=\"6.1\"\r\n",
                "\"CurrentBuild\"=\"7600\"\r\n",
                "\"ProductName\"=\"Microsoft Windows 7\"\r\n",
                "\"Other\"=\"keep\"\r\n",
                "\r\n",
                "[Other\\\\Section]\r\n",
                "\"CurrentVersion\"=\"keep\"\r\n",
            ),
        )
        .unwrap();

        set_windows_version(&paths, "win", "Windows 10").unwrap();
        let text = fs::read_to_string(&registry).unwrap();
        assert!(text.contains("\"CurrentVersion\"=\"10.0\"\r"));
        assert!(text.contains("\"CurrentBuild\"=\"19045\"\r"));
        assert!(text.contains("\"ProductName\"=\"Microsoft Windows 10\"\r"));
        assert!(text.contains("\"Other\"=\"keep\"\r"));
        assert!(text.contains("[Other\\\\Section]"));
        assert!(text.contains("\"CurrentVersion\"=\"keep\"\r"));
        assert_eq!(
            load_container(&paths, "win").unwrap().windows_version.as_deref(),
            Some("Windows 10")
        );
    }

    #[test]
    fn windows_version_inserts_missing_values_and_survives_missing_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "win", WineArch::Win64).unwrap();
        fs::write(
            info.path.join("system.reg"),
            "[Software\\\\Microsoft\\\\Windows NT\\\\CurrentVersion]\n\n[Other\\\\Section]\n",
        )
        .unwrap();
        set_windows_version(&paths, "win", "Windows XP").unwrap();
        let text = fs::read_to_string(info.path.join("system.reg")).unwrap();
        assert!(text.contains("\"CurrentVersion\"=\"5.1\""));
        assert!(text.contains("\"CurrentBuild\"=\"2600\""));
        assert!(text.contains("\"ProductName\"=\"Microsoft Windows XP\""));
        assert!(text.contains("[Other\\\\Section]"));

        let bare = create_container(&paths, "bare", WineArch::Win32).unwrap();
        assert!(!bare.path.join("system.reg").exists());
        set_windows_version(&paths, "bare", "Windows 7").unwrap();
        assert_eq!(
            load_container(&paths, "bare").unwrap().windows_version.as_deref(),
            Some("Windows 7")
        );
        assert!(set_windows_version(&paths, "bare", "Windows 98").is_err());
    }

    #[test]
    fn services_mode_is_normalized() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        create_container(&paths, "svc", WineArch::Win64).unwrap();
        set_services_mode(&paths, "svc", "EsSeNtIaL").unwrap();
        assert_eq!(
            load_container(&paths, "svc").unwrap().services_mode.as_deref(),
            Some("essential")
        );
        set_services_mode(&paths, "svc", "FULL").unwrap();
        assert_eq!(
            load_container(&paths, "svc").unwrap().services_mode.as_deref(),
            Some("full")
        );
        assert!(set_services_mode(&paths, "svc", "bogus").is_err());
    }

    #[test]
    fn container_defaults_round_trip_and_preserve_other_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        set_windows_version(&paths, "direct", "Windows 11").unwrap();
        set_services_mode(&paths, "direct", "essential").unwrap();

        let defaults = ContainerDefaults {
            driver: Some("turnip".into()),
            dxvk: Some("2.5.3".into()),
            resolution: Some("1920x1080".into()),
            perf_preset: Some(crate::tweaks::PerfPreset::Overdrive),
            x11_backend: Some(X11Backend::TermuxX11Extra),
            tweaks: Some(crate::tweaks::Tweaks::preset(
                crate::tweaks::PerfPreset::Battery,
            )),
            env: BTreeMap::from([("CUSTOM_VAR".to_string(), "hello".to_string())]),
        };
        set_container_defaults(&paths, "direct", &defaults).unwrap();

        let info = load_container(&paths, "direct").unwrap();
        assert_eq!(ContainerDefaults::from_info(&info), defaults);
        assert_eq!(info.windows_version.as_deref(), Some("Windows 11"));
        assert_eq!(info.services_mode.as_deref(), Some("essential"));

        let cleared = ContainerDefaults {
            driver: Some("  ".into()),
            dxvk: Some(String::new()),
            resolution: None,
            perf_preset: None,
            x11_backend: None,
            tweaks: None,
            env: BTreeMap::new(),
        };
        set_container_defaults(&paths, "direct", &cleared).unwrap();
        let info = load_container(&paths, "direct").unwrap();
        assert_eq!(info.default_driver, None);
        assert_eq!(info.default_dxvk, None);
        assert_eq!(info.default_resolution, None);
        assert_eq!(info.default_perf_preset, None);
        assert_eq!(info.default_x11_backend, None);
        assert_eq!(info.default_tweaks, None);
        assert!(info.default_env.is_empty());
        assert_eq!(info.windows_version.as_deref(), Some("Windows 11"));
    }

    #[test]
    fn set_tweaks_and_env_preserve_other_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        set_windows_version(&paths, "direct", "Windows 11").unwrap();
        set_services_mode(&paths, "direct", "essential").unwrap();

        let tweaks = crate::tweaks::Tweaks::preset(crate::tweaks::PerfPreset::Overdrive);
        set_container_tweaks(&paths, "direct", Some(&tweaks)).unwrap();
        let env = BTreeMap::from([
            ("CUSTOM_VAR".to_string(), "hello".to_string()),
            ("BOX64_DYNAREC_BIGBLOCK".to_string(), "3".to_string()),
        ]);
        set_container_env(&paths, "direct", &env).unwrap();

        let info = load_container(&paths, "direct").unwrap();
        assert_eq!(info.default_tweaks.as_ref(), Some(&tweaks));
        assert_eq!(info.default_env, env);
        assert_eq!(info.windows_version.as_deref(), Some("Windows 11"));
        assert_eq!(info.services_mode.as_deref(), Some("essential"));
        assert_eq!(info.arch, WineArch::Win64);

        set_container_tweaks(&paths, "direct", None).unwrap();
        set_container_env(&paths, "direct", &BTreeMap::new()).unwrap();
        let info = load_container(&paths, "direct").unwrap();
        assert_eq!(info.default_tweaks, None);
        assert!(info.default_env.is_empty());
        assert_eq!(info.windows_version.as_deref(), Some("Windows 11"));
        assert_eq!(info.services_mode.as_deref(), Some("essential"));
    }

    #[test]
    fn invalid_container_default_resolution_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        set_container_defaults(&paths, "direct", &ContainerDefaults::default()).unwrap();

        let bad = ContainerDefaults {
            resolution: Some("wide".into()),
            ..ContainerDefaults::default()
        };
        let err = set_container_defaults(&paths, "direct", &bad).unwrap_err();
        assert!(matches!(err, Error::InvalidConfig(_)));
        assert_eq!(
            load_container(&paths, "direct").unwrap().default_resolution,
            None
        );
    }

    #[test]
    fn container_runner_round_trips_and_preserves_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        set_container_defaults(
            &paths,
            "direct",
            &ContainerDefaults {
                driver: Some("turnip".into()),
                dxvk: Some("2.5.3".into()),
                resolution: Some("1600x900".into()),
                perf_preset: Some(crate::tweaks::PerfPreset::Battery),
                x11_backend: None,
                tweaks: None,
                env: BTreeMap::new(),
            },
        )
        .unwrap();

        set_container_runner(&paths, "direct", Some("proton-ge-9-20")).unwrap();
        let info = load_container(&paths, "direct").unwrap();
        assert_eq!(info.default_runner.as_deref(), Some("proton-ge-9-20"));
        assert_eq!(info.default_driver.as_deref(), Some("turnip"));
        assert_eq!(info.default_dxvk.as_deref(), Some("2.5.3"));
        assert_eq!(info.default_resolution.as_deref(), Some("1600x900"));
        assert_eq!(
            info.default_perf_preset,
            Some(crate::tweaks::PerfPreset::Battery)
        );

        // Updating launch defaults keeps the recorded runner.
        set_container_defaults(&paths, "direct", &ContainerDefaults::default()).unwrap();
        assert_eq!(
            load_container(&paths, "direct")
                .unwrap()
                .default_runner
                .as_deref(),
            Some("proton-ge-9-20")
        );
    }

    #[test]
    fn container_runner_normalizes_system_wine_and_clears_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        set_container_runner(&paths, "direct", Some("proton")).unwrap();
        assert_eq!(
            load_container(&paths, "direct")
                .unwrap()
                .default_runner
                .as_deref(),
            Some("proton")
        );

        set_container_runner(&paths, "direct", Some(" Wine ")).unwrap();
        assert_eq!(
            load_container(&paths, "direct").unwrap().default_runner,
            None
        );

        set_container_runner(&paths, "direct", Some("proton")).unwrap();
        set_container_runner(&paths, "direct", Some("system")).unwrap();
        assert_eq!(
            load_container(&paths, "direct").unwrap().default_runner,
            None
        );

        set_container_runner(&paths, "direct", Some("proton")).unwrap();
        set_container_runner(&paths, "direct", Some("   ")).unwrap();
        assert_eq!(
            load_container(&paths, "direct").unwrap().default_runner,
            None
        );

        set_container_runner(&paths, "direct", Some("proton")).unwrap();
        set_container_runner(&paths, "direct", None).unwrap();
        assert_eq!(
            load_container(&paths, "direct").unwrap().default_runner,
            None
        );
    }

    #[test]
    fn create_container_with_persists_driver_and_runner() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container_with(
            &paths,
            "direct",
            WineArch::Win64,
            Some(" turnip-25.1 ".into()),
            Some(" proton-ge-9-20 ".into()),
        )
        .unwrap();

        assert_eq!(info.default_driver.as_deref(), Some("turnip-25.1"));
        assert_eq!(info.default_runner.as_deref(), Some("proton-ge-9-20"));
        assert!(info.path.join("drive_c/windows/system32").is_dir());
        assert!(info.path.join("drive_c/windows/syswow64").is_dir());

        let loaded = load_container(&paths, "direct").unwrap();
        assert_eq!(loaded.default_driver.as_deref(), Some("turnip-25.1"));
        assert_eq!(loaded.default_runner.as_deref(), Some("proton-ge-9-20"));
        assert_eq!(loaded.arch, WineArch::Win64);
    }

    #[test]
    fn create_container_with_normalizes_system_and_blank_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container_with(
            &paths,
            "plain",
            WineArch::Win64,
            Some("System".into()),
            Some("wine".into()),
        )
        .unwrap();
        assert_eq!(info.default_driver, None);
        assert_eq!(info.default_runner, None);

        // Invalid ids are rejected before the prefix is written.
        let err = create_container_with(
            &paths,
            "invalid",
            WineArch::Win64,
            Some("not a driver".into()),
            None,
        )
        .unwrap_err();
        assert!(matches!(err, Error::InvalidConfig(_)));
        assert!(!paths.containers_dir().join("invalid").exists());
    }

    #[test]
    fn create_container_still_starts_with_no_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let info = create_container(&paths, "plain", WineArch::Win64).unwrap();
        assert_eq!(info.default_driver, None);
        assert_eq!(info.default_runner, None);

        let loaded = load_container(&paths, "plain").unwrap();
        assert_eq!(loaded.default_driver, None);
        assert_eq!(loaded.default_runner, None);
    }

    #[test]
    fn create_container_with_does_not_overwrite_existing_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        create_container_with(
            &paths,
            "direct",
            WineArch::Win64,
            Some("turnip".into()),
            Some("proton-ge-9-20".into()),
        )
        .unwrap();

        let again = create_container_with(
            &paths,
            "direct",
            WineArch::Win32,
            Some("swrast".into()),
            Some("wine".into()),
        )
        .unwrap();
        assert_eq!(again.default_driver.as_deref(), Some("turnip"));
        assert_eq!(again.default_runner.as_deref(), Some("proton-ge-9-20"));
        assert_eq!(again.arch, WineArch::Win64);

        let plain = create_container(&paths, "direct", WineArch::Win32).unwrap();
        assert_eq!(plain.default_driver.as_deref(), Some("turnip"));
        assert_eq!(plain.default_runner.as_deref(), Some("proton-ge-9-20"));
        assert_eq!(plain.arch, WineArch::Win64);
    }

    #[test]
    fn set_driver_and_dxvk_preserve_other_meta_and_runner() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        set_windows_version(&paths, "direct", "Windows 11").unwrap();
        set_services_mode(&paths, "direct", "essential").unwrap();
        set_container_defaults(
            &paths,
            "direct",
            &ContainerDefaults {
                driver: Some("turnip".into()),
                dxvk: Some("2.5.3".into()),
                resolution: Some("1600x900".into()),
                perf_preset: Some(crate::tweaks::PerfPreset::Battery),
                x11_backend: Some(X11Backend::TermuxX11Extra),
                tweaks: None,
                env: BTreeMap::new(),
            },
        )
        .unwrap();
        set_container_runner(&paths, "direct", Some("proton-ge-9-20")).unwrap();

        set_container_driver(&paths, "direct", Some(" swrast ")).unwrap();
        let info = load_container(&paths, "direct").unwrap();
        assert_eq!(info.default_driver.as_deref(), Some("swrast"));
        assert_eq!(info.default_runner.as_deref(), Some("proton-ge-9-20"));
        assert_eq!(info.default_dxvk.as_deref(), Some("2.5.3"));
        assert_eq!(info.default_resolution.as_deref(), Some("1600x900"));
        assert_eq!(
            info.default_perf_preset,
            Some(crate::tweaks::PerfPreset::Battery)
        );
        assert_eq!(info.default_x11_backend, Some(X11Backend::TermuxX11Extra));
        assert_eq!(info.windows_version.as_deref(), Some("Windows 11"));
        assert_eq!(info.services_mode.as_deref(), Some("essential"));
        assert_eq!(info.arch, WineArch::Win64);

        // DXVK `off` clears only the DXVK build.
        set_container_dxvk(&paths, "direct", Some("OFF")).unwrap();
        let info = load_container(&paths, "direct").unwrap();
        assert_eq!(info.default_dxvk, None);
        assert_eq!(info.default_driver.as_deref(), Some("swrast"));
        assert_eq!(info.default_runner.as_deref(), Some("proton-ge-9-20"));
        assert_eq!(info.default_resolution.as_deref(), Some("1600x900"));

        set_container_dxvk(&paths, "direct", Some("2.5.3")).unwrap();
        assert_eq!(
            load_container(&paths, "direct")
                .unwrap()
                .default_dxvk
                .as_deref(),
            Some("2.5.3")
        );

        // Blank and `system` clear only the driver.
        set_container_driver(&paths, "direct", Some("system")).unwrap();
        let info = load_container(&paths, "direct").unwrap();
        assert_eq!(info.default_driver, None);
        assert_eq!(info.default_runner.as_deref(), Some("proton-ge-9-20"));
        assert_eq!(info.default_dxvk.as_deref(), Some("2.5.3"));

        set_container_driver(&paths, "direct", Some("  ")).unwrap();
        let info = load_container(&paths, "direct").unwrap();
        assert_eq!(info.default_driver, None);
        assert_eq!(info.default_runner.as_deref(), Some("proton-ge-9-20"));
    }

    #[test]
    fn clean_removes_test_artifacts_and_keeps_default_and_real_games() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "default", WineArch::Win64).unwrap();
        create_container(&paths, "rt-1", WineArch::Win64).unwrap();
        create_container(&paths, "smoke", WineArch::Win64).unwrap();
        create_container(&paths, "steam", WineArch::Win64).unwrap();

        let mut aio32 = GameConfig::sample("aio32");
        aio32.title = "AIO Graphics Test 32".into();
        let mut aio64 = GameConfig::sample("aio64");
        aio64.title = "AIO Graphics Test 64".into();
        let mut rt = GameConfig::sample("rt-msg");
        rt.title = "RT message test".into();
        let mut rv = GameConfig::sample("rv-loop");
        rv.title = "RV loop".into();
        let mut smoke = GameConfig::sample("smoke-1");
        smoke.title = "Smoke run".into();
        let mut fresh = GameConfig::sample("fresh-cmd");
        fresh.title = "Fresh cmd".into();
        let mut perf = GameConfig::sample("perf1");
        perf.title = "Perf run".into();
        let mut steam = GameConfig::sample("steam");
        steam.title = "Steam".into();
        steam.container = "steam".into();
        // Targets default but carries a test title.
        let mut titled = GameConfig::sample("renamed");
        titled.title = "Test Something".into();
        for game in [
            &aio32, &aio64, &rt, &rv, &smoke, &fresh, &perf, &steam, &titled,
        ] {
            save_game_profile(&paths.games_dir(), game).unwrap();
        }
        fs::create_dir_all(paths.drivers_dir().join("turnip/lib")).unwrap();
        fs::write(paths.drivers_dir().join("turnip/keep"), b"driver").unwrap();
        fs::create_dir_all(paths.runners_dir().join("wine/keep")).unwrap();
        fs::write(paths.runners_dir().join("wine/keep/bin"), b"runner").unwrap();
        fs::create_dir_all(paths.cache_dir().join("keep")).unwrap();
        fs::write(paths.cache_dir().join("keep/item"), b"cache").unwrap();

        let preview = preview_test_artifacts(&paths).unwrap();
        assert_eq!(
            preview.containers,
            vec!["rt-1".to_string(), "smoke".to_string(), "steam".to_string()]
        );
        assert_eq!(
            preview.games,
            vec![
                "fresh-cmd".to_string(),
                "perf1".to_string(),
                "renamed".to_string(),
                "rt-msg".to_string(),
                "rv-loop".to_string(),
                "smoke-1".to_string(),
                "steam".to_string(),
            ]
        );
        // Preview must not delete anything.
        assert!(paths.containers_dir().join("rt-1").is_dir());

        let report = clean_test_artifacts(&paths).unwrap();
        assert_eq!(report, preview);
        assert!(paths.containers_dir().join("default").is_dir());
        for gone in ["rt-1", "smoke", "steam"] {
            assert!(!paths.containers_dir().join(gone).exists(), "{gone}");
        }
        assert!(paths.games_dir().join("aio32.toml").is_file());
        assert!(paths.games_dir().join("aio64.toml").is_file());
        for gone in [
            "fresh-cmd.toml",
            "perf1.toml",
            "renamed.toml",
            "rt-msg.toml",
            "rv-loop.toml",
            "smoke-1.toml",
            "steam.toml",
        ] {
            assert!(!paths.games_dir().join(gone).exists(), "{gone}");
        }
        assert!(paths.drivers_dir().join("turnip/keep").is_file());
        assert!(paths.runners_dir().join("wine/keep/bin").is_file());
        assert!(paths.cache_dir().join("keep/item").is_file());

        let second = clean_test_artifacts(&paths).unwrap();
        assert!(second.containers.is_empty());
        assert!(second.games.is_empty());
    }

    #[test]
    fn clean_skips_symlinked_or_non_directory_container_entries() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "default", WineArch::Win64).unwrap();
        fs::write(paths.containers_dir().join("stray-file"), b"x").unwrap();
        let target = tmp.path().join("outside");
        fs::create_dir_all(&target).unwrap();
        symlink(&target, paths.containers_dir().join("linked")).unwrap();

        let report = clean_test_artifacts(&paths).unwrap();
        assert!(report.containers.is_empty());
        assert!(paths.containers_dir().join("stray-file").is_file());
        assert!(paths.containers_dir().join("linked").symlink_metadata().is_ok());
        assert!(target.is_dir());
    }
}
