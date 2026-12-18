//! Termux host runtime dependencies (X11/XCB/DRM libraries and Bionic soname shims).
//!
//! The public signatures in this module are a contract shared with the CLI
//! (`tdeck doctor`) and the driver runtime; keep them stable.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::paths::{prefix_dir, DeckPaths};

/// One host runtime dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemDependency {
    /// Human readable name (for example `libxcb-dri3`).
    pub name: String,
    pub ok: bool,
    /// Where it was found, or why it is missing.
    pub detail: String,
}

/// Result of inspecting the Termux host runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemDepsReport {
    pub deps: Vec<SystemDependency>,
    /// Apt package names that are needed but not installed/available.
    pub missing_packages: Vec<String>,
    /// Packages installed by a repair run.
    pub installed: Vec<String>,
}

impl SystemDepsReport {
    /// Every checked dependency is present.
    pub fn all_ok(&self) -> bool {
        self.deps.iter().all(|dep| dep.ok)
    }

    /// `(label, value)` lines for `tdeck doctor`.
    pub fn lines(&self) -> Vec<(String, String)> {
        self.deps
            .iter()
            .map(|dep| {
                let value = if dep.ok {
                    format!("ok {}", dep.detail)
                } else {
                    format!("MISSING {}", dep.detail)
                };
                (dep.name.clone(), value.trim_end().to_string())
            })
            .collect()
    }
}

/// Libraries checked under `$PREFIX/lib` and the apt packages that provide them.
const LIB_DEPS: &[(&str, &[&str])] = &[
    ("libxcb-dri3.so", &["libxcb"]),
    ("libxcb.so", &["libxcb"]),
    ("libX11.so", &["libx11"]),
    ("libX11-xcb.so", &["libx11"]),
    ("libxshmfence.so", &["libxshmfence"]),
    ("libdrm.so", &["libdrm"]),
    (
        "libvulkan.so.1",
        &["vulkan-loader-generic", "mesa-vulkan-icd-freedreno"],
    ),
    (
        "libvulkan_freedreno.so",
        &["vulkan-loader-generic", "mesa-vulkan-icd-freedreno"],
    ),
];

/// Host tools checked on `$PATH`: label, candidate binaries, apt packages.
const TOOL_DEPS: &[(&str, &[&str], &[&str])] = &[
    ("vulkaninfo", &["vulkaninfo"], &["vulkan-tools"]),
    (
        "termux-x11",
        &["termux-x11-extra", "termux-x11"],
        &["termux-x11-nightly", "termux-x11-extra"],
    ),
];

/// Versioned sonames Bionic Mesa `dlopen`s that Termux ships unversioned.
///
/// This mirrors the alias table in `drivers.rs`; `libstdc++.so.6` is omitted
/// because Termux does not provide a compatible libstdc++.
const BIONIC_ALIASES: &[(&str, &str)] = &[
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
    ("libdrm.so.2", "libdrm.so"),
    ("libexpat.so.1", "libexpat.so"),
    ("libgcc_s.so.1", "libgcc_s.so"),
    ("libz.so.1", "libz.so"),
    ("libzstd.so.1", "libzstd.so"),
    ("libfreetype.so.6", "libfreetype.so"),
    ("libandroid-sysvshm.so", "libandroid-shmem.so"),
    ("libX11.so.6", "libX11.so"),
    ("libXext.so.6", "libXext.so"),
];

fn push_missing(missing: &mut Vec<String>, packages: &[&str]) {
    for package in packages {
        if !missing.iter().any(|existing| existing == package) {
            missing.push((*package).to_string());
        }
    }
}

/// Inspect `prefix_lib` and resolve tools through `lookup`.
fn detect_in(prefix_lib: &Path, lookup: &dyn Fn(&str) -> Option<PathBuf>) -> SystemDepsReport {
    let mut report = SystemDepsReport::default();

    for &(library, packages) in LIB_DEPS {
        let path = prefix_lib.join(library);
        if path.is_file() {
            report.deps.push(SystemDependency {
                name: library.to_string(),
                ok: true,
                detail: path.display().to_string(),
            });
        } else {
            push_missing(&mut report.missing_packages, packages);
            report.deps.push(SystemDependency {
                name: library.to_string(),
                ok: false,
                detail: format!("install {}", packages.join(" ")),
            });
        }
    }

    for &(name, candidates, packages) in TOOL_DEPS {
        match candidates.iter().find_map(|candidate| lookup(candidate)) {
            Some(path) => report.deps.push(SystemDependency {
                name: name.to_string(),
                ok: true,
                detail: path.display().to_string(),
            }),
            None => {
                push_missing(&mut report.missing_packages, packages);
                report.deps.push(SystemDependency {
                    name: name.to_string(),
                    ok: false,
                    detail: format!("install {}", packages.join(" ")),
                });
            }
        }
    }

    report
}

/// Inspect the live Termux prefix without changing anything.
pub fn detect() -> SystemDepsReport {
    detect_in(&prefix_dir().join("lib"), &|program| {
        crate::runners::which(program)
    })
}

/// Inspect the host and, when `repair` is set, install missing packages with `pkg`.
pub fn ensure(repair: bool) -> SystemDepsReport {
    let report = detect();
    if !repair || report.missing_packages.is_empty() {
        return report;
    }
    let installed = install_packages(&report.missing_packages);
    let mut refreshed = detect();
    refreshed.installed = installed;
    refreshed
}

/// `(label, value)` lines for `tdeck doctor`.
pub fn report_lines() -> Vec<(String, String)> {
    detect().lines()
}

/// Deck-private directory for Bionic soname shims and AdrenoTools wrappers.
pub fn runtime_lib_dir(paths: &DeckPaths) -> PathBuf {
    paths.root().join("runtime").join("lib")
}

/// Library directories a driver process should use, in priority order.
pub fn driver_search_paths(paths: &DeckPaths) -> Vec<PathBuf> {
    vec![runtime_lib_dir(paths)]
}

/// Install the versioned-soname aliases drivers expect into the runtime dir.
pub fn ensure_runtime_shims(paths: &DeckPaths) -> Vec<PathBuf> {
    ensure_runtime_shims_in(&prefix_dir().join("lib"), &runtime_lib_dir(paths))
}

/// Resolve the host library `base` for a soname alias.
///
/// Prefers the unversioned name Termux ships; if it is absent (or not an ELF
/// file), falls back to the latest matching `base.*` ELF library in the same
/// directory so distros that only ship a versioned file still get an alias.
fn resolve_alias_target(prefix_lib: &Path, base: &str) -> Option<PathBuf> {
    let direct = prefix_lib.join(base);
    if is_elf_file(&direct) {
        return Some(direct);
    }
    let prefix = format!("{base}.");
    let mut matches: Vec<PathBuf> = fs::read_dir(prefix_lib)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
                && is_elf_file(path)
        })
        .collect();
    matches.sort();
    matches.pop()
}

/// [`ensure_runtime_shims`] with explicit source and destination directories.
fn ensure_runtime_shims_in(prefix_lib: &Path, runtime_lib: &Path) -> Vec<PathBuf> {
    let _ = fs::create_dir_all(runtime_lib);
    let mut created = Vec::new();
    for &(soname, base) in BIONIC_ALIASES {
        let link = runtime_lib.join(soname);
        if link.symlink_metadata().is_ok() {
            continue;
        }
        let Some(host) = resolve_alias_target(prefix_lib, base) else {
            continue;
        };
        if crate::util::ensure_symlink(&host, &link).is_ok() {
            created.push(link);
        }
    }
    created
}

/// Does `path` start with the ELF magic number?
fn is_elf_file(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).is_ok() && &magic == b"\x7fELF"
}

/// Arguments passed to `pkg`/`apt` for a non-interactive install.
fn install_arguments(packages: &[String]) -> Vec<String> {
    let mut args = vec!["install".to_string(), "-y".to_string()];
    args.extend(packages.iter().cloned());
    args
}

/// Run one installer. Returns whether it exited successfully; never panics.
fn install_packages_with(program: &str, packages: &[String]) -> bool {
    if packages.is_empty() {
        return true;
    }
    let mut command = Command::new(program);
    command
        .args(install_arguments(packages))
        .stdin(Stdio::null())
        .env("DEBIAN_FRONTEND", "noninteractive");
    for key in ["PATH", "HOME", "PREFIX", "TMPDIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    match command.output() {
        Ok(output) => output.status.success(),
        Err(_) => false,
    }
}

/// Install `packages` with `pkg`, falling back to `apt`.
fn install_packages(packages: &[String]) -> Vec<String> {
    if packages.is_empty() {
        return Vec::new();
    }
    if install_packages_with("pkg", packages) || install_packages_with("apt", packages) {
        packages.to_vec()
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn prefix_lib_with(names: &[&str]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        fs::create_dir_all(&lib).unwrap();
        for name in names {
            fs::write(lib.join(name), b"\x7fELF\x02\x01\x01").unwrap();
        }
        tmp
    }

    #[test]
    fn detect_reports_present_and_missing_entries() {
        let tmp = prefix_lib_with(&[
            "libxcb.so",
            "libX11.so",
            "libX11-xcb.so",
            "libxshmfence.so",
            "libdrm.so",
            "libvulkan.so.1",
            "libvulkan_freedreno.so",
        ]);
        let lib = tmp.path().join("lib");
        let lookup = |name: &str| match name {
            "vulkaninfo" => Some(PathBuf::from("/usr/bin/vulkaninfo")),
            _ => None,
        };

        let report = detect_in(&lib, &lookup);
        assert!(!report.all_ok());
        assert_eq!(
            report.missing_packages,
            vec![
                "libxcb".to_string(),
                "termux-x11-nightly".to_string(),
                "termux-x11-extra".to_string(),
            ]
        );

        let dri3 = report
            .deps
            .iter()
            .find(|dep| dep.name == "libxcb-dri3.so")
            .expect("libxcb-dri3 checked");
        assert!(!dri3.ok);
        assert_eq!(dri3.detail, "install libxcb");
        let lines = report.lines();
        assert!(lines
            .iter()
            .any(|(label, value)| label == "libxcb-dri3.so" && value.starts_with("MISSING ")));
        assert!(lines
            .iter()
            .any(|(label, value)| label == "vulkaninfo" && value.starts_with("ok ")));
    }

    #[test]
    fn detect_in_is_all_ok_when_everything_exists() {
        let tmp = prefix_lib_with(&[
            "libxcb-dri3.so",
            "libxcb.so",
            "libX11.so",
            "libX11-xcb.so",
            "libxshmfence.so",
            "libdrm.so",
            "libvulkan.so.1",
            "libvulkan_freedreno.so",
        ]);
        let lib = tmp.path().join("lib");
        let lookup = |name: &str| Some(PathBuf::from(format!("/usr/bin/{name}")));

        let report = detect_in(&lib, &lookup);
        assert!(report.all_ok(), "deps: {:?}", report.deps);
        assert!(report.missing_packages.is_empty());
        assert!(report.installed.is_empty());
    }

    #[test]
    fn missing_packages_are_deduplicated_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        fs::create_dir_all(&lib).unwrap();
        let report = detect_in(&lib, &|_| None);
        let mut seen = Vec::new();
        for package in &report.missing_packages {
            assert!(!seen.contains(package), "duplicate {package}");
            seen.push(package.clone());
        }
        assert_eq!(
            report.missing_packages,
            vec![
                "libxcb".to_string(),
                "libx11".to_string(),
                "libxshmfence".to_string(),
                "libdrm".to_string(),
                "vulkan-loader-generic".to_string(),
                "mesa-vulkan-icd-freedreno".to_string(),
                "vulkan-tools".to_string(),
                "termux-x11-nightly".to_string(),
                "termux-x11-extra".to_string(),
            ]
        );
    }

    #[test]
    fn runtime_shims_link_versioned_sonames_to_prefix_lib() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix_lib = tmp.path().join("prefix/lib");
        let runtime_lib = tmp.path().join("runtime/lib");
        fs::create_dir_all(&prefix_lib).unwrap();
        for name in ["libxcb-dri3.so", "libxcb.so", "libdrm.so", "libstdc++.so"] {
            fs::write(prefix_lib.join(name), b"\x7fELF\x02\x01\x01").unwrap();
        }
        fs::write(prefix_lib.join("libz.so"), b"not an elf").unwrap();

        let created = ensure_runtime_shims_in(&prefix_lib, &runtime_lib);
        assert!(runtime_lib.is_dir());
        assert_eq!(created.len(), 3);
        assert_eq!(
            fs::read_link(runtime_lib.join("libxcb-dri3.so.0")).unwrap(),
            prefix_lib.join("libxcb-dri3.so")
        );
        assert_eq!(
            fs::read_link(runtime_lib.join("libxcb.so.1")).unwrap(),
            prefix_lib.join("libxcb.so")
        );
        assert_eq!(
            fs::read_link(runtime_lib.join("libdrm.so.2")).unwrap(),
            prefix_lib.join("libdrm.so")
        );
        // Termux has no libstdc++; a non-ELF host file gets no shim.
        assert!(runtime_lib
            .join("libstdc++.so.6")
            .symlink_metadata()
            .is_err());
        assert!(runtime_lib.join("libz.so.1").symlink_metadata().is_err());

        // A second run is idempotent and reports no new links.
        assert!(ensure_runtime_shims_in(&prefix_lib, &runtime_lib).is_empty());
    }

    #[test]
    fn runtime_shims_keep_existing_links() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix_lib = tmp.path().join("prefix/lib");
        let runtime_lib = tmp.path().join("runtime/lib");
        fs::create_dir_all(&prefix_lib).unwrap();
        fs::create_dir_all(&runtime_lib).unwrap();
        fs::write(prefix_lib.join("libxcb.so"), b"\x7fELF\x02\x01\x01").unwrap();
        let existing = tmp.path().join("existing.so.1");
        fs::write(&existing, b"\x7fELF").unwrap();
        symlink(&existing, runtime_lib.join("libxcb.so.1")).unwrap();

        let created = ensure_runtime_shims_in(&prefix_lib, &runtime_lib);
        assert!(created.is_empty());
        assert_eq!(
            fs::read_link(runtime_lib.join("libxcb.so.1")).unwrap(),
            existing
        );
    }

    #[test]
    fn runtime_shims_alias_freetype_for_wine() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix_lib = tmp.path().join("prefix/lib");
        let runtime_lib = tmp.path().join("runtime/lib");
        fs::create_dir_all(&prefix_lib).unwrap();
        fs::write(prefix_lib.join("libfreetype.so"), b"\x7fELF\x02\x01\x01").unwrap();

        let created = ensure_runtime_shims_in(&prefix_lib, &runtime_lib);
        assert_eq!(created.len(), 1);
        assert_eq!(
            fs::read_link(runtime_lib.join("libfreetype.so.6")).unwrap(),
            prefix_lib.join("libfreetype.so")
        );
    }

    #[test]
    fn runtime_shims_alias_x11_and_sysvshm_for_winex11() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix_lib = tmp.path().join("prefix/lib");
        let runtime_lib = tmp.path().join("runtime/lib");
        fs::create_dir_all(&prefix_lib).unwrap();
        for name in ["libX11.so", "libXext.so", "libandroid-shmem.so", "libfreetype.so"] {
            fs::write(prefix_lib.join(name), b"\x7fELF\x02\x01\x01").unwrap();
        }

        let created = ensure_runtime_shims_in(&prefix_lib, &runtime_lib);
        assert_eq!(created.len(), 4);
        assert_eq!(
            fs::read_link(runtime_lib.join("libandroid-sysvshm.so")).unwrap(),
            prefix_lib.join("libandroid-shmem.so")
        );
        assert_eq!(
            fs::read_link(runtime_lib.join("libX11.so.6")).unwrap(),
            prefix_lib.join("libX11.so")
        );
        assert_eq!(
            fs::read_link(runtime_lib.join("libXext.so.6")).unwrap(),
            prefix_lib.join("libXext.so")
        );
        assert_eq!(
            fs::read_link(runtime_lib.join("libfreetype.so.6")).unwrap(),
            prefix_lib.join("libfreetype.so")
        );
    }

    #[test]
    fn runtime_shims_fall_back_to_a_versioned_library_for_missing_base() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix_lib = tmp.path().join("prefix/lib");
        let runtime_lib = tmp.path().join("runtime/lib");
        fs::create_dir_all(&prefix_lib).unwrap();
        fs::write(
            prefix_lib.join("libfreetype.so.6.20.1"),
            b"\x7fELF\x02\x01\x01",
        )
        .unwrap();
        fs::write(
            prefix_lib.join("libfreetype.so.6.19.0"),
            b"\x7fELF\x02\x01\x01",
        )
        .unwrap();

        let created = ensure_runtime_shims_in(&prefix_lib, &runtime_lib);
        assert_eq!(created.len(), 1);
        assert_eq!(
            fs::read_link(runtime_lib.join("libfreetype.so.6")).unwrap(),
            prefix_lib.join("libfreetype.so.6.20.1")
        );
    }

    #[test]
    fn driver_search_paths_contains_the_runtime_lib_dir() {
        let paths = DeckPaths::new("/tmp/deck");
        assert_eq!(
            driver_search_paths(&paths),
            vec![PathBuf::from("/tmp/deck/runtime/lib")]
        );
        assert_eq!(runtime_lib_dir(&paths), paths.root().join("runtime/lib"));
    }

    #[test]
    fn install_arguments_are_noninteractive() {
        let packages = vec!["libxcb".to_string(), "libx11".to_string()];
        assert_eq!(
            install_arguments(&packages),
            vec![
                "install".to_string(),
                "-y".to_string(),
                "libxcb".to_string(),
                "libx11".to_string(),
            ]
        );
    }

    #[test]
    fn install_packages_with_a_missing_program_fails_without_panicking() {
        let packages = vec!["libxcb".to_string()];
        assert!(!install_packages_with(
            "__tdeck_missing_installer__",
            &packages
        ));
    }
}
