//! Remote Hub: a small catalogue of well-known GitHub projects that ship
//! drivers, Wine runners and DXVK / VKD3D-Proton builds.
//!
//! The catalogue lives in `hub.toml`. Downloading resolves a release asset,
//! fetches it with `curl`, then reuses the discovery helpers to extract and
//! import it. Tests never touch the network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::discover::{
    extract_archive, first_component, install_component, is_archive_name, sanitize_name,
    ComponentKind,
};
use crate::error::{Error, Result};
use crate::paths::DeckPaths;
use crate::runners::which;
use crate::util::atomic_write;

/// File name of the hub catalogue inside the data root.
pub const HUB_FILE: &str = "hub.toml";

/// Component categories offered by the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HubKind {
    Driver,
    Runner,
    Dxvk,
}

impl HubKind {
    fn component(self) -> ComponentKind {
        match self {
            Self::Driver => ComponentKind::Driver,
            Self::Runner => ComponentKind::Runner,
            Self::Dxvk => ComponentKind::Dxvk,
        }
    }
}

/// One downloadable component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubSource {
    pub name: String,
    pub kind: HubKind,
    /// GitHub repository (`owner/repo`), resolved through the releases API.
    #[serde(default)]
    pub repo: Option<String>,
    /// Direct archive URL, used instead of `repo`.
    #[serde(default)]
    pub url: Option<String>,
    /// Optional asset name filter, e.g. `aarch64`.
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// The whole `hub.toml` file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubConfig {
    #[serde(default)]
    pub sources: Vec<HubSource>,
}

/// A component that was downloaded and installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledComponent {
    pub kind: HubKind,
    pub name: String,
    pub path: PathBuf,
}

/// Path of the hub catalogue.
pub fn hub_path(paths: &DeckPaths) -> PathBuf {
    paths.root().join(HUB_FILE)
}

/// Catalogue shipped with TermuxDeck (aarch64 Android focus).
pub fn builtin_sources() -> Vec<HubSource> {
    vec![
        HubSource {
            name: "Turnip".to_string(),
            kind: HubKind::Driver,
            repo: Some("K11MCH1/AdrenoToolsDrivers".to_string()),
            url: None,
            asset: None,
            description: Some("Turnip / Mesa Vulkan driver for Adreno GPUs".to_string()),
        },
        HubSource {
            name: "DXVK".to_string(),
            kind: HubKind::Dxvk,
            repo: Some("doitsujin/dxvk".to_string()),
            url: None,
            asset: None,
            description: Some("Direct3D 9/10/11 to Vulkan translation".to_string()),
        },
        HubSource {
            name: "VKD3D-Proton".to_string(),
            kind: HubKind::Dxvk,
            repo: Some("HansKristian-Work/vkd3d-proton".to_string()),
            url: None,
            asset: None,
            description: Some("Direct3D 12 to Vulkan translation".to_string()),
        },
        HubSource {
            name: "Box64".to_string(),
            kind: HubKind::Runner,
            repo: Some("ptitSeb/box64".to_string()),
            url: None,
            asset: None,
            description: Some("x86_64 emulator for ARM64".to_string()),
        },
        HubSource {
            name: "Wine-GE".to_string(),
            kind: HubKind::Runner,
            repo: Some("GloriousEggroll/wine-ge-custom".to_string()),
            url: None,
            asset: None,
            description: Some("Wine-GE Proton build".to_string()),
        },
        HubSource {
            name: "Hangover".to_string(),
            kind: HubKind::Runner,
            repo: Some("AndreRH/hangover".to_string()),
            url: None,
            asset: None,
            description: Some("Wine for ARM64 with WoW64".to_string()),
        },
    ]
}

/// Read `hub.toml` when present, otherwise return the built-in catalogue.
pub fn load_hub(paths: &DeckPaths) -> HubConfig {
    let path = hub_path(paths);
    match fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).unwrap_or(HubConfig {
            sources: builtin_sources(),
        }),
        Err(_) => HubConfig {
            sources: builtin_sources(),
        },
    }
}

/// Write the catalogue atomically.
pub fn save_hub(paths: &DeckPaths, config: &HubConfig) -> Result<PathBuf> {
    paths.ensure_layout()?;
    let path = hub_path(paths);
    let text = toml::to_string_pretty(config).map_err(|source| Error::TomlSer {
        path: path.clone(),
        source,
    })?;
    atomic_write(&path, text)?;
    Ok(path)
}

/// Hub operations bound to a data root and its cache directory.
pub struct HubClient {
    paths: DeckPaths,
    cache: PathBuf,
}

impl HubClient {
    pub fn new(paths: &DeckPaths) -> Self {
        Self {
            paths: paths.clone(),
            cache: paths.cache_dir(),
        }
    }

    pub fn paths(&self) -> &DeckPaths {
        &self.paths
    }

    pub fn cache(&self) -> &Path {
        &self.cache
    }

    pub fn download_source(
        &self,
        source: &HubSource,
        log: &mut dyn FnMut(&str),
    ) -> Result<InstalledComponent> {
        download_source(&self.paths, source, log)
    }

    pub fn download_url(
        &self,
        url: &str,
        name_hint: Option<&str>,
        kind_hint: Option<HubKind>,
        log: &mut dyn FnMut(&str),
    ) -> Result<InstalledComponent> {
        download_url(&self.paths, url, name_hint, kind_hint, log)
    }
}

/// Resolve and install one catalogue entry.
pub fn download_source(
    paths: &DeckPaths,
    source: &HubSource,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    if let Some(url) = &source.url {
        return download_url(paths, url, Some(&source.name), Some(source.kind), log);
    }

    let repo = source.repo.as_deref().ok_or_else(|| {
        Error::Hub(format!(
            "hub source '{}' has neither a repo nor a url",
            source.name
        ))
    })?;
    let release = fetch_release_json(repo, log)?;
    let (tag, url, asset) = select_asset(&release, source.asset.as_deref(), source.kind)?;
    log(&format!("selected {asset} ({tag})"));
    download_url(paths, &url, Some(&source.name), Some(source.kind), log)
}

/// Download a direct archive URL, extract it and install the first component.
pub fn download_url(
    paths: &DeckPaths,
    url: &str,
    name_hint: Option<&str>,
    kind_hint: Option<HubKind>,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    paths.ensure_layout()?;
    let file_name = url_file_name(url);
    let archive_suffix = archive_suffix(&file_name).ok_or_else(|| {
        Error::Hub(format!(
            "download URL does not point at a supported archive: {file_name}"
        ))
    })?;

    let stem = Path::new(&file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let download_name = sanitize_name(name_hint.unwrap_or(stem));
    let download_path = paths.cache_dir().join(format!(
        "download-{}-{}{}",
        download_name,
        std::process::id(),
        archive_suffix
    ));
    let _ = fs::remove_file(&download_path);

    log(&format!("downloading {url}"));
    curl_download(url, &download_path)?;
    log(&format!("downloaded {}", download_path.display()));

    let extract_dir = paths.cache_dir().join(format!(
        "extract-{}-{}",
        download_name,
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&extract_dir);

    let result = (|| {
        extract_archive(&download_path, &extract_dir)?;
        let (found_kind, component_source, default_name) =
            first_component(&extract_dir).ok_or_else(|| {
                Error::Hub(format!("no driver, runner or DXVK found in {url}"))
            })?;
        let kind = kind_hint.map(HubKind::component).unwrap_or(found_kind);
        let name = name_hint
            .map(sanitize_name)
            .unwrap_or_else(|| sanitize_name(&default_name));
        log(&format!("installing {} '{}'", hub_kind_label(kind), name));
        let path = install_component(paths, kind, &component_source, &name, true)?;
        Ok(InstalledComponent {
            kind: hub_kind_of(kind),
            name,
            path,
        })
    })();

    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_file(&download_path);
    result
}

/// Pick the best asset from a GitHub `/releases/latest` JSON payload.
///
/// Returns `(tag, browser_download_url, asset_name)`.
pub fn select_asset(
    release_json: &str,
    asset_filter: Option<&str>,
    kind: HubKind,
) -> Result<(String, String, String)> {
    let value: serde_json::Value = serde_json::from_str(release_json)
        .map_err(|e| Error::Hub(format!("invalid GitHub release JSON: {e}")))?;
    let tag = value
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::Hub("release JSON has no tag_name".to_string()))?
        .to_string();
    let assets = value
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| Error::Hub("release JSON has no assets".to_string()))?;

    let filter = asset_filter.map(|f| f.to_ascii_lowercase());
    let mut best: Option<(i32, String, String, String)> = None;
    for asset in assets {
        let name = match asset.get("name").and_then(|v| v.as_str()) {
            Some(name) => name,
            None => continue,
        };
        let url = match asset.get("browser_download_url").and_then(|v| v.as_str()) {
            Some(url) => url,
            None => continue,
        };
        let lower = name.to_ascii_lowercase();
        if let Some(filter) = &filter {
            if !lower.contains(filter.as_str()) {
                continue;
            }
        }
        let score = asset_score(&lower, kind);
        let candidate = (score, tag.clone(), url.to_string(), name.to_string());
        best = match best {
            Some((best_score, _, _, _)) if best_score >= score => best,
            _ => Some(candidate),
        };
    }

    best.map(|(_, tag, url, name)| (tag, url, name))
        .ok_or_else(|| {
            Error::Hub(match asset_filter {
                Some(filter) => format!("no release asset matching '{filter}'"),
                None => "no release asset for this component".to_string(),
            })
        })
}

fn asset_score(name: &str, kind: HubKind) -> i32 {
    let mut score = 0;
    if is_archive_name(name) {
        score += 10;
    }
    let keyword = match kind {
        HubKind::Driver => ["turnip", "freedreno", "adreno", "mesa"]
            .iter()
            .any(|k| name.contains(k)),
        HubKind::Dxvk => ["dxvk", "vkd3d"].iter().any(|k| name.contains(k)),
        HubKind::Runner => ["wine", "proton", "box64", "fex"]
            .iter()
            .any(|k| name.contains(k)),
    };
    if keyword {
        score += 20;
    }
    if ["android", "aarch64", "arm64"]
        .iter()
        .any(|k| name.contains(k))
    {
        score += 15;
    }
    if name.contains("linux") {
        score += 5;
    }
    score
}

fn fetch_release_json(repo: &str, log: &mut dyn FnMut(&str)) -> Result<String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    log(&format!("querying {url}"));
    if which("curl").is_none() {
        return Err(Error::Hub("curl not found on PATH".to_string()));
    }
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: tdeck",
            &url,
        ])
        .output()
        .map_err(|e| Error::Hub(format!("failed to run curl: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Hub(format!(
            "GitHub release lookup failed for {repo}: {}",
            stderr.trim()
        )));
    }
    String::from_utf8(output.stdout)
        .map_err(|e| Error::Hub(format!("GitHub release response is not UTF-8: {e}")))
}

fn curl_download(url: &str, target: &Path) -> Result<()> {
    if which("curl").is_none() {
        return Err(Error::Hub("curl not found on PATH".to_string()));
    }
    let output = Command::new("curl")
        .args(["-fsSL", "-o"])
        .arg(target)
        .arg(url)
        .output()
        .map_err(|e| Error::Hub(format!("failed to run curl: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Hub(format!(
            "download failed for {url}: {}",
            stderr.trim()
        )));
    }
    Ok(())
}

fn url_file_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download")
        .to_string()
}

fn archive_suffix(file_name: &str) -> Option<&'static str> {
    let lower = file_name.to_ascii_lowercase();
    [".tar.zst", ".tzst", ".tar.xz", ".txz", ".tar.gz", ".tgz", ".zip", ".deb"]
        .iter()
        .copied()
        .find(|suffix| lower.ends_with(suffix))
}

fn hub_kind_label(kind: ComponentKind) -> &'static str {
    kind.as_str()
}

fn hub_kind_of(kind: ComponentKind) -> HubKind {
    match kind {
        ComponentKind::Driver => HubKind::Driver,
        ComponentKind::Runner => HubKind::Runner,
        ComponentKind::Dxvk => HubKind::Dxvk,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::DeckPaths;

    const RELEASE: &str = r#"
    {
      "tag_name": "v25.0",
      "assets": [
        {"name": "checksums.txt", "browser_download_url": "https://example.test/checksums.txt"},
        {"name": "turnip-driver-android-aarch64.zip", "browser_download_url": "https://example.test/turnip.zip"},
        {"name": "dxvk-2.5.1.tar.gz", "browser_download_url": "https://example.test/dxvk.tar.gz"}
      ]
    }
    "#;

    #[test]
    fn hub_config_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        let config = HubConfig {
            sources: vec![HubSource {
                name: "Custom".to_string(),
                kind: HubKind::Runner,
                repo: Some("me/custom-runner".to_string()),
                url: None,
                asset: Some("arm64".to_string()),
                description: Some("test".to_string()),
            }],
        };
        let path = save_hub(&paths, &config).unwrap();
        assert_eq!(path, hub_path(&paths));
        assert!(path.is_file());
        assert_eq!(load_hub(&paths), config);
    }

    #[test]
    fn missing_hub_falls_back_to_builtins() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        assert_eq!(load_hub(&paths), HubConfig { sources: builtin_sources() });
    }

    #[test]
    fn builtins_cover_every_kind() {
        let sources = builtin_sources();
        for kind in [HubKind::Driver, HubKind::Runner, HubKind::Dxvk] {
            assert!(sources.iter().any(|source| source.kind == kind));
        }
        assert!(sources.iter().any(|source| source
            .repo
            .as_deref()
            .map(|repo| repo.contains("AdrenoToolsDrivers"))
            .unwrap_or(false)));
    }

    #[test]
    fn select_asset_scores_archives_and_keywords() {
        let (tag, url, name) = select_asset(RELEASE, None, HubKind::Driver).unwrap();
        assert_eq!(tag, "v25.0");
        assert_eq!(name, "turnip-driver-android-aarch64.zip");
        assert_eq!(url, "https://example.test/turnip.zip");

        let (_, _, name) = select_asset(RELEASE, None, HubKind::Dxvk).unwrap();
        assert_eq!(name, "dxvk-2.5.1.tar.gz");
    }

    #[test]
    fn select_asset_honours_filter() {
        let (_, _, name) = select_asset(RELEASE, Some("DXVK"), HubKind::Driver).unwrap();
        assert_eq!(name, "dxvk-2.5.1.tar.gz");
    }

    #[test]
    fn select_asset_reports_no_match() {
        assert!(matches!(
            select_asset(RELEASE, Some("nonexistent"), HubKind::Runner).unwrap_err(),
            Error::Hub(_)
        ));
        let bad = r#"{"assets": []}"#;
        assert!(matches!(
            select_asset(bad, None, HubKind::Driver).unwrap_err(),
            Error::Hub(_)
        ));
    }

    #[test]
    fn archive_suffix_recognises_supported_formats() {
        assert_eq!(archive_suffix("foo.tar.zst"), Some(".tar.zst"));
        assert_eq!(archive_suffix("FOO.ZIP"), Some(".zip"));
        assert_eq!(archive_suffix("foo.dmg"), None);
    }
}
