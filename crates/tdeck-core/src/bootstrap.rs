//! First-run bootstrap.
//!
//! Every `tdeck` invocation calls [`auto_bootstrap`] so a fresh installation
//! gets the on-disk layout and the default Wine container without requiring an
//! explicit `tdeck init`.

use std::path::{Path, PathBuf};

use crate::containers::{create_container, META_FILE};
use crate::error::Result;
use crate::models::WineArch;
use crate::paths::{prefix_dir, DeckPaths};
use crate::runners::{adopt_system_box64, find_box64, which};
use crate::system_deps::SystemDepsReport;

/// What [`auto_bootstrap`] actually created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootstrapReport {
    /// The data root did not exist before this call.
    pub created_root: bool,
    /// The `default` container did not exist before this call.
    pub created_container: bool,
}

/// Ensure the whole layout and the default Win64 container exist.
///
/// Idempotent: a second call reports `created_root = false` and
/// `created_container = false`.
pub fn auto_bootstrap(paths: &DeckPaths) -> Result<BootstrapReport> {
    let created_root = !paths.root().is_dir();
    paths.ensure_layout()?;

    // Make an already-installed system Box64 visible to the runner scanner.
    // Adoption is best effort and must never fail bootstrap.
    let _ = adopt_system_box64(paths);

    let container = paths.containers_dir().join("default");
    let exists = container.join("drive_c/windows").is_dir()
        || container.join(META_FILE).is_file();
    let created_container = !exists;
    if created_container {
        create_container(paths, "default", WineArch::Win64)?;
    }

    Ok(BootstrapReport {
        created_root,
        created_container,
    })
}

/// Host-level availability of the Bionic/Termux runner pieces.
///
/// Detected from the apt repositories and `$PATH`, never from a running prefix,
/// so it can answer before anything is launched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemRunnerStatus {
    pub x11_repo: bool,
    pub tur_repo: bool,
    pub wine: bool,
    pub wineserver: bool,
    pub box64: bool,
    /// The X11/XCB/DRM runtime libraries are present in `$PREFIX/lib`.
    pub xcb_runtime: bool,
}

impl SystemRunnerStatus {
    /// System Wine and Box64 are both runnable.
    pub fn ready(&self) -> bool {
        self.wine && self.wineserver && self.box64
    }

    /// Termux command line that installs what is missing, or `None` when ready.
    ///
    /// e.g. `pkg install x11-repo tur-repo && pkg install wine-stable box64`
    pub fn install_hint(&self) -> Option<String> {
        if self.ready() && self.xcb_runtime {
            return None;
        }

        let mut parts = Vec::new();
        let mut repos = Vec::new();
        if !self.x11_repo {
            repos.push("x11-repo");
        }
        if !self.tur_repo {
            repos.push("tur-repo");
        }
        if !repos.is_empty() {
            parts.push(format!("pkg install {}", repos.join(" ")));
        }

        let mut packages = Vec::new();
        if !self.wine || !self.wineserver {
            packages.push("wine-stable");
        }
        if !self.box64 {
            packages.push("box64");
        }
        if !packages.is_empty() {
            parts.push(format!("pkg install {}", packages.join(" ")));
        }

        if !self.xcb_runtime {
            parts.push("pkg install libxcb libx11 libxshmfence libdrm".to_string());
        }

        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" && "))
        }
    }
}

/// Inspect the host X11/XCB/DRM runtime and Vulkan tools.
pub fn system_deps_status() -> SystemDepsReport {
    crate::system_deps::detect()
}

/// Detect host runtime packages and, when `repair` is set, install the missing
/// ones and create the Bionic soname shims.
pub fn ensure_system_deps(paths: &DeckPaths, repair: bool) -> SystemDepsReport {
    let report = crate::system_deps::ensure(repair);
    if repair {
        let _ = crate::system_deps::ensure_runtime_shims(paths);
    }
    report
}

/// Detect the system Wine/Box64 pieces in the live Termux prefix.
///
/// Host packages come from the prefix and `$PATH`; a Box64 installed from the
/// Remote Hub into `runners/box64*` counts as present too.
pub fn system_runner_status(paths: &DeckPaths) -> SystemRunnerStatus {
    let status = system_runner_status_in(&prefix_dir(), &|program| which(program));
    let status = with_system_wine_candidates(status, &crate::runners::system_wine_candidates());
    with_hub_box64(status, paths)
}

/// Let a system prefix Wine that ships `wineserver` satisfy both requirements.
fn with_system_wine_candidates(
    mut status: SystemRunnerStatus,
    candidates: &[crate::runners::SystemWine],
) -> SystemRunnerStatus {
    if candidates
        .iter()
        .any(|candidate| candidate.wineserver.is_some())
    {
        status.wine = true;
        status.wineserver = true;
    }
    status
}

/// Let a Hub Box64 under `runners/box64*` satisfy the Box64 requirement.
fn with_hub_box64(mut status: SystemRunnerStatus, paths: &DeckPaths) -> SystemRunnerStatus {
    status.box64 = status.box64 || find_box64(paths).is_some();
    status
}

/// Testable [`system_runner_status`]: an explicit prefix and executable lookup.
pub fn system_runner_status_in(
    prefix: &Path,
    lookup: &dyn Fn(&str) -> Option<PathBuf>,
) -> SystemRunnerStatus {
    let sources = prefix.join("etc/apt/sources.list.d");
    SystemRunnerStatus {
        x11_repo: sources.join("x11.list").is_file(),
        tur_repo: sources.join("tur.list").is_file(),
        wine: lookup("wine").is_some(),
        wineserver: lookup("wineserver").is_some(),
        box64: lookup("box64").is_some(),
        xcb_runtime: x11_runtime_present(&prefix.join("lib")),
    }
}

/// The X11/XCB/DRM libraries Wine and Bionic Mesa need are installed.
fn x11_runtime_present(prefix_lib: &Path) -> bool {
    ["libxcb.so", "libX11.so", "libxshmfence.so", "libdrm.so"]
        .iter()
        .all(|name| prefix_lib.join(name).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_root_gets_layout_and_default_container() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));

        let report = auto_bootstrap(&paths).unwrap();
        assert!(report.created_root);
        assert!(report.created_container);
        assert!(paths.cache_dir().is_dir());
        assert!(paths.containers_dir().join("default").join(META_FILE).is_file());
        assert!(paths
            .containers_dir()
            .join("default/drive_c/windows/system32")
            .is_dir());
    }

    #[test]
    fn second_call_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        auto_bootstrap(&paths).unwrap();

        let report = auto_bootstrap(&paths).unwrap();
        assert!(!report.created_root);
        assert!(!report.created_container);
    }

    #[test]
    fn existing_root_still_creates_missing_default() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        paths.ensure_layout().unwrap();

        let report = auto_bootstrap(&paths).unwrap();
        assert!(!report.created_root);
        assert!(report.created_container);
    }

    #[test]
    fn system_runner_status_reports_repos_and_missing_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();
        let sources = prefix.join("etc/apt/sources.list.d");
        std::fs::create_dir_all(&sources).unwrap();
        std::fs::write(sources.join("x11.list"), b"deb ...\n").unwrap();

        let lookup = |name: &str| match name {
            "wine" => Some(PathBuf::from("/usr/bin/wine")),
            "box64" => Some(PathBuf::from("/usr/bin/box64")),
            _ => None,
        };
        let status = system_runner_status_in(prefix, &lookup);
        assert!(status.x11_repo);
        assert!(!status.tur_repo);
        assert!(status.wine);
        assert!(!status.wineserver);
        assert!(status.box64);
        assert!(!status.ready());

        let hint = status.install_hint().expect("missing pieces need a hint");
        assert!(hint.contains("tur-repo"));
        assert!(!hint.contains("x11-repo"));
        assert!(hint.contains("wine-stable"));
        assert!(!hint.contains("box64"));
    }

    #[test]
    fn system_runner_status_ready_has_no_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();
        let sources = prefix.join("etc/apt/sources.list.d");
        std::fs::create_dir_all(&sources).unwrap();
        std::fs::write(sources.join("x11.list"), b"").unwrap();
        std::fs::write(sources.join("tur.list"), b"").unwrap();
        let lib = prefix.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        for name in ["libxcb.so", "libX11.so", "libxshmfence.so", "libdrm.so"] {
            std::fs::write(lib.join(name), b"ELF").unwrap();
        }

        let lookup = |name: &str| match name {
            "wine" | "wineserver" | "box64" => Some(PathBuf::from(format!("/usr/bin/{name}"))),
            _ => None,
        };
        let status = system_runner_status_in(prefix, &lookup);
        assert_eq!(
            status,
            SystemRunnerStatus {
                x11_repo: true,
                tur_repo: true,
                wine: true,
                wineserver: true,
                box64: true,
                xcb_runtime: true,
            }
        );
        assert!(status.ready());
        assert_eq!(status.install_hint(), None);
    }

    #[test]
    fn hub_box64_satisfies_the_box64_requirement() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let bin = paths.runners_dir().join("box64-v0.4.5/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("box64"), b"#!/bin/sh\n").unwrap();

        // A complete X11 runtime keeps the hint about the missing runner only.
        let lib = tmp.path().join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        for name in ["libxcb.so", "libX11.so", "libxshmfence.so", "libdrm.so"] {
            std::fs::write(lib.join(name), b"ELF").unwrap();
        }

        let lookup = |name: &str| match name {
            "wine" | "wineserver" => Some(PathBuf::from(format!("/usr/bin/{name}"))),
            _ => None,
        };
        let host = system_runner_status_in(tmp.path(), &lookup);
        assert!(!host.box64);
        assert!(!host.ready());

        let status = with_hub_box64(host, &paths);
        assert!(status.box64);
        assert!(status.ready());
        assert_eq!(status.install_hint(), None);

        let no_wine = system_runner_status_in(tmp.path(), &|_| None);
        let no_wine = with_hub_box64(no_wine, &paths);
        assert!(no_wine.box64);
        assert!(!no_wine.ready());
    }

    #[test]
    fn system_runner_status_empty_prefix_lists_the_full_install() {
        let tmp = tempfile::tempdir().unwrap();
        let status = system_runner_status_in(tmp.path(), &|_| None);
        assert!(!status.ready());
        assert_eq!(
            status.install_hint().as_deref(),
            Some(
                "pkg install x11-repo tur-repo && pkg install wine-stable box64 \
                 && pkg install libxcb libx11 libxshmfence libdrm"
            )
        );
    }

    #[test]
    fn missing_x11_runtime_appends_its_own_install_command() {
        let status = SystemRunnerStatus {
            x11_repo: true,
            tur_repo: true,
            wine: true,
            wineserver: true,
            box64: true,
            xcb_runtime: false,
        };
        assert!(status.ready());
        assert_eq!(
            status.install_hint().as_deref(),
            Some("pkg install libxcb libx11 libxshmfence libdrm")
        );
    }

    #[test]
    fn system_wine_candidates_satisfy_the_wine_requirement() {
        let status = SystemRunnerStatus {
            wine: false,
            wineserver: false,
            box64: true,
            ..SystemRunnerStatus::default()
        };
        let candidates = [crate::runners::SystemWine {
            name: "system-wine".to_string(),
            label: "system wine".to_string(),
            wine: PathBuf::from("/usr/bin/wine"),
            wineserver: Some(PathBuf::from("/usr/bin/wineserver")),
        }];
        let status = with_system_wine_candidates(status, &candidates);
        assert!(status.wine);
        assert!(status.wineserver);
        assert!(status.ready());

        // A candidate without a wineserver cannot satisfy both requirements.
        let mut status = SystemRunnerStatus::default();
        let candidates = [crate::runners::SystemWine {
            name: "system-wine".to_string(),
            label: "system wine".to_string(),
            wine: PathBuf::from("/usr/bin/wine"),
            wineserver: None,
        }];
        status = with_system_wine_candidates(status, &candidates);
        assert!(!status.wine);
        assert!(!status.wineserver);
    }
}
