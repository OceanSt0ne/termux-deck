//! Serialisable models for games, drivers, containers, DXVK builds and runners.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::x11::X11Backend;

/// Windows architecture of a Wine container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WineArch {
    Win32,
    #[default]
    Win64,
}

impl WineArch {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Win32 => "win32",
            Self::Win64 => "win64",
        }
    }
}

/// One game profile, stored as `games/<id>.toml`.
///
/// ```toml
/// id = "witcher3"
/// title = "The Witcher 3"
/// executable = "C:/Games/Witcher3/bin/x64/witcher3.exe"
/// args = ["-skipIntro"]
/// container = "witcher"
/// driver = "turnip-25"
/// dxvk = "2.5.3"
/// resolution = "1280x720"
/// runner = "proton-ge-9-20"
///
/// [env]
/// BOX64_DYNAREC_BIGBLOCK = "1"
/// MESA_VK_WSI_PRESENT_MODE = "mailbox"
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameConfig {
    /// Derived from the file name when omitted.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub title: String,
    /// Absolute path, Windows path (`C:/...`), or path relative to the
    /// container's `drive_c`.
    pub executable: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default = "default_container")]
    pub container: String,
    /// Name of a directory in `drivers/`.
    pub driver: String,
    /// Name of a directory in `dxvk/`; `None` leaves the prefix untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dxvk: Option<String>,
    #[serde(default = "default_resolution")]
    pub resolution: String,
    #[serde(default = "default_runner")]
    pub runner: String,
    /// External Android X11 client; `None` uses [`X11Backend::Auto`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x11_backend: Option<X11Backend>,
    #[serde(default)]
    pub arch: WineArch,
    /// Working directory inside the prefix. Defaults to the executable's dir.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Extra environment variables applied to the game process only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Performance, graphics and prefix tweaks applied when launching.
    #[serde(default, skip_serializing_if = "crate::tweaks::Tweaks::is_empty")]
    pub tweaks: crate::tweaks::Tweaks,
}

fn default_container() -> String {
    "default".to_string()
}

fn default_resolution() -> String {
    "1280x720".to_string()
}

fn default_runner() -> String {
    "wine".to_string()
}

impl GameConfig {
    /// Minimal valid profile, useful for `tdeck init --sample` and tests.
    pub fn sample(id: &str) -> Self {
        Self {
            id: id.to_string(),
            title: id.to_string(),
            executable: "C:/Games/example.exe".to_string(),
            args: Vec::new(),
            container: "default".to_string(),
            driver: "system".to_string(),
            dxvk: None,
            resolution: default_resolution(),
            runner: default_runner(),
            x11_backend: None,
            arch: WineArch::Win64,
            working_dir: None,
            description: None,
            env: BTreeMap::new(),
            tweaks: crate::tweaks::Tweaks::default(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.id.is_empty() {
            return Err(Error::InvalidConfig("game id is empty".into()));
        }
        validate_id(&self.id, "game id")?;
        if self.title.trim().is_empty() {
            return Err(Error::InvalidConfig("game title is empty".into()));
        }
        if self.executable.trim().is_empty() {
            return Err(Error::InvalidConfig("game executable is empty".into()));
        }
        validate_id(&self.container, "container")?;
        validate_id(&self.driver, "driver")?;
        if let Some(dxvk) = &self.dxvk {
            validate_id(dxvk, "dxvk")?;
        }
        validate_id(&self.runner, "runner")?;
        validate_resolution(&self.resolution)?;
        for key in self.env.keys() {
            if key.is_empty()
                || !key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            {
                return Err(Error::InvalidConfig(format!(
                    "invalid environment variable name: {key}"
                )));
            }
        }
        Ok(())
    }

    /// Absolute executable path for a container directory.
    pub fn executable_path(&self, container_path: &Path) -> PathBuf {
        let raw = self.executable.trim();
        let normalised = raw.replace('\\', "/");
        let path = PathBuf::from(&normalised);
        if path.is_absolute() {
            return path;
        }
        if let Some(rest) = normalised.strip_prefix("C:/") {
            return container_path.join("drive_c").join(rest);
        }
        if let Some(rest) = normalised.strip_prefix("c:/") {
            return container_path.join("drive_c").join(rest);
        }
        if normalised.starts_with("drive_c/") || normalised.starts_with("dosdevices/") {
            return container_path.join(normalised);
        }
        container_path.join("drive_c").join(normalised)
    }

    /// Working directory for the child process.
    pub fn resolved_working_dir(&self, container_path: &Path) -> PathBuf {
        match &self.working_dir {
            Some(dir) if !dir.trim().is_empty() => {
                let normalised = dir.replace('\\', "/");
                let path = PathBuf::from(&normalised);
                if path.is_absolute() {
                    path
                } else if let Some(rest) = normalised
                    .strip_prefix("C:/")
                    .or_else(|| normalised.strip_prefix("c:/"))
                {
                    container_path.join("drive_c").join(rest)
                } else {
                    container_path.join(normalised)
                }
            }
            _ => self
                .executable_path(container_path)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| container_path.to_path_buf()),
        }
    }
}

pub fn validate_id(value: &str, kind: &str) -> Result<()> {
    if value.is_empty() || value.len() > 64 || value == "." || value == ".." {
        return Err(Error::InvalidConfig(format!("invalid {kind}: '{value}'")));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(Error::InvalidConfig(format!(
            "invalid {kind} '{value}': use letters, digits, '.', '-' or '_'"
        )));
    }
    Ok(())
}

pub fn validate_resolution(value: &str) -> Result<()> {
    let (w, h) = value
        .split_once(['x', 'X'])
        .ok_or_else(|| Error::InvalidConfig(format!("resolution must be WIDTHxHEIGHT, got '{value}'")))?;
    let width: u32 = w
        .parse()
        .map_err(|_| Error::InvalidConfig(format!("invalid resolution width in '{value}'")))?;
    let height: u32 = h
        .parse()
        .map_err(|_| Error::InvalidConfig(format!("invalid resolution height in '{value}'")))?;
    if !(320..=7680).contains(&width) || !(240..=4320).contains(&height) {
        return Err(Error::InvalidConfig(format!(
            "resolution '{value}' outside supported range"
        )));
    }
    Ok(())
}

/// State of a directory in `drivers/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverProfile {
    pub name: String,
    pub path: PathBuf,
    /// Usually `<path>/lib`.
    pub lib_dir: PathBuf,
    /// Generated Vulkan ICD manifest.
    pub icd_path: PathBuf,
    /// First matching Vulkan ICD library (`libvulkan_*.so` or `vulkan.*.so`),
    /// relative to `lib_dir`.
    pub vulkan_lib: Option<String>,
    pub kind: DriverKind,
    pub api_version: String,
}

impl DriverProfile {
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        let name = name.into();
        let path = path.into();
        let kind = DriverKind::from_name_and_path(&name, &path);
        Self {
            lib_dir: path.join("lib"),
            icd_path: path.join("icd.json"),
            name,
            path,
            vulkan_lib: None,
            kind,
            api_version: "1.3.0".to_string(),
        }
    }

    /// The virtual driver that leaves Vulkan to the host / system loader.
    ///
    /// This profile has no directory, no ICD manifest and no private libraries;
    /// using it makes launches inherit the system Vulkan setup instead.
    pub fn system() -> Self {
        Self {
            name: "system".to_string(),
            path: PathBuf::new(),
            lib_dir: PathBuf::new(),
            icd_path: PathBuf::new(),
            vulkan_lib: None,
            kind: DriverKind::System,
            api_version: "1.3.0".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverKind {
    /// Use whatever Vulkan driver the system already provides.
    System,
    Turnip,
    MesaKgsl,
    MesaSwrast,
    Zink,
    Custom,
}

impl DriverKind {
    fn from_name_and_path(name: &str, path: &Path) -> Self {
        if name.eq_ignore_ascii_case("system") {
            return Self::System;
        }
        let haystack = format!("{} {}", name.to_ascii_lowercase(), path.display()).to_ascii_lowercase();
        if haystack.contains("turnip") || haystack.contains("freedreno") {
            Self::Turnip
        } else if haystack.contains("kgsl") || haystack.contains("adreno") {
            Self::MesaKgsl
        } else if haystack.contains("swrast") || haystack.contains("llvmpipe") {
            Self::MesaSwrast
        } else if haystack.contains("zink") {
            Self::Zink
        } else {
            Self::Custom
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Turnip => "turnip",
            Self::MesaKgsl => "mesa-kgsl",
            Self::MesaSwrast => "swrast",
            Self::Zink => "zink",
            Self::Custom => "custom",
        }
    }
}

/// One extra DOS drive in a container's `dosdevices/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveMap {
    /// Single ASCII letter, lowercase on disk.
    pub letter: String,
    /// Absolute host path the drive points at.
    pub target: String,
}

/// A Wine prefix under `containers/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerInfo {
    pub name: String,
    pub path: PathBuf,
    pub arch: WineArch,
    pub wine_version: Option<String>,
    /// Number of game profiles that reference this container.
    pub game_count: usize,
    /// Reported Windows version (`Windows 10`, `Windows 11`, ...).
    pub windows_version: Option<String>,
    /// `essential` or `full`.
    pub services_mode: Option<String>,
    /// Extra drives mapped into `dosdevices/`.
    pub drive_maps: Vec<DriveMap>,
    /// Driver used when the container is launched without a game profile.
    pub default_driver: Option<String>,
    /// Runner used when the container is launched without a game profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_runner: Option<String>,
    /// External Android X11 client for direct launches; `None` uses Auto.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_x11_backend: Option<X11Backend>,
    /// DXVK build used when the container is launched without a game profile.
    pub default_dxvk: Option<String>,
    /// Resolution used by the container's virtual desktop.
    pub default_resolution: Option<String>,
    /// Performance preset used when the container is launched without a game.
    pub default_perf_preset: Option<crate::tweaks::PerfPreset>,
    /// Tweaks used for direct launches; `None` falls back to the preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_tweaks: Option<crate::tweaks::Tweaks>,
    /// Extra environment variables for direct launches.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub default_env: BTreeMap<String, String>,
}

impl ContainerInfo {
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>, arch: WineArch) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            arch,
            wine_version: None,
            game_count: 0,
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
        }
    }

    /// `drive_c/windows/system32`.
    pub fn system32(&self) -> PathBuf {
        self.path.join("drive_c/windows/system32")
    }

    /// `drive_c/windows/syswow64` (only present in wow64 prefixes).
    pub fn syswow64(&self) -> PathBuf {
        self.path.join("drive_c/windows/syswow64")
    }
}

/// A DXVK / VKD3D-Proton release under `dxvk/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DxvkProfile {
    pub name: String,
    pub path: PathBuf,
    /// 64-bit DLL directory (`x64` or the root when no subdirectories exist).
    pub x64_dir: Option<PathBuf>,
    /// 32-bit DLL directory (`x32`).
    pub x32_dir: Option<PathBuf>,
}

/// Executable runner kind under `runners/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerKind {
    Wine,
    Proton,
    Box64,
    Fex,
    Custom,
}

impl RunnerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wine => "wine",
            Self::Proton => "proton",
            Self::Box64 => "box64",
            Self::Fex => "fex",
            Self::Custom => "custom",
        }
    }

    pub fn wants_box64(self) -> bool {
        matches!(self, Self::Box64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerInfo {
    pub name: String,
    pub path: PathBuf,
    /// Wine launcher inside the runner (`bin/wine`, `bin/wine64`, `wine`).
    pub wine_binary: Option<PathBuf>,
    pub wineserver: Option<PathBuf>,
    pub kind: RunnerKind,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_profile_is_valid() {
        GameConfig::sample("demo").validate().unwrap();
    }

    #[test]
    fn old_profile_without_tweaks_loads() {
        let text = r#"
title = "Old"
executable = "C:/Games/old.exe"
driver = "system"
"#;
        let game: GameConfig = toml::from_str(text).unwrap();
        assert_eq!(game.tweaks, crate::tweaks::Tweaks::default());
        assert_eq!(game.x11_backend, None);
    }

    #[test]
    fn x11_backend_round_trips_as_kebab_case() {
        let mut game = GameConfig::sample("demo");
        game.x11_backend = Some(X11Backend::TermuxX11Extra);
        let text = toml::to_string(&game).unwrap();
        assert!(text.contains("x11_backend = \"termux-x11-extra\""));
        let loaded: GameConfig = toml::from_str(&text).unwrap();
        assert_eq!(loaded.x11_backend, Some(X11Backend::TermuxX11Extra));
    }

    #[test]
    fn rejects_path_traversal_ids() {
        let mut game = GameConfig::sample("demo");
        game.id = "../escape".into();
        assert!(game.validate().is_err());
        game.id = "ok.id_1".into();
        game.validate().unwrap();
    }

    #[test]
    fn rejects_bad_resolution() {
        let mut game = GameConfig::sample("demo");
        game.resolution = "1280".into();
        assert!(game.validate().is_err());
        game.resolution = "0x0".into();
        assert!(game.validate().is_err());
        game.resolution = "1920x1080".into();
        game.validate().unwrap();
    }

    #[test]
    fn resolves_windows_and_relative_paths() {
        let game = GameConfig {
            executable: "C:\\Games\\foo.exe".into(),
            ..GameConfig::sample("demo")
        };
        assert_eq!(
            game.executable_path(Path::new("/prefix")),
            PathBuf::from("/prefix/drive_c/Games/foo.exe")
        );

        let game = GameConfig {
            executable: "Games/bar.exe".into(),
            ..GameConfig::sample("demo")
        };
        assert_eq!(
            game.executable_path(Path::new("/prefix")),
            PathBuf::from("/prefix/drive_c/Games/bar.exe")
        );
    }

    #[test]
    fn driver_kind_is_detected_from_name() {
        assert_eq!(
            DriverProfile::new("turnip-25", "/d/turnip-25").kind,
            DriverKind::Turnip
        );
        assert_eq!(
            DriverProfile::new("mesa-kgsl-27", "/d/mesa-kgsl-27").kind,
            DriverKind::MesaKgsl
        );
        assert_eq!(
            DriverProfile::new("my-driver", "/d/my-driver").kind,
            DriverKind::Custom
        );
        assert_eq!(
            DriverProfile::new("System", "/d/System").kind,
            DriverKind::System
        );
        assert_eq!(DriverProfile::system().kind, DriverKind::System);
    }

    #[test]
    fn runner_kind_as_str_covers_all_variants() {
        assert_eq!(RunnerKind::Wine.as_str(), "wine");
        assert_eq!(RunnerKind::Proton.as_str(), "proton");
        assert_eq!(RunnerKind::Box64.as_str(), "box64");
        assert_eq!(RunnerKind::Fex.as_str(), "fex");
        assert_eq!(RunnerKind::Custom.as_str(), "custom");
    }
}
