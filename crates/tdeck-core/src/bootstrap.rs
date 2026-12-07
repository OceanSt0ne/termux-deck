//! First-run bootstrap.
//!
//! Every `tdeck` invocation calls [`auto_bootstrap`] so a fresh installation
//! gets the on-disk layout and the default Wine container without requiring an
//! explicit `tdeck init`.

use crate::containers::{create_container, META_FILE};
use crate::error::Result;
use crate::models::WineArch;
use crate::paths::DeckPaths;
use crate::runners::adopt_system_box64;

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
}
