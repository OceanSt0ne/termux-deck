//! Isolated graphics drivers and Vulkan ICD manifests.
//!
//! A driver is a directory under `drivers/<name>/` with a `lib/` folder that
//! owns a Vulkan ICD library (`libvulkan_*.so` or an AdrenoTools
//! `vulkan.*.so`, and usually EGL/GLES libraries). TermuxDeck never writes to
//! `$PREFIX/lib`: it generates a private `icd.json` next to the driver and
//! points `VK_ICD_FILENAMES`, `VK_DRIVER_FILES` and `LD_LIBRARY_PATH` at it for
//! the game process only.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::error::{Error, Result};
use crate::models::{validate_id, DriverKind, DriverProfile};
use crate::paths::{prefix_dir, DeckPaths};
use crate::util::{atomic_write, copy_dir_all, list_dirs};

use crate::{adpkg, system_deps};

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
        // AdrenoTools packages need the shim wrapper and their own layout.
        if let Some(info) = adpkg::detect(&self.profile) {
            if let Some(root) = root_from_profile(&self.profile) {
                let paths = DeckPaths::new(root);
                if let Ok(adpkg_env) =
                    adpkg::environment(&paths, &self.profile.name, &info.library, prefix)
                {
                    return adpkg_env;
                }
            }
        }
        let icd = self.icd_path.to_string_lossy().to_string();
        env.insert("VK_ICD_FILENAMES".into(), icd.clone());
        env.insert("VK_DRIVER_FILES".into(), icd);

        let lib = self.lib_dir.as_path();
        let dri = self.lib_dir.join("dri");
        let mut libgl = vec![lib];
        if dri.is_dir() {
            libgl.push(dri.as_path());
        }
        env.insert("LIBGL_DRIVERS_PATH".into(), join_library_path(&libgl));

        let gbm = self.lib_dir.join("gbm");
        let driver_dirs = driver_library_dirs(&self.profile, &self.icd_path);
        let mut ld: Vec<&Path> = Vec::new();
        let runtime_lib = root_from_profile(&self.profile).map(runtime_lib_dir_for_root);
        if let Some(runtime) = runtime_lib.as_deref() {
            ld.push(runtime);
        }
        ld.extend(driver_dirs.iter().map(|dir| dir.as_path()));
        if gbm.is_dir() {
            ld.push(gbm.as_path());
        }
        if dri.is_dir() {
            ld.push(dri.as_path());
        }
        let prefix_lib = prefix.join("lib");
        ld.push(prefix_lib.as_path());
        env.insert("LD_LIBRARY_PATH".into(), join_library_path(&ld));

        for (key, value) in [
            ("MESA_NO_ERROR", "1"),
            ("MESA_VK_WSI_PRESENT_MODE", "mailbox"),
            ("TU_DEBUG", "noconform"),
            ("LIBGL_DRI3_DISABLE", "1"),
        ] {
            env.entry(key.to_string())
                .or_insert_with(|| value.to_string());
        }

        if matches!(
            self.profile.kind,
            DriverKind::Turnip | DriverKind::MesaKgsl | DriverKind::Zink
        ) {
            for (key, value) in [
                ("GALLIUM_DRIVER", "zink"),
                ("MESA_LOADER_DRIVER_OVERRIDE", "zink"),
                ("ZINK_DESCRIPTORS", "lazy"),
            ] {
                env.entry(key.to_string())
                    .or_insert_with(|| value.to_string());
            }
        }

        env
    }
}

/// The deck root of a driver living at `<root>/drivers/<name>`.
fn root_from_profile(profile: &DriverProfile) -> Option<&Path> {
    profile.path.parent()?.parent()
}

/// Deck-private library directory with runtime shims and AdrenoTools wrappers.
fn runtime_lib_dir_for_root(root: &Path) -> PathBuf {
    root.join("runtime").join("lib")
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

/// Put `library` first in an `LD_PRELOAD` list, keeping existing entries once.
///
/// `LD_PRELOAD` accepts `:` and whitespace separators; the result always uses
/// `:` so the loader sees each entry exactly once.
fn merge_preload(existing: Option<&str>, library: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut add = |part: &str| {
        let part = part.trim();
        if !part.is_empty() && !parts.iter().any(|seen| seen == part) {
            parts.push(part.to_string());
        }
    };
    add(library);
    if let Some(existing) = existing {
        for part in existing.split([':', ' ', '\t', '\n']) {
            add(part);
        }
    }
    parts.join(":")
}

/// Is `name` a Vulkan ICD library accepted from Mesa or AdrenoTools layouts?
///
/// Mesa ships `libvulkan_*.so`; AdrenoTools packages ship `vulkan.*.so` (for
/// example `vulkan.adreno.so` or `vulkan.purple.so`). The match is
/// case-insensitive.
pub(crate) fn is_vulkan_library_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    (name.starts_with("libvulkan_") || name.starts_with("vulkan.")) && name.ends_with(".so")
}

/// Find the Vulkan ICD library in `lib_dir`, preferring Turnip/Freedreno.
///
/// Order: Turnip/Freedreno, then Adreno/Purple, then a generic ICD; an
/// llvmpipe/swrast library is only used when nothing else is available.
pub fn detect_vulkan_library(lib_dir: &Path) -> Option<String> {
    let mut candidates: Vec<String> = fs::read_dir(lib_dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            is_vulkan_library_name(&name).then_some(name)
        })
        .collect();
    candidates.sort_by_key(|name| {
        let lower = name.to_ascii_lowercase();
        let score = if lower.contains("freedreno") || lower.contains("turnip") {
            -30
        } else if lower.contains("adreno") || lower.contains("purple") {
            -20
        } else if lower.contains("lvp") || lower.contains("swrast") {
            10
        } else {
            0
        };
        (score, lower)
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
                "no Vulkan ICD library (libvulkan_*.so or vulkan.*.so) in {}",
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

/// Whether the driver's Vulkan ICD library is a glibc/Linux-container build.
///
/// Some assets advertised for Termux (for example the Hub
/// `termux-desktop-turnip` package) are actually linked against glibc: the
/// ICD references `libc.so.6` and the glibc `ld-linux-aarch64.so.1` loader.
/// Bionic cannot load such a library, so the Bionic soname shims below would
/// only hide the mismatch.
fn is_glibc_driver(profile: &DriverProfile) -> bool {
    if profile.kind == DriverKind::System {
        return false;
    }
    let Some(vulkan_lib) = profile.vulkan_lib.as_deref() else {
        return false;
    };
    let Ok(bytes) = fs::read(profile.lib_dir.join(vulkan_lib)) else {
        return false;
    };
    contains_bytes(&bytes, b"libc.so.6") || contains_bytes(&bytes, b"ld-linux-aarch64.so.1")
}

/// Does `haystack` contain the byte sequence `needle`?
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Create `<driver>/lib/libdrm.so.2` as a link to the host's Bionic
/// `$PREFIX/lib/libdrm.so` when the driver lacks a versioned libdrm.
fn ensure_libdrm_compat(profile: &DriverProfile) -> Option<PathBuf> {
    let system_lib = prefix_dir().join("lib/libdrm.so");
    ensure_libdrm_compat_with(profile, Some(system_lib.as_path()))
}

/// Testable [`ensure_libdrm_compat`] with an injectable host libdrm path.
///
/// Freshly installed Bionic Mesa/Freedreno builds `dlopen` `libdrm.so.2`
/// (the Android soname), while Termux only ships the unversioned
/// `$PREFIX/lib/libdrm.so`. Linking the latter into the driver's private
/// `lib/` keeps the shim next to the driver instead of touching `$PREFIX`.
fn ensure_libdrm_compat_with(
    profile: &DriverProfile,
    system_lib: Option<&Path>,
) -> Option<PathBuf> {
    if profile.kind == DriverKind::System
        || profile.path.as_os_str().is_empty()
        || profile.lib_dir.as_os_str().is_empty()
        || is_glibc_driver(profile)
    {
        return None;
    }
    let bundled = [
        profile.lib_dir.join("libdrm.so.2"),
        profile.path.join("libdrm.so.2"),
        profile.path.join("lib64/libdrm.so.2"),
    ];
    if bundled
        .iter()
        .any(|candidate| candidate.symlink_metadata().is_ok())
    {
        return None;
    }
    let system_lib = system_lib?;
    if !system_lib.is_file() {
        return None;
    }
    let link = profile.lib_dir.join("libdrm.so.2");
    crate::util::ensure_symlink(system_lib, &link).ok()?;
    Some(link)
}

/// Sonames Bionic Mesa builds `dlopen` that Termux ships unversioned.
///
/// Android's linker resolves the versioned names (`libxcb-dri3.so.0`), while
/// Termux packages install only `libxcb-dri3.so`. Each pair is the requested
/// soname and the unversioned `$PREFIX/lib` file that satisfies it.
const BIONIC_SONAME_ALIASES: &[(&str, &str)] = &[
    ("libxcb-dri3.so.0", "libxcb-dri3.so"),
    ("libwayland-client.so.0", "libwayland-client.so"),
    ("libxcb.so.1", "libxcb.so"),
    ("libX11-xcb.so.1", "libX11-xcb.so"),
    ("libxcb-present.so.0", "libxcb-present.so"),
    ("libxcb-xfixes.so.0", "libxcb-xfixes.so"),
    ("libxcb-sync.so.1", "libxcb-sync.so"),
    ("libxcb-randr.so.0", "libxcb-randr.so"),
    ("libxcb-shm.so.0", "libxcb-shm.so"),
    ("libxshmfence.so.1", "libxshmfence.so"),
    ("libexpat.so.1", "libexpat.so"),
    ("libstdc++.so.6", "libstdc++.so"),
    ("libgcc_s.so.1", "libgcc_s.so"),
    ("libz.so.1", "libz.so"),
    ("libzstd.so.1", "libzstd.so"),
];

/// Does `path` start with the ELF magic number?
fn is_elf_file(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).is_ok() && &magic == b"\x7fELF"
}

/// Link every missing Bionic soname alias from `prefix_lib` into the driver.
///
/// Returns the links it created; existing driver files and non-ELF host
/// libraries are left untouched.
fn ensure_soname_compat_with(profile: &DriverProfile, prefix_lib: &Path) -> Vec<PathBuf> {
    let mut created = Vec::new();
    if profile.kind == DriverKind::System
        || profile.path.as_os_str().is_empty()
        || profile.lib_dir.as_os_str().is_empty()
        || is_glibc_driver(profile)
    {
        return created;
    }
    for (soname, base) in BIONIC_SONAME_ALIASES {
        if profile.lib_dir.join(soname).symlink_metadata().is_ok() {
            continue;
        }
        let host = prefix_lib.join(base);
        if !is_elf_file(&host) {
            continue;
        }
        let link = profile.lib_dir.join(soname);
        if crate::util::ensure_symlink(&host, &link).is_ok() {
            created.push(link);
        }
    }
    created
}

/// [`ensure_soname_compat_with`] against the host `$PREFIX/lib`.
fn ensure_soname_compat(profile: &DriverProfile) -> Vec<PathBuf> {
    ensure_soname_compat_with(profile, &prefix_dir().join("lib"))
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
    // AdrenoTools packages need the compiled shim wrapper instead of a plain
    // manifest pointing straight at the driver library.
    if adpkg::detect(&profile).is_some() {
        let _ = system_deps::ensure_runtime_shims(paths);
        let wrapper = adpkg::ensure_wrapper(paths)?;
        let icd_path = adpkg::write_icd(paths, &profile, &wrapper)?;
        return Ok(PreparedDriver {
            lib_dir: profile.lib_dir.clone(),
            profile,
            icd_path,
        });
    }
    // Best effort: a missing shim must not stop the manifest from being written.
    let _ = ensure_libdrm_compat(&profile);
    let _ = ensure_soname_compat(&profile);
    let _ = system_deps::ensure_runtime_shims(paths);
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

    let source_lib_dir = source.join("lib");
    let source_has_lib = source_lib_dir.is_dir();
    let source_lib = if source_has_lib {
        source_lib_dir
    } else {
        source.to_path_buf()
    };
    copy_dir_all(&source_lib, &target.join("lib"))?;
    // Mesa/Wine-style bundles keep extra libraries in a sibling `lib64/`;
    // the driver search path already includes it, so copy it next to `lib/`.
    if source_has_lib && source.join("lib64").is_dir() {
        copy_dir_all(&source.join("lib64"), &target.join("lib64"))?;
    }

    let profile = load_driver(&paths.drivers_dir(), name)?;
    if profile.vulkan_lib.is_none() {
        let _ = fs::remove_dir_all(&target);
        return Err(Error::Driver(format!(
            "no Vulkan ICD library (libvulkan_*.so or vulkan.*.so) found in {}",
            source_lib.display()
        )));
    }
    generate_icd(&profile)?;
    Ok(profile)
}

/// Does `dir` contain at least one file whose name looks like a shared library?
fn contains_shared_library(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let is_dir = entry.file_type().is_ok_and(|file_type| file_type.is_dir());
        !is_dir
            && entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains(".so")
    })
}

/// Collect every subdirectory of `root` that holds a shared library.
///
/// The walk is bounded to `depth` levels, skips symlinks and visits entries in
/// sorted order so the resulting search path is deterministic.
fn collect_so_dirs(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_dir()))
        .map(|entry| entry.path())
        .collect();
    children.sort();
    for child in children {
        if contains_shared_library(&child) {
            out.push(child.clone());
        }
        collect_so_dirs(&child, depth - 1, out);
    }
}

/// Directories that must be on `LD_LIBRARY_PATH` for a driver, in order:
/// driver root, `lib`, `lib64`, the manifest library's parent, then every
/// subdirectory under the driver root that contains a `.so` file.
pub fn driver_library_dirs(profile: &DriverProfile, icd_path: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if profile.kind == DriverKind::System || profile.path.as_os_str().is_empty() {
        return dirs;
    }

    let root = profile.path.as_path();
    // The declared root and library directory are always on the path, even if
    // the driver has not been materialised on disk yet.
    for declared in [root, profile.lib_dir.as_path()] {
        if declared.as_os_str().is_empty() {
            continue;
        }
        if !dirs.iter().any(|existing| existing.as_path() == declared) {
            dirs.push(declared.to_path_buf());
        }
    }

    let mut conditional = vec![root.join("lib64")];
    if let Some(parent) =
        manifest_library(icd_path).and_then(|library| library.parent().map(Path::to_path_buf))
    {
        conditional.push(parent);
    }
    for candidate in conditional {
        if candidate.is_dir() && !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    }

    let mut scanned = Vec::new();
    collect_so_dirs(root, 3, &mut scanned);
    for dir in scanned {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }

    dirs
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

/// Upper bound for the `vulkaninfo --summary` smoke test.
pub const VULKANINFO_TIMEOUT: Duration = Duration::from_secs(20);

/// Result of exercising one driver's Vulkan stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverTestReport {
    pub name: String,
    pub ok: bool,
    pub icd_ok: bool,
    pub library_ok: bool,
    pub vulkaninfo_ok: bool,
    pub exit_code: Option<i32>,
    pub message: String,
    /// Trimmed stdout + stderr, capped to keep the report readable.
    pub output: String,
}

fn cap_output(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Resolve the `ICD.library_path` from a manifest, relative to the manifest.
fn manifest_library(icd_path: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(icd_path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let library = value.get("ICD")?.get("library_path")?.as_str()?;
    let path = PathBuf::from(library);
    Some(if path.is_absolute() {
        path
    } else {
        icd_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(path)
    })
}

/// Run `vulkaninfo --summary` with a fully specified environment.
///
/// Returns `(ok, exit_code, output, timed_out)`.
fn run_vulkaninfo(
    vulkaninfo: &Path,
    env: &BTreeMap<String, String>,
) -> std::io::Result<(bool, Option<i32>, String, bool)> {
    let mut child = ProcessCommand::new(vulkaninfo)
        .arg("--summary")
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= VULKANINFO_TIMEOUT {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => break None,
        }
    };

    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut stdout);
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    let mut combined = stdout;
    if !stderr.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&stderr);
    }
    let output = cap_output(combined.trim(), 8000);

    let ok = !timed_out && status.as_ref().is_some_and(|status| status.success());
    Ok((
        ok,
        status.and_then(|status| status.code()),
        output,
        timed_out,
    ))
}

/// Does the host install a native Mesa Freedreno/Turnip ICD manifest?
fn host_has_freedreno_icd(prefix: &Path) -> bool {
    let Ok(entries) = fs::read_dir(prefix.join("share/vulkan/icd.d")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        name.starts_with("freedreno_icd") && name.ends_with(".json") && entry.path().is_file()
    })
}

/// Extra environment for the virtual `system` driver smoke test.
///
/// This never selects an ICD by path; it only filters host discovery to the
/// native Turnip/Freedreno manifest when one is installed. Broken host ICDs
/// (for example a crashing SwiftShader build) are otherwise loaded by the
/// loader and can make `vulkaninfo --summary` segfault.
fn system_test_environment(prefix: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if host_has_freedreno_icd(prefix) {
        env.insert("VK_LOADER_DRIVERS_SELECT".into(), "*freedreno*".into());
    }
    env
}

/// Validate the host's native Mesa Turnip ICD when the driver is a glibc build.
///
/// The driver's own ICD cannot load on Bionic, so this deliberately omits
/// `VK_ICD_FILENAMES` / `VK_DRIVER_FILES` and lets the loader use its default
/// (native) ICD directories.
fn test_glibc_native_fallback(
    profile: &DriverProfile,
    prefix: &Path,
    lookup: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<DriverTestReport> {
    let mut env = BTreeMap::new();
    if let Ok(path) = std::env::var("PATH") {
        env.insert("PATH".into(), path);
    }
    if let Ok(home) = std::env::var("HOME") {
        env.insert("HOME".into(), home);
    }
    let tmp = prefix.join("tmp").to_string_lossy().to_string();
    env.insert("TMPDIR".into(), tmp.clone());
    env.insert("XDG_RUNTIME_DIR".into(), tmp);
    env.insert(
        "LD_LIBRARY_PATH".into(),
        prefix.join("lib").to_string_lossy().to_string(),
    );
    // Some hosts ship a SwiftShader ICD that crashes vulkaninfo. Keep loader
    // discovery (no VK_ICD_FILENAMES) but restrict it to the native Turnip ICD.
    env.insert("VK_LOADER_DRIVERS_SELECT".into(), "*freedreno*".into());
    let shim = prefix
        .join("lib/libandroid-shmem.so")
        .to_string_lossy()
        .to_string();
    let preload = merge_preload(env.get("LD_PRELOAD").map(String::as_str), &shim);
    if !preload.is_empty() {
        env.insert("LD_PRELOAD".into(), preload);
    }

    let Some(vulkaninfo) = lookup("vulkaninfo") else {
        return Ok(DriverTestReport {
            name: profile.name.clone(),
            ok: false,
            icd_ok: true,
            library_ok: true,
            vulkaninfo_ok: false,
            exit_code: None,
            message: "vulkaninfo is missing; install it with `pkg install vulkan-tools`"
                .to_string(),
            output: String::new(),
        });
    };
    let (ok, exit_code, output, _) = match run_vulkaninfo(&vulkaninfo, &env) {
        Ok(result) => result,
        Err(err) => {
            return Ok(DriverTestReport {
                name: profile.name.clone(),
                ok: false,
                icd_ok: true,
                library_ok: true,
                vulkaninfo_ok: false,
                exit_code: None,
                message: format!("could not start vulkaninfo: {err}"),
                output: String::new(),
            });
        }
    };
    let message = if ok {
        "glibc build cannot load on Bionic; validated the native Mesa Turnip ICD instead (install mesa-vulkan-icd-freedreno)"
    } else {
        "glibc build cannot load on Bionic and the native Mesa Turnip ICD failed; run 'pkg install mesa-vulkan-icd-freedreno'"
    };
    Ok(DriverTestReport {
        name: profile.name.clone(),
        ok,
        icd_ok: true,
        library_ok: true,
        vulkaninfo_ok: ok,
        exit_code,
        message: message.to_string(),
        output,
    })
}

/// Check the driver manifest, its library and run `vulkaninfo --summary`.
pub fn test_driver_icd(paths: &DeckPaths, name: &str) -> Result<DriverTestReport> {
    test_driver_icd_with(paths, name, &|program| crate::runners::which(program))
}

/// Testable [`test_driver_icd`] with an injectable `vulkaninfo` lookup.
fn test_driver_icd_with(
    paths: &DeckPaths,
    name: &str,
    lookup: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<DriverTestReport> {
    let profile = load_driver(&paths.drivers_dir(), name)?;
    let prefix = prefix_dir();

    if is_glibc_driver(&profile) {
        if matches!(
            profile.kind,
            DriverKind::Turnip | DriverKind::MesaKgsl | DriverKind::Zink
        ) {
            return test_glibc_native_fallback(&profile, &prefix, lookup);
        }
        return Ok(DriverTestReport {
            name: profile.name,
            ok: false,
            icd_ok: false,
            library_ok: false,
            vulkaninfo_ok: false,
            exit_code: None,
            message: "glibc build cannot load on Bionic; install the native Mesa Turnip ICD with 'pkg install mesa-vulkan-icd-freedreno'".to_string(),
            output: String::new(),
        });
    }

    let (icd_ok, library_ok, driver_env) = if profile.kind == DriverKind::System {
        (true, true, system_test_environment(&prefix))
    } else if let Some(info) = adpkg::detect(&profile) {
        let wrapper = adpkg::ensure_wrapper(paths)?;
        let icd_path = adpkg::write_icd(paths, &profile, &wrapper)?;
        let resolved_library = manifest_library(&icd_path);
        let icd_ok =
            icd_path.is_file() && resolved_library.as_ref().is_some_and(|path| path.is_file());
        let library_ok = info.library.is_file();
        let prepared = PreparedDriver {
            profile: profile.clone(),
            icd_path,
            lib_dir: profile.lib_dir.clone(),
        };
        (icd_ok, library_ok, prepared.environment(&prefix))
    } else {
        // Best effort: the checks below decide whether the manifest is usable.
        let _ = ensure_libdrm_compat(&profile);
        let _ = ensure_soname_compat(&profile);
        let _ = system_deps::ensure_runtime_shims(paths);
        let _ = generate_icd(&profile);
        let icd_path = profile.icd_path.clone();
        let lib_dir = profile.lib_dir.clone();
        let resolved_library = manifest_library(&icd_path);
        let manifest_file_ok = resolved_library.as_ref().is_some_and(|path| path.is_file());
        let icd_ok = icd_path.is_file() && resolved_library.is_some() && manifest_file_ok;
        let library_ok = detect_vulkan_library(&lib_dir).is_some() && manifest_file_ok;
        let prepared = PreparedDriver {
            profile: profile.clone(),
            icd_path,
            lib_dir,
        };
        (icd_ok, library_ok, prepared.environment(&prefix))
    };

    let mut command_env = driver_env;
    if let Ok(path) = std::env::var("PATH") {
        command_env.insert("PATH".into(), path);
    }
    if let Ok(home) = std::env::var("HOME") {
        command_env.insert("HOME".into(), home);
    }
    let tmp = prefix.join("tmp").to_string_lossy().to_string();
    command_env.insert("TMPDIR".into(), tmp.clone());
    command_env.insert("XDG_RUNTIME_DIR".into(), tmp);
    let shim = prefix
        .join("lib/libandroid-shmem.so")
        .to_string_lossy()
        .to_string();
    let preload = merge_preload(command_env.get("LD_PRELOAD").map(String::as_str), &shim);
    if !preload.is_empty() {
        command_env.insert("LD_PRELOAD".into(), preload);
    }

    let Some(vulkaninfo) = lookup("vulkaninfo") else {
        return Ok(DriverTestReport {
            name: profile.name,
            ok: false,
            icd_ok,
            library_ok,
            vulkaninfo_ok: false,
            exit_code: None,
            message: "vulkaninfo is missing; install it with `pkg install vulkan-tools`"
                .to_string(),
            output: String::new(),
        });
    };

    let (vulkaninfo_ok, exit_code, output, timed_out) =
        match run_vulkaninfo(&vulkaninfo, &command_env) {
            Ok(result) => result,
            Err(err) => {
                return Ok(DriverTestReport {
                    name: profile.name,
                    ok: false,
                    icd_ok,
                    library_ok,
                    vulkaninfo_ok: false,
                    exit_code: None,
                    message: format!("could not start vulkaninfo: {err}"),
                    output: String::new(),
                });
            }
        };

    let mut problems = Vec::new();
    if !icd_ok {
        problems.push("ICD manifest is invalid");
    }
    if !library_ok {
        problems.push("Vulkan library is missing");
    }
    if timed_out {
        problems.push("vulkaninfo timed out");
    } else if !vulkaninfo_ok {
        problems.push("vulkaninfo failed");
    }
    let message = if problems.is_empty() {
        "all checks passed".to_string()
    } else {
        problems.join("; ")
    };

    Ok(DriverTestReport {
        name: profile.name,
        ok: icd_ok && library_ok && vulkaninfo_ok,
        icd_ok,
        library_ok,
        vulkaninfo_ok,
        exit_code,
        message,
        output,
    })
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
    fn recognises_mesa_and_adrenotools_library_names() {
        for name in [
            "libvulkan_freedreno.so",
            "libvulkan_lvp.so",
            "vulkan.adreno.so",
            "vulkan.purple.so",
            "VULKAN.Adreno.SO",
        ] {
            assert!(is_vulkan_library_name(name), "{name} should match");
        }
        for name in ["libvulkan.so.1", "notadreno_utils.so", "meta.json", "vulkan.adreno"] {
            assert!(!is_vulkan_library_name(name), "{name} should not match");
        }
    }

    #[test]
    fn detects_adrenotools_library_over_generic_and_lvp() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("libvulkan_lvp.so"), b"x").unwrap();
        fs::write(lib.join("libvulkan_custom.so"), b"x").unwrap();
        fs::write(lib.join("vulkan.adreno.so"), b"x").unwrap();
        assert_eq!(
            detect_vulkan_library(&lib),
            Some("vulkan.adreno.so".into())
        );
    }

    #[test]
    fn imports_adrenotools_layout_and_preserves_companions() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let source = tmp.path().join("Qualcomm_840_adpkg");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("meta.json"), b"{}").unwrap();
        fs::write(source.join("vulkan.adreno.so"), b"ELF").unwrap();
        let companions = [
            "notadreno_utils.so",
            "notgsl.so",
            "notllvm-glnext.so",
            "notllvm-qgl.so",
        ];
        for companion in companions {
            fs::write(source.join(companion), b"ELF").unwrap();
        }

        let profile = import_driver(&paths, "adreno-840", &source, false).unwrap();
        assert_eq!(profile.vulkan_lib.as_deref(), Some("vulkan.adreno.so"));
        let target = paths.drivers_dir().join("adreno-840/lib");
        assert!(target.join("meta.json").is_file());
        for file in ["vulkan.adreno.so", "notadreno_utils.so", "notgsl.so", "notllvm-glnext.so", "notllvm-qgl.so"] {
            assert!(target.join(file).is_file(), "missing {file}");
        }

        let raw = fs::read_to_string(&profile.icd_path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let library = value["ICD"]["library_path"].as_str().unwrap();
        assert!(Path::new(library).is_absolute());
        assert!(library.ends_with("vulkan.adreno.so"));
    }

    #[test]
    fn detects_purple_adrenotools_library() {
        let tmp = tempfile::tempdir().unwrap();
        let driver_dir = tmp.path().join("drivers/purple-turnip");
        fs::create_dir_all(driver_dir.join("lib")).unwrap();
        fs::write(driver_dir.join("lib/meta.json"), b"{}").unwrap();
        fs::write(driver_dir.join("lib/vulkan.purple.so"), b"ELF").unwrap();
        let profile = load_driver(&tmp.path().join("drivers"), "purple-turnip").unwrap();
        assert_eq!(
            profile.vulkan_lib.as_deref(),
            Some("vulkan.purple.so")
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
    fn import_preserves_lib64() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let source = tmp.path().join("turnip-full");
        fs::create_dir_all(source.join("lib")).unwrap();
        fs::create_dir_all(source.join("lib64")).unwrap();
        fs::write(source.join("lib/libvulkan_freedreno.so"), b"ELF").unwrap();
        fs::write(source.join("lib64/libextra.so"), b"ELF").unwrap();

        let profile = import_driver(&paths, "turnip-full", &source, false).unwrap();
        assert_eq!(profile.vulkan_lib.as_deref(), Some("libvulkan_freedreno.so"));
        assert!(paths
            .drivers_dir()
            .join("turnip-full/lib/libvulkan_freedreno.so")
            .is_file());
        let lib64 = paths
            .drivers_dir()
            .join("turnip-full/lib64/libextra.so");
        assert!(lib64.is_file(), "lib64 library was dropped");
        assert!(fs::canonicalize(&lib64).unwrap().is_file());
    }

    #[test]
    fn libdrm_compat_links_versioned_soname_for_fresh_driver() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip-25", "libvulkan_freedreno.so");
        let system_lib = tmp.path().join("prefix/lib/libdrm.so");
        fs::create_dir_all(system_lib.parent().unwrap()).unwrap();
        fs::write(&system_lib, b"ELF").unwrap();

        let link = ensure_libdrm_compat_with(&profile, Some(&system_lib)).unwrap();
        assert_eq!(link, profile.lib_dir.join("libdrm.so.2"));
        let metadata = fs::symlink_metadata(&link).unwrap();
        assert!(metadata.file_type().is_symlink());
        assert_eq!(fs::read_link(&link).unwrap(), system_lib);
        assert!(link.is_file());
    }

    #[test]
    fn libdrm_compat_leaves_an_existing_libdrm_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip-25", "libvulkan_freedreno.so");
        let existing = profile.lib_dir.join("libdrm.so.2");
        fs::write(&existing, b"driver libdrm").unwrap();
        let system_lib = tmp.path().join("prefix/lib/libdrm.so");
        fs::create_dir_all(system_lib.parent().unwrap()).unwrap();
        fs::write(&system_lib, b"ELF").unwrap();

        assert_eq!(ensure_libdrm_compat_with(&profile, Some(&system_lib)), None);
        let metadata = fs::symlink_metadata(&existing).unwrap();
        assert!(!metadata.file_type().is_symlink());
        assert_eq!(fs::read(&existing).unwrap(), b"driver libdrm");
    }

    #[test]
    fn libdrm_compat_skips_bundled_libdrm_and_missing_host_lib() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip-25", "libvulkan_freedreno.so");
        let system_lib = tmp.path().join("prefix/lib/libdrm.so");
        fs::create_dir_all(system_lib.parent().unwrap()).unwrap();
        fs::write(&system_lib, b"ELF").unwrap();
        assert_eq!(ensure_libdrm_compat_with(&profile, None), None);

        fs::create_dir_all(profile.path.join("lib64")).unwrap();
        fs::write(profile.path.join("lib64/libdrm.so.2"), b"ELF").unwrap();
        assert_eq!(ensure_libdrm_compat_with(&profile, Some(&system_lib)), None);
        assert!(fs::symlink_metadata(profile.lib_dir.join("libdrm.so.2")).is_err());

        let system = DriverProfile::system();
        assert_eq!(ensure_libdrm_compat_with(&system, Some(&system_lib)), None);
    }

    #[test]
    fn detects_glibc_driver_from_icd_library_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let mut profile = fake_driver(tmp.path(), "turnip-desktop", "libvulkan_freedreno.so");
        assert!(!is_glibc_driver(&profile), "plain fake library is Bionic");

        let lib = profile.lib_dir.join("libvulkan_freedreno.so");
        fs::write(&lib, b"\x7fELF...libc.so.6...").unwrap();
        assert!(is_glibc_driver(&profile));

        fs::write(&lib, b"\x7fELF...ld-linux-aarch64.so.1...").unwrap();
        assert!(is_glibc_driver(&profile));

        // A missing library and the virtual system driver are never glibc.
        profile.lib_dir = tmp.path().join("gone");
        assert!(!is_glibc_driver(&profile));
        assert!(!is_glibc_driver(&DriverProfile::system()));

        // A Bionic build references neither glibc marker.
        let bionic = fake_driver(tmp.path(), "turnip-bionic", "libvulkan_freedreno.so");
        assert!(!is_glibc_driver(&bionic));
    }

    #[test]
    fn glibc_driver_skips_bionic_compat_shims() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip-desktop", "libvulkan_freedreno.so");
        fs::write(
            profile.lib_dir.join("libvulkan_freedreno.so"),
            b"\x7fELF...libc.so.6...",
        )
        .unwrap();
        assert!(is_glibc_driver(&profile));

        let prefix_lib = tmp.path().join("prefix/lib");
        fs::create_dir_all(&prefix_lib).unwrap();
        let system_lib = prefix_lib.join("libdrm.so");
        fs::write(&system_lib, b"ELF").unwrap();
        fs::write(prefix_lib.join("libxcb-dri3.so"), b"\x7fELF\x02\x01\x01").unwrap();

        assert_eq!(ensure_libdrm_compat_with(&profile, Some(&system_lib)), None);
        assert!(ensure_soname_compat_with(&profile, &prefix_lib).is_empty());
        assert!(fs::symlink_metadata(profile.lib_dir.join("libdrm.so.2")).is_err());
        assert!(fs::symlink_metadata(profile.lib_dir.join("libxcb-dri3.so.0")).is_err());
    }

    #[test]
    fn soname_compat_links_missing_bionic_sonames() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip-25", "libvulkan_freedreno.so");
        let prefix_lib = tmp.path().join("prefix/lib");
        fs::create_dir_all(&prefix_lib).unwrap();
        let host = prefix_lib.join("libxcb-dri3.so");
        fs::write(&host, b"\x7fELF\x02\x01\x01").unwrap();

        let created = ensure_soname_compat_with(&profile, &prefix_lib);
        let link = profile.lib_dir.join("libxcb-dri3.so.0");
        assert_eq!(created, vec![link.clone()]);
        let metadata = fs::symlink_metadata(&link).unwrap();
        assert!(metadata.file_type().is_symlink());
        assert_eq!(fs::read_link(&link).unwrap(), host);
    }

    #[test]
    fn soname_compat_leaves_an_existing_target_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip-25", "libvulkan_freedreno.so");
        let existing = profile.lib_dir.join("libxcb-dri3.so.0");
        fs::write(&existing, b"driver xcb").unwrap();
        let prefix_lib = tmp.path().join("prefix/lib");
        fs::create_dir_all(&prefix_lib).unwrap();
        fs::write(prefix_lib.join("libxcb-dri3.so"), b"\x7fELF\x02\x01\x01").unwrap();

        assert!(ensure_soname_compat_with(&profile, &prefix_lib).is_empty());
        let metadata = fs::symlink_metadata(&existing).unwrap();
        assert!(!metadata.file_type().is_symlink());
        assert_eq!(fs::read(&existing).unwrap(), b"driver xcb");
    }

    #[test]
    fn soname_compat_skips_non_elf_host_libraries() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip-25", "libvulkan_freedreno.so");
        let prefix_lib = tmp.path().join("prefix/lib");
        fs::create_dir_all(&prefix_lib).unwrap();
        fs::write(prefix_lib.join("libxcb-dri3.so"), b"not an elf").unwrap();

        assert!(ensure_soname_compat_with(&profile, &prefix_lib).is_empty());
        assert!(fs::symlink_metadata(profile.lib_dir.join("libxcb-dri3.so.0")).is_err());
    }

    #[test]
    fn soname_compat_ignores_system_and_empty_drivers() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix_lib = tmp.path().join("prefix/lib");
        fs::create_dir_all(&prefix_lib).unwrap();
        fs::write(prefix_lib.join("libxcb-dri3.so"), b"\x7fELF\x02\x01\x01").unwrap();

        let system = DriverProfile::system();
        assert!(ensure_soname_compat_with(&system, &prefix_lib).is_empty());

        let mut empty = fake_driver(tmp.path(), "turnip-empty", "libvulkan_freedreno.so");
        empty.path = PathBuf::new();
        empty.lib_dir = PathBuf::new();
        assert!(ensure_soname_compat_with(&empty, &prefix_lib).is_empty());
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
    fn zink_defaults_only_for_accelerated_mesa_drivers() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = Path::new("/data/data/com.termux/files/usr");
        for name in ["turnip", "adreno-kgsl", "zink"] {
            let profile = fake_driver(tmp.path(), name, "libvulkan_freedreno.so");
            let env = driver_environment(&profile, prefix);
            assert_eq!(env["GALLIUM_DRIVER"], "zink", "{name}");
            assert_eq!(env["MESA_LOADER_DRIVER_OVERRIDE"], "zink", "{name}");
            assert_eq!(env["ZINK_DESCRIPTORS"], "lazy", "{name}");
            assert_eq!(env["MESA_NO_ERROR"], "1", "{name}");
            assert_eq!(env["MESA_VK_WSI_PRESENT_MODE"], "mailbox", "{name}");
            assert_eq!(env["TU_DEBUG"], "noconform", "{name}");
            assert_eq!(env["LIBGL_DRI3_DISABLE"], "1", "{name}");
            assert!(env["LD_LIBRARY_PATH"].ends_with("files/usr/lib"));
        }

        let swrast = fake_driver(tmp.path(), "swrast", "libvulkan_lvp.so");
        let env = driver_environment(&swrast, prefix);
        assert!(!env.contains_key("GALLIUM_DRIVER"));
        assert!(!env.contains_key("MESA_LOADER_DRIVER_OVERRIDE"));
        assert!(!env.contains_key("ZINK_DESCRIPTORS"));
        assert_eq!(env["MESA_NO_ERROR"], "1");
        assert_eq!(env["TU_DEBUG"], "noconform");
    }

    #[test]
    fn driver_environment_includes_dri_and_gbm_when_present() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip", "libvulkan_freedreno.so");
        fs::create_dir_all(profile.lib_dir.join("dri")).unwrap();
        fs::create_dir_all(profile.lib_dir.join("gbm")).unwrap();
        let env = driver_environment(&profile, Path::new("/prefix"));
        let lib = profile.lib_dir.to_string_lossy().to_string();
        let dri = profile.lib_dir.join("dri").to_string_lossy().to_string();
        let gbm = profile.lib_dir.join("gbm").to_string_lossy().to_string();
        let runtime = runtime_lib_dir_for_root(tmp.path())
            .to_string_lossy()
            .to_string();
        assert_eq!(env["LIBGL_DRIVERS_PATH"], format!("{lib}:{dri}"));
        let root = profile.path.to_string_lossy().to_string();
        let ld = env["LD_LIBRARY_PATH"].split(':').collect::<Vec<_>>();
        assert_eq!(ld[0], runtime.as_str());
        assert_eq!(ld[1], root.as_str());
        assert_eq!(ld[2], lib.as_str());
        assert_eq!(ld[3], gbm.as_str());
        assert_eq!(ld[4], dri.as_str());
        let prefix_position = ld.iter().position(|entry| *entry == "/prefix/lib").unwrap();
        assert!(prefix_position > 4);
    }

    #[test]
    fn driver_environment_includes_every_bundled_library_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = fake_driver(tmp.path(), "turnip", "libvulkan_freedreno.so");
        fs::write(profile.lib_dir.join("libdrm.so.2"), b"ELF").unwrap();
        fs::create_dir_all(profile.path.join("lib64")).unwrap();
        fs::write(profile.path.join("lib64/libextra.so"), b"ELF").unwrap();
        fs::write(profile.path.join("bundled.so"), b"ELF").unwrap();

        let env = driver_environment(&profile, Path::new("/prefix"));
        let ld: Vec<String> = env["LD_LIBRARY_PATH"]
            .split(':')
            .map(str::to_string)
            .collect();
        let root = profile.path.to_string_lossy().to_string();
        let lib = profile.lib_dir.to_string_lossy().to_string();
        let lib64 = profile.path.join("lib64").to_string_lossy().to_string();

        assert!(ld.iter().any(|entry| entry == &root), "{ld:?}");
        assert!(ld.iter().any(|entry| entry == &lib), "{ld:?}");
        assert!(ld.iter().any(|entry| entry == &lib64), "{ld:?}");
        assert!(
            ld.iter().any(|entry| entry.as_str() == "/prefix/lib"),
            "{ld:?}"
        );

        let prefix_position = ld
            .iter()
            .position(|entry| entry.as_str() == "/prefix/lib")
            .unwrap();
        for driver_dir in [&root, &lib, &lib64] {
            let position = ld.iter().position(|entry| entry == driver_dir).unwrap();
            assert!(
                position < prefix_position,
                "{driver_dir} must precede /prefix/lib in {ld:?}"
            );
        }
    }

    #[test]
    fn driver_test_vulkaninfo_sees_bundled_driver_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let profile = fake_driver(tmp.path(), "driver-name", "libvulkan_freedreno.so");
        fs::write(profile.lib_dir.join("libdrm.so.2"), b"ELF").unwrap();
        let script = fake_vulkaninfo(
            tmp.path(),
            "vulkaninfo-env",
            "printf '%s\\n' \"$LD_LIBRARY_PATH\"",
        );

        let report =
            test_driver_icd_with(&paths, "driver-name", &|_| Some(script.clone())).unwrap();
        let lib = profile.lib_dir.to_string_lossy().to_string();
        assert!(report.ok, "{report:?}");
        assert!(report.output.contains(&lib), "{report:?}");
        // The directory holding `libdrm.so.2` must be ahead of the prefix lib.
        let ld: Vec<&str> = report.output.split(':').collect();
        let lib_position = ld.iter().position(|entry| *entry == lib).unwrap();
        if let Some(prefix_position) = ld.iter().position(|entry| entry.ends_with("/usr/lib")) {
            assert!(lib_position < prefix_position, "{report:?}");
        }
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
    fn system_test_filters_host_icds_only_when_freedreno_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("prefix");
        assert!(system_test_environment(&prefix).is_empty());

        let icd_dir = prefix.join("share/vulkan/icd.d");
        fs::create_dir_all(&icd_dir).unwrap();
        fs::write(icd_dir.join("lvp_icd.aarch64.json"), b"{}").unwrap();
        assert!(
            system_test_environment(&prefix).is_empty(),
            "non-freedreno hosts must stay unfiltered"
        );

        fs::write(icd_dir.join("freedreno_icd.aarch64.json"), b"{}").unwrap();
        let env = system_test_environment(&prefix);
        assert_eq!(env["VK_LOADER_DRIVERS_SELECT"], "*freedreno*");
        assert!(!env.contains_key("VK_ICD_FILENAMES"));
        assert!(!env.contains_key("VK_DRIVER_FILES"));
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

    fn shell_path() -> PathBuf {
        for candidate in ["/bin/sh", "/system/bin/sh"] {
            let path = PathBuf::from(candidate);
            if path.is_file() {
                return path;
            }
        }
        crate::runners::which("sh").unwrap_or_else(|| PathBuf::from("/bin/sh"))
    }

    fn fake_vulkaninfo(tmp: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = tmp.join(name);
        fs::write(&path, format!("#!{}\n{}\n", shell_path().display(), body)).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[test]
    fn driver_test_passes_with_a_working_vulkaninfo() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        fake_driver(tmp.path(), "turnip", "libvulkan_freedreno.so");
        let script = fake_vulkaninfo(
            tmp.path(),
            "vulkaninfo-ok",
            "echo Vulkan Instance Version: 1.3.0\nexit 0",
        );

        let report =
            test_driver_icd_with(&paths, "turnip", &|_| Some(script.clone())).unwrap();
        assert!(report.ok, "{report:?}");
        assert!(report.icd_ok);
        assert!(report.library_ok);
        assert!(report.vulkaninfo_ok);
        assert_eq!(report.exit_code, Some(0));
        assert!(report.output.contains("Vulkan Instance Version"));
    }

    #[test]
    fn prepare_driver_uses_adpkg_wrapper_icd() {
        if crate::runners::which("cc").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        paths.ensure_layout().unwrap();
        let lib = paths.drivers_dir().join("purple/lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(
            lib.join("meta.json"),
            br#"{"name":"Purple","driverVersion":"27.0.0","libraryName":"vulkan.purple.so"}"#,
        )
        .unwrap();
        fs::write(lib.join("vulkan.purple.so"), b"ELF").unwrap();

        let prepared = prepare_driver(&paths, "purple").unwrap();
        assert_eq!(
            prepared.icd_path,
            paths.drivers_dir().join("purple/adpkg-icd.json")
        );
        let manifest = fs::read_to_string(&prepared.icd_path).unwrap();
        assert!(manifest.contains("libtdeck_adpkg_icd.so"), "{manifest}");

        let env = prepared.environment(Path::new("/prefix"));
        assert!(env["TDECK_ADPKG_PATH"].ends_with("vulkan.purple.so"));
        assert!(!env.contains_key("GALLIUM_DRIVER"));
        assert_eq!(
            env["VK_ICD_FILENAMES"],
            prepared.icd_path.to_string_lossy()
        );
    }

    #[test]
    fn driver_test_reports_glibc_builds_as_failures() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        // The native fallback only applies to Turnip/KGSL/Zink; a glibc swrast
        // build still reports the plain unloadable message.
        let profile = fake_driver(tmp.path(), "swrast-desktop", "libvulkan_freedreno.so");
        fs::write(
            profile.lib_dir.join("libvulkan_freedreno.so"),
            b"\x7fELF...libc.so.6...",
        )
        .unwrap();

        let report = test_driver_icd_with(&paths, "swrast-desktop", &|_| None).unwrap();
        assert!(!report.ok);
        assert!(!report.vulkaninfo_ok);
        assert!(report
            .message
            .contains("pkg install mesa-vulkan-icd-freedreno"));
    }

    #[test]
    fn glibc_turnip_falls_back_to_native_icd() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let profile = fake_driver(tmp.path(), "turnip-desktop", "libvulkan_freedreno.so");
        fs::write(
            profile.lib_dir.join("libvulkan_freedreno.so"),
            b"\x7fELF...libc.so.6...",
        )
        .unwrap();
        let script = fake_vulkaninfo(
            tmp.path(),
            "vulkaninfo-native",
            "if [ -n \"$VK_ICD_FILENAMES\" ]; then echo unexpected-VK_ICD_FILENAMES; exit 7; fi\n\
             if [ -n \"$VK_DRIVER_FILES\" ]; then echo unexpected-VK_DRIVER_FILES; exit 7; fi\n\
             echo 'deviceName = Turnip Adreno (TM) 735'\n\
             exit 0",
        );

        let report =
            test_driver_icd_with(&paths, "turnip-desktop", &|_| Some(script.clone())).unwrap();
        assert!(report.ok, "{report:?}");
        assert!(report.icd_ok);
        assert!(report.library_ok);
        assert!(report.vulkaninfo_ok);
        assert_eq!(report.exit_code, Some(0));
        assert!(report.message.contains("native Mesa Turnip"), "{report:?}");
        assert!(report.output.contains("Turnip Adreno"), "{report:?}");
    }

    #[test]
    fn glibc_turnip_fallback_reports_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let profile = fake_driver(tmp.path(), "turnip-desktop", "libvulkan_freedreno.so");
        fs::write(
            profile.lib_dir.join("libvulkan_freedreno.so"),
            b"\x7fELF...ld-linux-aarch64.so.1...",
        )
        .unwrap();
        let script = fake_vulkaninfo(
            tmp.path(),
            "vulkaninfo-native-fail",
            "echo 'vulkaninfo: no native ICD'; exit 4",
        );

        let report =
            test_driver_icd_with(&paths, "turnip-desktop", &|_| Some(script.clone())).unwrap();
        assert!(!report.ok, "{report:?}");
        assert!(report.icd_ok);
        assert!(report.library_ok);
        assert!(!report.vulkaninfo_ok);
        assert_eq!(report.exit_code, Some(4));
        assert!(
            report.message.contains("native Mesa Turnip ICD failed"),
            "{report:?}"
        );
    }

    #[test]
    fn driver_test_reports_a_failing_vulkaninfo_exit_code() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        fake_driver(tmp.path(), "turnip", "libvulkan_freedreno.so");
        let script = fake_vulkaninfo(tmp.path(), "vulkaninfo-fail", "exit 3");

        let report =
            test_driver_icd_with(&paths, "turnip", &|_| Some(script.clone())).unwrap();
        assert!(!report.ok);
        assert!(report.icd_ok);
        assert!(report.library_ok);
        assert!(!report.vulkaninfo_ok);
        assert_eq!(report.exit_code, Some(3));
        assert!(report.message.contains("vulkaninfo"));
    }

    #[test]
    fn driver_test_reports_missing_vulkaninfo() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        fake_driver(tmp.path(), "turnip", "libvulkan_freedreno.so");

        let report = test_driver_icd_with(&paths, "turnip", &|_| None).unwrap();
        assert!(!report.ok);
        assert!(report.icd_ok);
        assert!(report.library_ok);
        assert!(!report.vulkaninfo_ok);
        assert_eq!(report.exit_code, None);
        assert!(report.message.contains("vulkaninfo"));
        assert!(report.message.contains("vulkan-tools"));
    }

    #[test]
    fn driver_test_rejects_a_missing_driver() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let err = test_driver_icd_with(&paths, "ghost", &|_| None).unwrap_err();
        assert!(matches!(err, Error::NotFound { kind: "driver", .. }));
    }

    #[test]
    fn driver_test_accepts_the_system_driver() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let script = fake_vulkaninfo(tmp.path(), "vulkaninfo-ok", "exit 0");

        let report =
            test_driver_icd_with(&paths, "system", &|_| Some(script.clone())).unwrap();
        assert!(report.ok, "{report:?}");
        assert!(report.icd_ok);
        assert!(report.library_ok);
        assert!(report.vulkaninfo_ok);
        assert_eq!(report.exit_code, Some(0));
    }
}
