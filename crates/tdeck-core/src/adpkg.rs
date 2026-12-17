//! AdrenoTools `.adpkg` driver support: layout detection, Bionic shim ICD wrapper
//! build/install under the deck runtime directory, and per-driver environment.
//!
//! AdrenoTools drivers ship a `meta.json` plus a `vulkan.*.so` whose Vulkan
//! entrypoints are local symbols: the Khronos loader cannot `dlsym` them. The
//! wrapper compiled by [`ensure_wrapper`] bridges that gap, and also exports the
//! `AHardwareBuffer_*` symbols that `/system/lib64/libnativewindow.so` needs but
//! cannot resolve on Termux (it carries an unsatisfiable `libbinder_ndk.so`
//! version need). Everything lives under `<root>/runtime/`; `$PREFIX/lib` is
//! never touched.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::models::{DriverKind, DriverProfile};
use crate::paths::DeckPaths;
use crate::system_deps;
use crate::util::{atomic_write, ensure_symlink, remove_file_if_exists};

/// Name of the generated AdrenoTools ICD manifest inside a driver directory.
pub const ADPKG_ICD_FILE: &str = "adpkg-icd.json";

/// File name of the compiled Bionic shim ICD wrapper.
pub const WRAPPER_NAME: &str = "libtdeck_adpkg_icd.so";

/// Name the wrapper is also linked under so the driver's `libnativewindow.so`
/// dependency resolves to the AHB shims instead of the unusable system library.
const NATIVEWINDOW_ALIAS: &str = "libnativewindow.so";

/// Embedded C source of the shim wrapper.
const WRAPPER_SOURCE: &str = include_str!("adpkg_icd.c");

/// A detected AdrenoTools package: its Vulkan library and optional metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdpkgInfo {
    pub library: PathBuf,
    pub meta: Option<AdpkgMeta>,
}

/// Fields read from an `.adpkg` `meta.json`.
///
/// The real files use `packageVersion` for the package tag and `driverVersion`
/// for the driver version; fields are tolerated as missing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AdpkgMeta {
    #[serde(default)]
    pub name: String,
    #[serde(default, alias = "packageVersion")]
    pub version: String,
    #[serde(default, rename = "libraryName")]
    pub library_name: String,
}

/// Detect an AdrenoTools layout without looking inside the library.
///
/// Detection is layout-only: a `meta.json` with `libraryName`, or a
/// `vulkan.*.so` in `lib/`. A glibc build that happens to use `vulkan.*`
/// naming is still reported; callers decide whether it can load.
pub fn detect(profile: &DriverProfile) -> Option<AdpkgInfo> {
    if profile.kind == DriverKind::System || profile.path.as_os_str().is_empty() {
        return None;
    }
    if let Some((meta, library)) = detect_from_meta(profile) {
        return Some(AdpkgInfo {
            library,
            meta: Some(meta),
        });
    }
    let library = find_adrenotools_library(&profile.lib_dir)?;
    Some(AdpkgInfo {
        library,
        meta: None,
    })
}

/// Parse `meta.json` from the library directory or the driver root.
fn detect_from_meta(profile: &DriverProfile) -> Option<(AdpkgMeta, PathBuf)> {
    for dir in [profile.lib_dir.as_path(), profile.path.as_path()] {
        let meta_path = dir.join("meta.json");
        let Ok(raw) = fs::read_to_string(&meta_path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<AdpkgMeta>(&raw) else {
            continue;
        };
        if meta.library_name.trim().is_empty() {
            continue;
        }
        let name = PathBuf::from(meta.library_name.trim());
        let candidates = if name.is_absolute() {
            vec![name]
        } else {
            vec![
                dir.join(&name),
                profile.lib_dir.join(&name),
                profile.path.join(&name),
            ]
        };
        if let Some(library) = candidates.into_iter().find(|path| path.is_file()) {
            return Some((meta, library));
        }
    }
    None
}

/// First `vulkan.*.so` in `dir`, in deterministic order.
fn find_adrenotools_library(dir: &Path) -> Option<PathBuf> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            let is_adpkg = lower.starts_with("vulkan.") && lower.ends_with(".so");
            (is_adpkg && entry.path().is_file()).then_some(name)
        })
        .collect();
    names.sort();
    names.into_iter().map(|name| dir.join(name)).next()
}

/// Compile (or reuse) the shim ICD wrapper under `<root>/runtime/lib`.
///
/// The build is cached by the embedded C source: a sidecar marker records the
/// exact source, so the compiler only runs when that content changes or the
/// wrapper is missing.
pub fn ensure_wrapper(paths: &DeckPaths) -> Result<PathBuf> {
    ensure_wrapper_with_source(paths, WRAPPER_SOURCE)
}

fn ensure_wrapper_with_source(paths: &DeckPaths, source: &str) -> Result<PathBuf> {
    let runtime = paths.root().join("runtime");
    fs::create_dir_all(&runtime)
        .map_err(|e| Error::io(format!("create {}", runtime.display()), e))?;
    let lib_dir = system_deps::runtime_lib_dir(paths);
    fs::create_dir_all(&lib_dir)
        .map_err(|e| Error::io(format!("create {}", lib_dir.display()), e))?;
    let destination = lib_dir.join(WRAPPER_NAME);
    let marker = runtime.join("adpkg-icd.src");

    let marker_current = fs::read_to_string(&marker)
        .map(|existing| existing == source)
        .unwrap_or(false);
    if !destination.is_file() || !marker_current {
        compile_wrapper(&runtime, &destination, source)?;
        atomic_write(&marker, source)?;
    }

    // The driver NEEDs `libnativewindow.so`; alias it to the wrapper so its AHB
    // symbols resolve inside the deck runtime instead of the system library.
    let alias = lib_dir.join(NATIVEWINDOW_ALIAS);
    let expected = Path::new(WRAPPER_NAME);
    let alias_current = fs::read_link(&alias)
        .map(|target| target == expected)
        .unwrap_or(false);
    if !alias_current {
        let _ = remove_file_if_exists(&alias);
        ensure_symlink(expected, &alias)?;
    }

    Ok(destination)
}

fn compile_wrapper(runtime: &Path, destination: &Path, source_text: &str) -> Result<()> {
    let compiler = crate::runners::which("cc")
        .or_else(|| crate::runners::which("clang"))
        .ok_or_else(|| {
            Error::Driver(
                "cannot build the AdrenoTools ICD wrapper: install clang with `pkg install clang`"
                    .to_string(),
            )
        })?;

    let source = runtime.join(format!("adpkg-icd-{}.c", std::process::id()));
    atomic_write(&source, source_text)?;
    let output = Command::new(&compiler)
        .arg("-shared")
        .arg("-fPIC")
        .arg("-O2")
        .arg("-Wl,-soname,libtdeck_adpkg_icd.so")
        .arg("-o")
        .arg(destination)
        .arg(&source)
        .output();
    let _ = fs::remove_file(&source);
    let output = output.map_err(|e| {
        Error::Driver(format!(
            "failed to run {} to build the AdrenoTools ICD wrapper: {e}",
            compiler.display()
        ))
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(Error::Driver(format!(
            "failed to compile the AdrenoTools ICD wrapper with {}: {}",
            compiler.display(),
            if detail.is_empty() {
                output.status.to_string()
            } else {
                detail.to_string()
            }
        )));
    }
    Ok(())
}

/// The per-driver AdrenoTools ICD manifest path.
pub fn icd_json_path(paths: &DeckPaths, driver_name: &str) -> PathBuf {
    paths.drivers_dir().join(driver_name).join(ADPKG_ICD_FILE)
}

/// Write the wrapper-backed ICD manifest for an AdrenoTools driver.
///
/// Both `adpkg-icd.json` and the driver's standard `icd.json` are written with
/// the same wrapper `library_path`. The Khronos loader cannot use the raw
/// `vulkan.*.so` directly, so either manifest must point at the wrapper.
///
/// `api_version` comes from `meta.json`'s `driverVersion` when it contains a
/// version, else from the profile default. Returns the `adpkg-icd.json` path.
pub fn write_icd(paths: &DeckPaths, profile: &DriverProfile, wrapper: &Path) -> Result<PathBuf> {
    let api_version = driver_api_version(profile).unwrap_or_else(|| profile.api_version.clone());
    let manifest = crate::drivers::icd_manifest(wrapper, &api_version);
    let primary = icd_json_path(paths, &profile.name);
    let standard = paths
        .drivers_dir()
        .join(&profile.name)
        .join(crate::drivers::ICD_FILE);
    for path in [&primary, &standard] {
        let changed = fs::read_to_string(path)
            .map(|existing| existing != manifest)
            .unwrap_or(true);
        if changed {
            atomic_write(path, &manifest)?;
        }
    }
    Ok(primary)
}

/// Read `driverVersion` from the package metadata and extract `x.y.z`.
fn driver_api_version(profile: &DriverProfile) -> Option<String> {
    for dir in [profile.lib_dir.as_path(), profile.path.as_path()] {
        let Ok(raw) = fs::read_to_string(dir.join("meta.json")) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if let Some(version) = value.get("driverVersion").and_then(|v| v.as_str()) {
            if let Some(api) = extract_version(version) {
                return Some(api);
            }
        }
    }
    None
}

/// First `digit.digit.digit` run in `text`.
fn extract_version(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let start = index;
        let mut cursor = index;
        let mut components = 0;
        loop {
            let digits_start = cursor;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor == digits_start {
                break;
            }
            components += 1;
            if components == 3 {
                return Some(text[start..cursor].to_string());
            }
            if cursor < bytes.len() && bytes[cursor] == b'.' {
                cursor += 1;
            } else {
                break;
            }
        }
        index = cursor.max(start + 1);
    }
    None
}

/// Environment for an AdrenoTools driver process.
///
/// The wrapper ICD is selected through `VK_ICD_FILENAMES` / `VK_DRIVER_FILES`,
/// the driver library is exposed as `TDECK_ADPKG_PATH`, and the deck runtime
/// directory with the wrapper and shims leads `LD_LIBRARY_PATH`. `$PREFIX/lib`
/// stays last. `LD_PRELOAD` is deliberately left to the caller.
pub fn environment(
    paths: &DeckPaths,
    driver_name: &str,
    library: &Path,
    prefix: &Path,
) -> Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    let icd = icd_json_path(paths, driver_name)
        .to_string_lossy()
        .to_string();
    env.insert("VK_ICD_FILENAMES".into(), icd.clone());
    env.insert("VK_DRIVER_FILES".into(), icd);

    let library = absolute(library);
    env.insert(
        "TDECK_ADPKG_PATH".into(),
        library.to_string_lossy().to_string(),
    );

    let driver_root = paths.drivers_dir().join(driver_name);
    let driver_lib = if driver_root.join("lib").is_dir() {
        driver_root.join("lib")
    } else {
        library
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| driver_root.join("lib"))
    };

    let runtime_lib = system_deps::runtime_lib_dir(paths);
    let mut ld: Vec<PathBuf> = vec![runtime_lib];
    for candidate in [
        driver_root.join("lib"),
        driver_root.join("lib64"),
        driver_lib.clone(),
    ] {
        if candidate.is_dir() && !ld.iter().any(|existing| existing == &candidate) {
            ld.push(candidate);
        }
    }
    if let Some(parent) = library.parent() {
        let parent = parent.to_path_buf();
        if !ld.iter().any(|existing| existing == &parent) {
            ld.push(parent);
        }
    }
    // Qualcomm AdrenoTools drivers NEED vendor HAL libraries that live in
    // `/vendor/lib64`; that directory is not searched by default in Termux.
    let vendor_lib = Path::new("/vendor/lib64");
    if vendor_lib.is_dir() {
        ld.push(vendor_lib.to_path_buf());
    }
    ld.push(prefix.join("lib"));
    let ld_refs: Vec<&Path> = ld.iter().map(PathBuf::as_path).collect();
    env.insert(
        "LD_LIBRARY_PATH".into(),
        crate::drivers::join_library_path(&ld_refs),
    );

    let dri = driver_lib.join("dri");
    let mut libgl = vec![driver_lib.as_path()];
    if dri.is_dir() {
        libgl.push(dri.as_path());
    }
    env.insert(
        "LIBGL_DRIVERS_PATH".into(),
        crate::drivers::join_library_path(&libgl),
    );

    for (key, value) in [
        ("MESA_NO_ERROR", "1"),
        ("MESA_VK_WSI_PRESENT_MODE", "mailbox"),
        ("TU_DEBUG", "noconform"),
        ("LIBGL_DRI3_DISABLE", "1"),
    ] {
        env.insert(key.to_string(), value.to_string());
    }

    Ok(env)
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    fs::canonicalize(path).unwrap_or_else(|_| {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::{import_driver, load_driver};

    fn deck_with_driver(
        tmp: &Path,
        name: &str,
        files: &[(&str, &str)],
    ) -> (DeckPaths, DriverProfile) {
        let paths = DeckPaths::new(tmp.join("deck"));
        paths.ensure_layout().unwrap();
        let lib = paths.drivers_dir().join(name).join("lib");
        fs::create_dir_all(&lib).unwrap();
        for (file, contents) in files {
            fs::write(lib.join(file), contents).unwrap();
        }
        let profile = load_driver(&paths.drivers_dir(), name).unwrap();
        (paths, profile)
    }

    const META: &str = r#"{
        "name": "Turnip Adreno Driver",
        "packageVersion": "T31",
        "driverVersion": "27.0.0-T31-1.4.368",
        "libraryName": "vulkan.purple.so"
    }"#;

    #[test]
    fn adpkg_detects_meta_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, profile) = deck_with_driver(
            tmp.path(),
            "purple",
            &[("meta.json", META), ("vulkan.purple.so", "ELF")],
        );
        let info = detect(&profile).expect("adpkg layout");
        assert_eq!(info.library, profile.lib_dir.join("vulkan.purple.so"));
        let meta = info.meta.expect("meta parsed");
        assert_eq!(meta.name, "Turnip Adreno Driver");
        assert_eq!(meta.version, "T31");
        assert_eq!(meta.library_name, "vulkan.purple.so");
    }

    #[test]
    fn adpkg_layout_without_meta_uses_vulkan_names() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, profile) = deck_with_driver(tmp.path(), "adreno", &[("vulkan.adreno.so", "ELF")]);
        let info = detect(&profile).expect("adpkg layout");
        assert_eq!(info.library, profile.lib_dir.join("vulkan.adreno.so"));
        assert!(info.meta.is_none());
    }

    #[test]
    fn adpkg_environment_prepends_runtime_lib_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let (paths, profile) = deck_with_driver(
            tmp.path(),
            "purple",
            &[("meta.json", META), ("vulkan.purple.so", "ELF")],
        );
        let info = detect(&profile).unwrap();
        let prefix = Path::new("/prefix");
        let env = environment(&paths, &profile.name, &info.library, prefix).unwrap();

        let icd = icd_json_path(&paths, &profile.name);
        assert_eq!(env["VK_ICD_FILENAMES"], icd.to_string_lossy());
        assert_eq!(env["VK_DRIVER_FILES"], env["VK_ICD_FILENAMES"]);
        assert!(Path::new(&env["TDECK_ADPKG_PATH"]).is_absolute());
        assert!(env["TDECK_ADPKG_PATH"].ends_with("vulkan.purple.so"));

        let ld: Vec<&str> = env["LD_LIBRARY_PATH"].split(':').collect();
        let runtime = system_deps::runtime_lib_dir(&paths)
            .to_string_lossy()
            .to_string();
        let driver_lib = profile.lib_dir.to_string_lossy().to_string();
        assert_eq!(ld.first().copied(), Some(runtime.as_str()));
        assert!(ld.iter().any(|entry| *entry == driver_lib));
        assert_eq!(ld.last().copied(), Some("/prefix/lib"));
        assert_eq!(env["MESA_NO_ERROR"], "1");
        assert_eq!(env["MESA_VK_WSI_PRESENT_MODE"], "mailbox");
        assert_eq!(env["TU_DEBUG"], "noconform");
        assert_eq!(env["LIBGL_DRI3_DISABLE"], "1");
        assert!(!env.contains_key("GALLIUM_DRIVER"));
        assert!(!env.contains_key("LD_PRELOAD"));
        assert!(env["LIBGL_DRIVERS_PATH"].starts_with(driver_lib.as_str()));
    }

    #[test]
    fn adpkg_wrapper_compiles_and_exports_entrypoints() {
        if crate::runners::which("cc").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        let wrapper = ensure_wrapper(&paths).expect("wrapper compiled");
        assert!(wrapper.is_file(), "{} missing", wrapper.display());

        let bytes = fs::read(&wrapper).unwrap();
        for symbol in [
            "vk_icdGetInstanceProcAddr",
            "vk_icdNegotiateLoaderICDInterfaceVersion",
            "AHardwareBuffer_allocate",
            "AHardwareBuffer_acquire",
            "AHardwareBuffer_release",
        ] {
            assert!(
                bytes
                    .windows(symbol.len())
                    .any(|window| window == symbol.as_bytes()),
                "{symbol} missing from wrapper"
            );
        }

        let alias = wrapper.parent().unwrap().join(NATIVEWINDOW_ALIAS);
        let metadata = fs::symlink_metadata(&alias).unwrap();
        assert!(metadata.file_type().is_symlink());
        assert_eq!(fs::read_link(&alias).unwrap(), PathBuf::from(WRAPPER_NAME));

        // A second call is cached and still succeeds.
        assert_eq!(ensure_wrapper(&paths).unwrap(), wrapper);
    }

    #[test]
    fn wrapper_rebuilds_when_source_changes() {
        if crate::runners::which("cc").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        const SOURCE_A: &str = "int tdeck_wrapper_source_a(void) { return 1; }";
        const SOURCE_B: &str = "int tdeck_wrapper_source_b(void) { return 2; }";

        let wrapper = ensure_wrapper_with_source(&paths, SOURCE_A).expect("source A compiled");
        let bytes_a = fs::read(&wrapper).unwrap();
        assert!(bytes_a
            .windows("tdeck_wrapper_source_a".len())
            .any(|window| window == b"tdeck_wrapper_source_a"));
        let marker = paths.root().join("runtime/adpkg-icd.src");
        assert_eq!(fs::read_to_string(&marker).unwrap(), SOURCE_A);

        let wrapper = ensure_wrapper_with_source(&paths, SOURCE_B).expect("source B compiled");
        let bytes_b = fs::read(&wrapper).unwrap();
        assert!(bytes_b
            .windows("tdeck_wrapper_source_b".len())
            .any(|window| window == b"tdeck_wrapper_source_b"));
        assert!(!bytes_b
            .windows("tdeck_wrapper_source_a".len())
            .any(|window| window == b"tdeck_wrapper_source_a"));
        assert_eq!(fs::read_to_string(&marker).unwrap(), SOURCE_B);
    }

    #[test]
    fn adpkg_import_generates_icd_from_root_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let source = tmp.path().join("incoming.adpkg");
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join("meta.json"),
            META.replace("vulkan.purple.so", "vulkan.adreno.so"),
        )
        .unwrap();
        fs::write(source.join("vulkan.adreno.so"), b"ELF").unwrap();

        let profile = import_driver(&paths, "adreno-import", &source, false).unwrap();
        let info = detect(&profile).expect("imported adpkg layout");
        assert!(info.library.ends_with("vulkan.adreno.so"));
        assert_eq!(info.meta.unwrap().library_name, "vulkan.adreno.so");

        let wrapper = system_deps::runtime_lib_dir(&paths).join(WRAPPER_NAME);
        fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
        fs::write(&wrapper, b"ELF").unwrap();
        let icd = write_icd(&paths, &profile, &wrapper).unwrap();
        assert_eq!(icd, icd_json_path(&paths, "adreno-import"));

        let raw = fs::read_to_string(&icd).unwrap();
        let standard =
            fs::read_to_string(paths.drivers_dir().join("adreno-import/icd.json")).unwrap();
        assert_eq!(standard, raw, "standard icd.json must use the wrapper too");
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let library = value["ICD"]["library_path"].as_str().unwrap();
        assert_eq!(Path::new(library), wrapper.as_path());
        assert!(Path::new(library).is_absolute());
        assert_eq!(value["ICD"]["api_version"], "27.0.0");
    }

    #[test]
    fn extracts_three_component_versions() {
        assert_eq!(extract_version("27.0.0-T31-1.4.368"), Some("27.0.0".into()));
        assert_eq!(extract_version("1.3.0"), Some("1.3.0".into()));
        assert_eq!(extract_version("T31"), None);
        assert_eq!(extract_version(""), None);
    }
}
