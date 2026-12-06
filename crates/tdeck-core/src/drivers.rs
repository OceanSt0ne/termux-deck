//! Isolated graphics drivers and Vulkan ICD manifests.
//!
//! A driver is a directory under `drivers/<name>/` with a `lib/` folder that
//! owns `libvulkan_*.so` (and usually EGL/GLES libraries). TermuxDeck never
//! writes to `$PREFIX/lib`: it generates a private `icd.json` next to the
//! driver and points `VK_ICD_FILENAMES`, `VK_DRIVER_FILES` and
//! `LD_LIBRARY_PATH` at it for the game process only.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::error::{Error, Result};
use crate::models::{validate_id, DriverKind, DriverProfile};
use crate::paths::{prefix_dir, DeckPaths};
use crate::util::{atomic_write, copy_dir_all, list_dirs};

/// Name of the generated manifest inside a driver directory.
pub const ICD_FILE: &str = "icd.json";

/// A driver with its ICD manifest already generated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedDriver {
    pub profile: DriverProfile,
    pub icd_path: PathBuf,
    pub lib_dir: PathBuf,
}

impl PreparedDriver {
    /// Environment required by the Vulkan loader for this driver only.
    ///
    /// The virtual `system` driver returns an empty map so the process keeps
    /// the host's Vulkan setup instead of pointing at a private ICD.
    pub fn environment(&self, prefix: &Path) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        if self.profile.kind == DriverKind::System {
            return env;
        }
        let icd = self.icd_path.to_string_lossy().to_string();
        env.insert("VK_ICD_FILENAMES".into(), icd.clone());
        env.insert("VK_DRIVER_FILES".into(), icd);
        env.insert(
            "LD_LIBRARY_PATH".into(),
            join_library_path(&[self.lib_dir.as_path(), &prefix.join("lib")]),
        );
        env
    }
}

/// Build a colon-separated library path without empty or duplicate entries.
pub fn join_library_path(parts: &[&Path]) -> String {
    let mut seen = Vec::new();
    for part in parts {
        let text = part.to_string_lossy().to_string();
        if !text.is_empty() && !seen.contains(&text) {
            seen.push(text);
        }
    }
    seen.join(":")
}

/// Find the Vulkan ICD library in `lib_dir`, preferring Turnip/Freedreno.
pub fn detect_vulkan_library(lib_dir: &Path) -> Option<String> {
    let mut candidates: Vec<String> = fs::read_dir(lib_dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("libvulkan_") && name.ends_with(".so") {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    candidates.sort_by_key(|name| {
        let mut score = 0;
        if name.contains("freedreno") || name.contains("turnip") {
            score -= 20;
        }
        if name.contains("lvp") || name.contains("swrast") {
            score -= 10;
        }
        (score, name.clone())
    });
    candidates.into_iter().next()
}

/// Load a driver directory without touching the filesystem layout.
pub fn load_driver(drivers_dir: &Path, name: &str) -> Result<DriverProfile> {
    if name.eq_ignore_ascii_case("system") {
        return Ok(DriverProfile::system());
    }
    validate_id(name, "driver")?;
    let path = drivers_dir.join(name);
    if !path.is_dir() {
        return Err(Error::NotFound {
            kind: "driver",
            name: name.to_string(),
        });
    }
    let mut profile = DriverProfile::new(name, &path);
    profile.vulkan_lib = detect_vulkan_library(&profile.lib_dir);
    profile.icd_path = path.join(ICD_FILE);
    Ok(profile)
}

/// All drivers: the virtual `system` driver first, then directories by name.
pub fn scan_drivers(drivers_dir: &Path) -> Vec<DriverProfile> {
    let mut drivers = vec![DriverProfile::system()];
    drivers.extend(
        list_dirs(drivers_dir)
            .into_iter()
            .filter_map(|path| {
                let name = path.file_name()?.to_string_lossy().to_string();
                if name.eq_ignore_ascii_case("system") {
                    return None;
                }
                load_driver(drivers_dir, &name).ok()
            }),
    );
    drivers
}

/// The exact JSON written to `drivers/<name>/icd.json`.
pub fn icd_manifest(library_path: &Path, api_version: &str) -> String {
    serde_json::to_string_pretty(&json!({
        "file_format_version": "1.0.0",
        "ICD": {
            "library_path": library_path.to_string_lossy(),
            "api_version": api_version,
        }
    }))
    .expect("static JSON manifest is serialisable")
}

/// Generate (or refresh) the private ICD manifest for a driver.
///
/// The `library_path` is absolute, as required by the Vulkan loader.
pub fn generate_icd(profile: &DriverProfile) -> Result<PathBuf> {
    let lib_name = profile
        .vulkan_lib
        .clone()
        .or_else(|| detect_vulkan_library(&profile.lib_dir))
        .ok_or_else(|| {
            Error::Driver(format!(
                "no libvulkan_*.so in {}",
                profile.lib_dir.display()
            ))
        })?;
    let lib_path = profile.lib_dir.join(&lib_name);
    let absolute = fs::canonicalize(&lib_path).unwrap_or_else(|_| lib_path.clone());
    if !absolute.is_file() {
        return Err(Error::Driver(format!(
            "vulkan library missing: {}",
            absolute.display()
        )));
    }

    let manifest = icd_manifest(&absolute, &profile.api_version);
    let changed = fs::read_to_string(&profile.icd_path)
        .map(|existing| existing != manifest)
        .unwrap_or(true);
    if changed {
        atomic_write(&profile.icd_path, manifest)?;
    }
    Ok(profile.icd_path.clone())
}

/// Load a driver and make sure its manifest is current.
pub fn prepare_driver(paths: &DeckPaths, name: &str) -> Result<PreparedDriver> {
    let profile = load_driver(&paths.drivers_dir(), name)?;
    if profile.kind == DriverKind::System {
        return Ok(PreparedDriver {
            profile,
            icd_path: PathBuf::new(),
            lib_dir: PathBuf::new(),
        });
    }
    let icd_path = generate_icd(&profile)?;
    Ok(PreparedDriver {
        lib_dir: profile.lib_dir.clone(),
        profile,
        icd_path,
    })
}

/// Copy a driver from a directory into `drivers/<name>/lib`.
///
/// The source may be the driver root (containing `lib/`) or the library
/// directory itself. Existing drivers are only replaced with `force`.
pub fn import_driver(
    paths: &DeckPaths,
    name: &str,
    source: &Path,
    force: bool,
) -> Result<DriverProfile> {
    validate_id(name, "driver")?;
    if !source.is_dir() {
        return Err(Error::Driver(format!(
            "driver source is not a directory: {}",
            source.display()
        )));
    }
    paths.ensure_layout()?;
    let target = paths.drivers_dir().join(name);
    if target.exists() {
        if !force {
            return Err(Error::Driver(format!(
                "driver '{name}' already exists (use --force to replace)"
            )));
        }
        fs::remove_dir_all(&target)
            .map_err(|e| Error::io(format!("remove {}", target.display()), e))?;
    }

    let source_lib = if source.join("lib").is_dir() {
        source.join("lib")
    } else {
        source.to_path_buf()
    };
    copy_dir_all(&source_lib, &target.join("lib"))?;

    let profile = load_driver(&paths.drivers_dir(), name)?;
    if profile.vulkan_lib.is_none() {
        let _ = fs::remove_dir_all(&target);
        return Err(Error::Driver(format!(
            "no libvulkan_*.so found in {}",
            source_lib.display()
        )));
    }
    generate_icd(&profile)?;
    Ok(profile)
}

/// Environment for a driver, with `$PREFIX/lib` as a fallback search path.
pub fn driver_environment(profile: &DriverProfile, prefix: &Path) -> BTreeMap<String, String> {
    let prepared = PreparedDriver {
        icd_path: profile.icd_path.clone(),
        lib_dir: profile.lib_dir.clone(),
        profile: profile.clone(),
    };
    prepared.environment(prefix)
}

/// Convenience wrapper using the live `$PREFIX`.
pub fn default_driver_environment(profile: &DriverProfile) -> BTreeMap<String, String> {
    driver_environment(profile, &prefix_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_driver(tmp: &Path, name: &str, lib_name: &str) -> DriverProfile {
        let driver_dir = tmp.join("drivers").join(name);
        fs::create_dir_all(driver_dir.join("lib")).unwrap();
        fs::write(driver_dir.join("lib").join(lib_name), b"ELF").unwrap();
        load_driver(&tmp.join("drivers"), name).unwrap()
    }

    #[test]
    fn detects_turnip_over_other_vulkan_libraries() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("libvulkan_lvp.so"), b"x").unwrap();
        fs::write(lib.join("libvulkan_freedreno.so"), b"x").unwrap();
        fs::write(lib.join("libvulkan.so.1"), b"x").unwrap();
        assert_eq!(
            detect_vulkan_library(&lib),
            Some("libvulkan_freedreno.so".into())
        );
    }

    #[test]
    fn generates_manifest_with_absolute_library_path() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip-25", "libvulkan_freedreno.so");
        let icd = generate_icd(&profile).unwrap();
        assert_eq!(icd, profile.icd_path);
        let raw = fs::read_to_string(&icd).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let library = value["ICD"]["library_path"].as_str().unwrap();
        assert!(Path::new(library).is_absolute());
        assert!(library.ends_with("libvulkan_freedreno.so"));
        assert_eq!(value["ICD"]["api_version"], "1.3.0");

        // Second generation must be a no-op but still succeed.
        generate_icd(&profile).unwrap();
    }

    #[test]
    fn prepare_fails_for_driver_without_vulkan_library() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        paths.ensure_layout().unwrap();
        fs::create_dir_all(paths.drivers_dir().join("broken/lib")).unwrap();
        let err = prepare_driver(&paths, "broken").unwrap_err();
        assert!(matches!(err, Error::Driver(_)));
    }

    #[test]
    fn imports_flat_library_source() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let source = tmp.path().join("incoming");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("libvulkan_freedreno.so"), b"ELF").unwrap();
        fs::write(source.join("libEGL_mesa.so"), b"ELF").unwrap();

        let profile = import_driver(&paths, "turnip", &source, false).unwrap();
        assert_eq!(profile.vulkan_lib.as_deref(), Some("libvulkan_freedreno.so"));
        assert!(profile.icd_path.is_file());
        assert!(paths
            .drivers_dir()
            .join("turnip/lib/libEGL_mesa.so")
            .is_file());

        // Without --force a second import is refused.
        assert!(import_driver(&paths, "turnip", &source, false).is_err());
        import_driver(&paths, "turnip", &source, true).unwrap();
    }

    #[test]
    fn environment_isolated_to_driver_and_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip-25", "libvulkan_freedreno.so");
        let env = driver_environment(&profile, Path::new("/data/data/com.termux/files/usr"));
        assert!(env["VK_ICD_FILENAMES"].ends_with("icd.json"));
        assert_eq!(env["VK_ICD_FILENAMES"], env["VK_DRIVER_FILES"]);
        let ld = &env["LD_LIBRARY_PATH"];
        assert!(ld.contains("turnip-25/lib"));
        assert!(ld.ends_with("files/usr/lib"));
        assert!(!ld.contains("::"));
    }

    #[test]
    fn scan_lists_all_drivers() {
        let tmp = tempfile::tempdir().unwrap();
        fake_driver(tmp.path(), "turnip", "libvulkan_freedreno.so");
        fake_driver(tmp.path(), "swrast", "libvulkan_lvp.so");
        let drivers = scan_drivers(&tmp.path().join("drivers"));
        assert_eq!(drivers.len(), 3);
        assert_eq!(drivers[0].name, "system");
        assert_eq!(drivers[1].name, "swrast");
        assert_eq!(drivers[2].name, "turnip");
    }

    #[test]
    fn system_driver_needs_no_filesystem() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        let profile = load_driver(&missing, "system").unwrap();
        assert_eq!(profile.kind, DriverKind::System);
        assert_eq!(profile.name, "system");
        assert!(profile.path.as_os_str().is_empty());
    }

    #[test]
    fn preparing_system_driver_has_no_icd_or_library_path() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let prepared = prepare_driver(&paths, "system").unwrap();
        assert!(prepared.icd_path.as_os_str().is_empty());
        assert!(prepared.lib_dir.as_os_str().is_empty());
        assert!(prepared
            .environment(Path::new("/data/data/com.termux/files/usr"))
            .is_empty());
    }
}
