//! Remote Hub: a small catalogue of well-known GitHub projects that ship
//! drivers, Wine runners and DXVK / VKD3D-Proton builds.
//!
//! The catalogue lives in `hub.toml`. Downloading resolves a release asset,
//! fetches it with `curl`, then reuses the discovery helpers to extract and
//! import it. Tests never touch the network.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::discover::{extract_archive, is_archive_name, sanitize_name, ComponentKind};
use crate::drivers::import_driver;
use crate::dxvk::import_dxvk;
use crate::error::{Error, Result};
use crate::paths::DeckPaths;
use crate::runners::{import_runner, which};
use crate::util::atomic_write;

/// File name of the hub catalogue inside the data root.
pub const HUB_FILE: &str = "hub.toml";

/// How long GitHub release metadata stays cached, in memory and on disk.
pub const HUB_RELEASE_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// Component categories offered by the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HubKind {
    Driver,
    Runner,
    Dxvk,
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

/// Deserialize a string that may arrive as JSON string or number.
fn de_string<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::String(text) => text,
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    })
}

/// Category filter for Winlator content catalogues (`contents.json`/`pack.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogCategory {
    All,
    GpuDrivers,
    Dxvk,
    D7vk,
    Vkd3d,
    Box64,
    WowBox64,
    FexCore,
    Wine,
    Proton,
}

impl CatalogCategory {
    pub const ALL: [CatalogCategory; 10] = [
        Self::All,
        Self::GpuDrivers,
        Self::Dxvk,
        Self::D7vk,
        Self::Vkd3d,
        Self::Box64,
        Self::WowBox64,
        Self::FexCore,
        Self::Wine,
        Self::Proton,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::GpuDrivers => "GPU Drivers",
            Self::Dxvk => "DXVK",
            Self::D7vk => "D7VK",
            Self::Vkd3d => "VKD3D",
            Self::Box64 => "Box64",
            Self::WowBox64 => "WOWBox64",
            Self::FexCore => "FEXCore",
            Self::Wine => "Wine",
            Self::Proton => "Proton",
        }
    }

    pub fn matches_type(self, content_type: &str) -> bool {
        let lower = content_type.trim().to_ascii_lowercase();
        let normalized: String = lower
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect();
        match self {
            Self::All => true,
            Self::GpuDrivers => ["turnip", "gpu", "adreno", "driver"]
                .iter()
                .any(|keyword| lower.contains(keyword)),
            Self::Dxvk => normalized.starts_with("dxvk"),
            Self::D7vk => normalized.starts_with("d7vk"),
            Self::Vkd3d => normalized.starts_with("vkd3d"),
            Self::Box64 => normalized.starts_with("box64"),
            Self::WowBox64 => normalized.starts_with("wowbox64"),
            Self::FexCore => normalized.starts_with("fexcore") || normalized == "fex",
            Self::Wine => normalized.starts_with("wine"),
            Self::Proton => normalized.starts_with("proton"),
        }
    }

    pub fn from_type(content_type: &str) -> CatalogCategory {
        for category in [
            Self::WowBox64,
            Self::D7vk,
            Self::Vkd3d,
            Self::FexCore,
            Self::Dxvk,
            Self::Box64,
            Self::Wine,
            Self::Proton,
            Self::GpuDrivers,
        ] {
            if category.matches_type(content_type) {
                return category;
            }
        }
        Self::All
    }
}

/// One entry from a Winlator content catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    #[serde(rename = "type", alias = "category", default)]
    pub content_type: String,
    #[serde(alias = "versionName", alias = "verName", default)]
    pub name: String,
    #[serde(
        rename = "versionCode",
        alias = "verCode",
        alias = "version_code",
        default,
        deserialize_with = "de_string"
    )]
    pub version_code: String,
    #[serde(
        alias = "url",
        alias = "downloadUrl",
        alias = "remoteUrl",
        alias = "downloadURL",
        default
    )]
    pub url: String,
    #[serde(default)]
    pub channel: Option<String>,
}

/// Parse a Winlator catalogue JSON document.
///
/// Accepts a top-level array as well as `{"contents":[...]}`, `{"pack":[...]}`
/// and `{"items":[...]}` wrappers. Entries are read field-by-field because real
/// catalogues often carry both legacy and modern keys (`verName` and
/// `versionName`) in the same object; serde aliases would reject that as a
/// duplicate field. Entries without an http(s) URL are skipped.
pub fn parse_catalog(json: &str) -> Result<Vec<CatalogEntry>> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| Error::Hub(format!("invalid catalog JSON: {e}")))?;
    let items = if let Some(array) = value.as_array() {
        array.as_slice()
    } else if let Some(object) = value.as_object() {
        ["contents", "pack", "items"]
            .iter()
            .find_map(|key| object.get(*key).and_then(|v| v.as_array()))
            .ok_or_else(|| {
                Error::Hub("catalog JSON has no entries array (contents/pack/items)".to_string())
            })?
            .as_slice()
    } else {
        return Err(Error::Hub(
            "catalog JSON must be an array or object".to_string(),
        ));
    };

    let mut entries = Vec::new();
    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let content_type = ["type", "category"]
            .iter()
            .find_map(|key| object.get(*key).and_then(|v| v.as_str()))
            .unwrap_or("")
            .to_string();
        let name = ["verName", "versionName", "name"]
            .iter()
            .find_map(|key| object.get(*key).and_then(|v| v.as_str()))
            .unwrap_or("")
            .to_string();
        let version_code = ["verCode", "versionCode", "version_code"]
            .iter()
            .find_map(|key| object.get(*key).and_then(catalog_version_code))
            .unwrap_or_default();
        let Some(url) = ["remoteUrl", "url", "downloadUrl"]
            .iter()
            .find_map(|key| object.get(*key).and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        if !is_http_url(&url) {
            continue;
        }
        let channel = object
            .get("channel")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        entries.push(CatalogEntry {
            content_type,
            name,
            version_code,
            url,
            channel,
        });
    }
    Ok(entries)
}

fn catalog_version_code(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn is_http_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Known Winlator content catalogue repositories (lowercase `owner/repo`).
const CATALOG_REPOS: &[(&str, &str)] = &[
    (
        "the412banner/winlator-contents",
        "https://raw.githubusercontent.com/The412Banner/winlator-contents/main/contents.json",
    ),
    (
        "stevenmxz/winlator-contents",
        "https://raw.githubusercontent.com/StevenMXZ/Winlator-Contents/main/contents.json",
    ),
    (
        "arihany/winlatorwcphub",
        "https://raw.githubusercontent.com/Arihany/WinlatorWCPHub/main/pack.json",
    ),
];

fn catalog_repo_url(repo: &str) -> Option<&'static str> {
    let lower = repo.to_ascii_lowercase();
    CATALOG_REPOS
        .iter()
        .find(|(known, _)| *known == lower)
        .map(|(_, url)| *url)
}

/// Whether a source points at a content catalogue rather than GitHub releases
/// or a direct archive.
pub fn source_is_catalog(source: &HubSource) -> bool {
    if let Some(url) = &source.url {
        let path = url.split(['?', '#']).next().unwrap_or(url);
        if path
            .trim_end_matches('/')
            .to_ascii_lowercase()
            .ends_with(".json")
        {
            return true;
        }
    }
    source
        .repo
        .as_deref()
        .map(|repo| catalog_repo_url(repo).is_some())
        .unwrap_or(false)
}

fn catalog_url(source: &HubSource) -> Result<String> {
    if let Some(url) = source.url.as_deref().filter(|url| !url.trim().is_empty()) {
        return Ok(url.to_string());
    }
    if let Some(repo) = source.repo.as_deref() {
        if let Some(url) = catalog_repo_url(repo) {
            return Ok(url.to_string());
        }
    }
    Err(Error::Hub(format!(
        "hub source '{}' has no catalog URL",
        source.name
    )))
}

fn fetch_catalog_text(source: &HubSource) -> Result<String> {
    let url = catalog_url(source)?;
    if which("curl").is_none() {
        return Err(Error::Hub("curl not found on PATH".to_string()));
    }
    let output = Command::new("curl")
        .args(["-fsSL", "-H", "User-Agent: tdeck", &url])
        .output()
        .map_err(|e| Error::Hub(format!("failed to run curl: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Hub(format!(
            "catalog lookup failed for '{}': {}",
            source.name,
            stderr.trim()
        )));
    }
    String::from_utf8(output.stdout)
        .map_err(|e| Error::Hub(format!("catalog response is not UTF-8: {e}")))
}

/// Fetch and parse a Winlator content catalogue directly.
pub fn fetch_source_catalog(source: &HubSource) -> Result<Vec<CatalogEntry>> {
    let text = fetch_catalog_text(source)?;
    parse_catalog(&text)
}

/// Cached variant of [`fetch_source_catalog`] using
/// `cache/hub-releases/catalog-<name>.json` and a 10 minute TTL.
pub fn fetch_source_catalog_cached(
    paths: &DeckPaths,
    source: &HubSource,
    force: bool,
) -> Result<Vec<CatalogEntry>> {
    let key = catalog_cache_key(source);
    let path = catalog_cache_path(paths, source);
    if !force {
        if let Some(text) = read_memory_catalog(&key) {
            if let Ok(entries) = parse_catalog(&text) {
                return Ok(entries);
            }
        }
        if cache_fresh(&path) {
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(entries) = parse_catalog(&text) {
                    write_memory_catalog(&key, &text);
                    return Ok(entries);
                }
            }
        }
    }

    let text = fetch_catalog_text(source)?;
    let entries = parse_catalog(&text)?;
    write_memory_catalog(&key, &text);
    let _ = atomic_write(&path, &text);
    Ok(entries)
}

/// Keep entries matching the category and an optional case-insensitive query
/// over the entry name or type.
pub fn filter_catalog(
    entries: &[CatalogEntry],
    category: CatalogCategory,
    query: &str,
) -> Vec<CatalogEntry> {
    let query = query.trim().to_ascii_lowercase();
    entries
        .iter()
        .filter(|entry| category.matches_type(&entry.content_type))
        .filter(|entry| {
            query.is_empty()
                || entry.name.to_ascii_lowercase().contains(&query)
                || entry.content_type.to_ascii_lowercase().contains(&query)
        })
        .cloned()
        .collect()
}

/// Present catalogue entries as release versions for the hub UI.
pub fn catalog_entries_to_releases(entries: &[CatalogEntry]) -> Vec<ReleaseVersion> {
    entries
        .iter()
        .map(|entry| ReleaseVersion {
            tag: entry.name.clone(),
            published_at: Some(String::new()),
            assets: vec![ReleaseAsset {
                name: url_file_name(&entry.url),
                url: entry.url.clone(),
                size: Some(0),
            }],
        })
        .collect()
}

fn select_catalog_entry<'a>(
    entries: &'a [CatalogEntry],
    source: &HubSource,
    version: Option<&str>,
    asset_name: Option<&str>,
) -> Result<&'a CatalogEntry> {
    let found = if let Some(tag) = version {
        entries
            .iter()
            .rev()
            .find(|entry| entry.name.eq_ignore_ascii_case(tag))
    } else if let Some(asset) = asset_name {
        entries
            .iter()
            .rev()
            .find(|entry| url_file_name(&entry.url).eq_ignore_ascii_case(asset))
    } else {
        entries.last()
    };
    found.ok_or_else(|| {
        let wanted = version.or(asset_name).unwrap_or("latest");
        Error::Hub(format!(
            "catalog '{}' has no matching entry for '{wanted}' (available: {})",
            source.name,
            entries.len()
        ))
    })
}

/// Download and install one resolved catalogue entry through `install_wcp`.
pub fn install_catalog_entry_with_progress(
    paths: &DeckPaths,
    source: &HubSource,
    entry: &CatalogEntry,
    log: &mut dyn FnMut(&str),
    on_progress: &mut dyn FnMut(&DownloadProgress),
) -> Result<InstalledComponent> {
    paths.ensure_layout()?;
    let file_name = url_file_name(&entry.url);
    let suffix = archive_suffix(&file_name).ok_or_else(|| {
        Error::Hub(format!(
            "catalog entry '{}' does not point at a supported archive: {file_name}",
            entry.name
        ))
    })?;
    let name = versioned_component_name(&source.name, &entry.name);
    let download_name = sanitize_name(&name);
    let download_path = paths
        .cache_dir()
        .join(format!("download-catalog-{download_name}{suffix}"));
    let _ = fs::remove_file(&download_path);

    log(&format!("downloading {}", entry.url));
    let mut forward = |progress: DownloadProgress| on_progress(&progress);
    let summary = match curl_download_with_progress(&entry.url, &download_path, &name, &mut forward)
    {
        Ok(summary) => summary,
        Err(error) => {
            let _ = fs::remove_file(&download_path);
            return Err(error);
        }
    };
    log(&format!("downloaded {}", download_path.display()));

    emit_stage(
        &name,
        "Extracting",
        Some(100.0),
        summary.downloaded_bytes,
        summary.total_bytes,
        &mut forward,
    );
    let type_hint = Some(entry.content_type.as_str()).filter(|value| !value.trim().is_empty());
    let result = crate::archive::install_wcp(paths, &download_path, Some(&name), type_hint, log);
    let _ = fs::remove_file(&download_path);
    let installed = result?;
    emit_stage(
        &name,
        "Done",
        summary.total_bytes.map(|_| 100.0),
        summary.downloaded_bytes,
        summary.total_bytes,
        &mut forward,
    );
    Ok(installed)
}

/// A component that was downloaded and installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledComponent {
    pub kind: HubKind,
    pub name: String,
    pub path: PathBuf,
}

/// Real-time progress for one remote-hub download / install.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadProgress {
    pub item_name: String,
    pub stage: String,
    pub percent: Option<f32>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
}

/// One downloadable asset from a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub size: Option<u64>,
}

/// One GitHub release and its suitable assets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseVersion {
    pub tag: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

/// How a repository's release assets should be filtered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceProfile {
    PurpleTurnip,
    TermuxDesktop,
    AdrenoDriver,
    ProtonWine,
    HangoverTermux,
    WineBuilds,
    DxvkSarek,
    Box64,
    Generic,
}

/// Resolve the source profile from a lowercased `owner/repo`.
fn source_profile(repo: &str) -> SourceProfile {
    match repo.to_ascii_lowercase().as_str() {
        "mrpurple666/purple-turnip" => SourceProfile::PurpleTurnip,
        "sabamdarif/termux-desktop" => SourceProfile::TermuxDesktop,
        "k11mch1/adrenotoolsdrivers"
        | "winnative-emu/drivers"
        | "the412banner/banners-turnip"
        | "whitebelyash/adrenotoolsdrivers"
        | "stevenmxz/adreno-tools-drivers" => SourceProfile::AdrenoDriver,
        "gamenative/proton-wine" => SourceProfile::ProtonWine,
        "alexvorxx/hangover-termux" => SourceProfile::HangoverTermux,
        "kron4ek/wine-builds" => SourceProfile::WineBuilds,
        "pythonlover02/dxvk-sarek" => SourceProfile::DxvkSarek,
        "ptitseb/box64" => SourceProfile::Box64,
        "wirawira941/box64-termux" => SourceProfile::Box64,
        _ => SourceProfile::Generic,
    }
}

/// Path of the hub catalogue.
pub fn hub_path(paths: &DeckPaths) -> PathBuf {
    paths.root().join(HUB_FILE)
}

/// Catalogue shipped with TermuxDeck (aarch64 Android focus).
///
/// Only native Bionic/Termux runners and drivers are shipped. Winlator /
/// GameNative `.wcp` Proton builds and glibc Kron4ek builds are unsupported
/// under Termux:X11 (no `winex11.drv` / glibc), so they are not builtins: they
/// install only through an explicit `owner/repo` query.
pub fn builtin_sources() -> Vec<HubSource> {
    vec![
        HubSource {
            name: "hangover-termux".to_string(),
            kind: HubKind::Runner,
            repo: Some("alexvorxx/hangover-termux".to_string()),
            url: None,
            asset: Some("hangover".to_string()),
            description: Some(
                "Native Hangover Wine for Termux Bionic (no proot) — recommended".to_string(),
            ),
        },
        HubSource {
            name: "box64-termux".to_string(),
            kind: HubKind::Runner,
            repo: Some("wirawira941/box64-termux".to_string()),
            url: None,
            asset: Some("termux_arm64".to_string()),
            description: Some("Prebuilt Box64 for Termux ARM64 — recommended".to_string()),
        },
        HubSource {
            name: "purple-turnip".to_string(),
            kind: HubKind::Driver,
            repo: Some("MrPurple666/purple-turnip".to_string()),
            url: None,
            asset: Some("turnip".to_string()),
            description: Some("Purple Turnip Vulkan driver for Adreno".to_string()),
        },
        HubSource {
            name: "termux-desktop-turnip".to_string(),
            kind: HubKind::Driver,
            repo: Some("sabamdarif/termux-desktop".to_string()),
            url: None,
            asset: Some("mesa-freedreno".to_string()),
            description: Some("Mesa Freedreno/Turnip builds for Termux ARM64".to_string()),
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
            name: "dxvk-sarek".to_string(),
            kind: HubKind::Dxvk,
            repo: Some("pythonlover02/DXVK-Sarek".to_string()),
            url: None,
            asset: Some("sarek".to_string()),
            description: Some("Lightweight DXVK-Sarek for Vulkan 1.1/1.2".to_string()),
        },
        HubSource {
            name: "winhub-banner".to_string(),
            kind: HubKind::Dxvk,
            repo: Some("The412Banner/winlator-contents".to_string()),
            url: Some(
                "https://raw.githubusercontent.com/The412Banner/winlator-contents/main/contents.json"
                    .to_string(),
            ),
            asset: None,
            description: Some(
                "Winlator contents (DXVK, D7VK, VKD3D, Box64, WOWBox64, FEXCore, Wine, Proton, Turnip)"
                    .to_string(),
            ),
        },
        HubSource {
            name: "winhub-stevenmxz".to_string(),
            kind: HubKind::Dxvk,
            repo: Some("StevenMXZ/Winlator-Contents".to_string()),
            url: Some(
                "https://raw.githubusercontent.com/StevenMXZ/Winlator-Contents/main/contents.json"
                    .to_string(),
            ),
            asset: None,
            description: Some("Winlator contents by StevenMXZ".to_string()),
        },
        HubSource {
            name: "winhub-arihany".to_string(),
            kind: HubKind::Dxvk,
            repo: Some("Arihany/WinlatorWCPHub".to_string()),
            url: Some(
                "https://raw.githubusercontent.com/Arihany/WinlatorWCPHub/main/pack.json".to_string(),
            ),
            asset: None,
            description: Some("Winlator WCP pack catalog by Arihany".to_string()),
        },
        HubSource {
            name: "k11mch1-drivers".to_string(),
            kind: HubKind::Driver,
            repo: Some("K11MCH1/AdrenoToolsDrivers".to_string()),
            url: None,
            asset: None,
            description: Some("AdrenoTools Turnip drivers by K11MCH1".to_string()),
        },
        HubSource {
            name: "winnative-drivers".to_string(),
            kind: HubKind::Driver,
            repo: Some("WinNative-Emu/Drivers".to_string()),
            url: None,
            asset: Some("Turnip".to_string()),
            description: Some("WinNative Emu Turnip drivers for Adreno".to_string()),
        },
        HubSource {
            name: "banners-turnip".to_string(),
            kind: HubKind::Driver,
            repo: Some("The412Banner/Banners-Turnip".to_string()),
            url: None,
            asset: Some("Turnip".to_string()),
            description: Some("Banners Turnip drivers for Adreno".to_string()),
        },
        HubSource {
            name: "whitebelyash-drivers".to_string(),
            kind: HubKind::Driver,
            repo: Some("whitebelyash/AdrenoToolsDrivers".to_string()),
            url: None,
            asset: None,
            description: Some("AdrenoTools Turnip drivers by whitebelyash".to_string()),
        },
        HubSource {
            name: "stevenmxz-drivers".to_string(),
            kind: HubKind::Driver,
            repo: Some("StevenMXZ/Adreno-Tools-Drivers".to_string()),
            url: None,
            asset: Some("Turnip".to_string()),
            description: Some("Adreno Tools Turnip drivers by StevenMXZ".to_string()),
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

/// Built-in sources plus any custom `hub.toml` entries that are not already
/// covered by a builtin.
///
/// An entry is considered a duplicate when its `name` matches a builtin
/// case-insensitively, or when both entries name the same repository
/// (case-insensitively). Builtin order is preserved and custom entries are
/// appended after it.
pub fn available_sources(paths: &DeckPaths) -> Vec<HubSource> {
    let mut sources = builtin_sources();
    for source in load_hub(paths).sources {
        let duplicate = sources.iter().any(|existing| {
            existing.name.eq_ignore_ascii_case(&source.name)
                || match (&existing.repo, &source.repo) {
                    (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
                    _ => false,
                }
        });
        if !duplicate {
            sources.push(source);
        }
    }
    sources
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

    pub fn install_from_hub(
        &self,
        source: &HubSource,
        version: Option<&str>,
        asset_name: Option<&str>,
        log: &mut dyn FnMut(&str),
    ) -> Result<InstalledComponent> {
        install_from_hub(&self.paths, source, version, asset_name, log)
    }

    pub fn install_from_hub_with_progress(
        &self,
        source: &HubSource,
        version: Option<&str>,
        asset_name: Option<&str>,
        log: &mut dyn FnMut(&str),
        on_progress: &mut dyn FnMut(DownloadProgress),
    ) -> Result<InstalledComponent> {
        install_from_hub_with_progress(&self.paths, source, version, asset_name, log, on_progress)
    }

    pub fn fetch_catalog(&self, source: &HubSource, force: bool) -> Result<Vec<CatalogEntry>> {
        fetch_source_catalog_cached(&self.paths, source, force)
    }

    pub fn fetch_source_releases(
        &self,
        source: &HubSource,
        limit: usize,
    ) -> Result<Vec<ReleaseVersion>> {
        fetch_source_releases(source, limit)
    }

    pub fn fetch_repo_releases(&self, repo: &str, limit: usize) -> Result<Vec<ReleaseVersion>> {
        fetch_repo_releases(repo, limit)
    }

    pub fn fetch_source_releases_cached(
        &self,
        source: &HubSource,
        limit: usize,
        force_refresh: bool,
    ) -> Result<Vec<ReleaseVersion>> {
        fetch_source_releases_cached(&self.paths, source, limit, force_refresh)
    }

    pub fn fetch_repo_releases_cached(
        &self,
        repo: &str,
        limit: usize,
        force_refresh: bool,
    ) -> Result<Vec<ReleaseVersion>> {
        fetch_repo_releases_cached(&self.paths, repo, limit, force_refresh)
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

    pub fn download_url_with_progress(
        &self,
        url: &str,
        name_hint: Option<&str>,
        kind_hint: Option<HubKind>,
        log: &mut dyn FnMut(&str),
        on_progress: &mut dyn FnMut(DownloadProgress),
    ) -> Result<InstalledComponent> {
        download_url_with_progress(&self.paths, url, name_hint, kind_hint, log, on_progress)
    }
}

/// Resolve and install one catalogue entry (latest release).
pub fn download_source(
    paths: &DeckPaths,
    source: &HubSource,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    install_from_hub(paths, source, None, None, log)
}

/// Resolve and install one catalogue entry, optionally pinned to a release
/// tag or an exact asset name.
pub fn install_from_hub(
    paths: &DeckPaths,
    source: &HubSource,
    version: Option<&str>,
    asset_name: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    install_from_hub_with_progress(paths, source, version, asset_name, log, &mut |_| {})
}

/// Progress-aware variant of [`install_from_hub`].
pub fn install_from_hub_with_progress(
    paths: &DeckPaths,
    source: &HubSource,
    version: Option<&str>,
    asset_name: Option<&str>,
    log: &mut dyn FnMut(&str),
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<InstalledComponent> {
    if source_is_catalog(source) {
        let entries = fetch_source_catalog_cached(paths, source, version.is_some())?;
        let entry = select_catalog_entry(&entries, source, version, asset_name)?;
        let mut forward = |progress: &DownloadProgress| on_progress(progress.clone());
        return install_catalog_entry_with_progress(paths, source, entry, log, &mut forward);
    }

    if let Some(url) = &source.url {
        if version.is_some() || asset_name.is_some() {
            return Err(Error::Hub(
                "version selection requires a GitHub repository source".to_string(),
            ));
        }
        return download_url_with_progress(
            paths,
            url,
            Some(&source.name),
            Some(source.kind),
            log,
            on_progress,
        );
    }

    let repo = source.repo.as_deref().ok_or_else(|| {
        Error::Hub(format!(
            "hub source '{}' has neither a repo nor a url",
            source.name
        ))
    })?;

    let profile = source_profile(repo);
    let release = fetch_release_json_cached(paths, repo, version, log)?;
    let tag = release_tag(&release)?;

    if profile == SourceProfile::Box64 {
        if let Some(asset_name) = asset_name {
            let (tag, url, asset) = select_asset_by_name(&release, asset_name)?;
            log(&format!("selected {asset} ({tag})"));
            return install_box64_archive(paths, &url, &asset, &tag, log, on_progress);
        }
        return download_box64(paths, source, &release, &tag, log, on_progress);
    }

    let selected = match asset_name {
        Some(asset_name) => Some(select_asset_by_name(&release, asset_name)?),
        None => select_source_asset(source, &release)?,
    };
    let (tag, url, asset) = selected
        .ok_or_else(|| no_binary_asset_error(&source.name, &tag, source.asset.as_deref()))?;
    log(&format!("selected {asset} ({tag})"));
    let name = versioned_component_name(&source.name, &tag);
    download_url_with_progress(
        paths,
        &url,
        Some(&name),
        Some(source.kind),
        log,
        on_progress,
    )
}

/// Lowercased source name plus sanitized release tag, e.g.
/// `wine-builds-11.23`.
fn versioned_component_name(source_name: &str, tag: &str) -> String {
    const MAX: usize = 64;
    let base = sanitize_name(&source_name.to_ascii_lowercase());
    let version = sanitize_name(tag);
    if base.len() + 1 + version.len() <= MAX {
        return format!("{base}-{version}");
    }

    // Keep the tag prefix intact and shorten the source name instead.
    let version_budget = version.len().min(MAX.saturating_sub(2));
    let base_budget = MAX.saturating_sub(version_budget + 1);
    let base_part = base
        .chars()
        .take(base_budget)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string();
    let version_part = version.chars().take(version_budget).collect::<String>();
    let mut name = if base_part.is_empty() {
        version_part
    } else {
        format!("{base_part}-{version_part}")
    };
    if name.len() > MAX {
        name.truncate(MAX);
    }
    let name = name.trim_end_matches('-').to_string();
    if name.is_empty() {
        "component".to_string()
    } else {
        name
    }
}

/// Box64: use a prebuilt ARM64 binary when one is published, else build from
/// the selected release tarball.
fn download_box64(
    paths: &DeckPaths,
    source: &HubSource,
    release_json: &str,
    tag: &str,
    log: &mut dyn FnMut(&str),
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<InstalledComponent> {
    if let Some((tag, url, asset)) = select_source_asset(source, release_json)? {
        log(&format!("selected {asset} ({tag})"));
        return install_box64_archive(paths, &url, &asset, &tag, log, on_progress);
    }

    log("no ARM64 box64 asset published; building from source");
    build_box64(paths, release_json, tag, log, on_progress)
}

fn install_box64_archive(
    paths: &DeckPaths,
    url: &str,
    asset: &str,
    tag: &str,
    log: &mut dyn FnMut(&str),
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<InstalledComponent> {
    let item_name = format!("box64-{}", sanitize_name(tag));
    let (download_path, extract_dir, summary) =
        fetch_and_extract_with_progress(paths, url, &item_name, &item_name, log, on_progress)?;
    let result = (|| {
        let binary = find_box64_binary(&extract_dir)
            .ok_or_else(|| Error::Hub(format!("no box64 binary found in {asset}")))?;
        install_box64_binary(paths, &binary, tag)
    })();
    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_file(&download_path);
    let installed = result?;
    emit_stage(
        &item_name,
        "Done",
        summary.total_bytes.map(|_| 100.0),
        summary.downloaded_bytes,
        summary.total_bytes,
        on_progress,
    );
    Ok(installed)
}

/// Build Box64 from the GitHub source tarball with the Termux CMake flags.
fn build_box64(
    paths: &DeckPaths,
    release_json: &str,
    tag: &str,
    log: &mut dyn FnMut(&str),
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<InstalledComponent> {
    if which("cmake").is_none() {
        return Err(Error::Hub("cmake not found on PATH".to_string()));
    }
    if which("clang").is_none() {
        return Err(Error::Hub("clang not found on PATH".to_string()));
    }
    let tarball = release_tarball_url(release_json)?;
    paths.ensure_layout()?;

    let item_name = format!("box64-{}", sanitize_name(tag));
    let stamp = format!("{}-{}", std::process::id(), sanitize_name(tag));
    let download_path = paths
        .cache_dir()
        .join(format!("box64-source-{stamp}.tar.gz"));
    let _ = fs::remove_file(&download_path);
    log(&format!("downloading {tarball}"));
    let summary = curl_download_with_progress(&tarball, &download_path, &item_name, on_progress)?;

    let extract_dir = paths.cache_dir().join(format!("box64-source-{stamp}"));
    let _ = fs::remove_dir_all(&extract_dir);

    let result = (|| {
        emit_stage(
            &item_name,
            "Extracting",
            Some(100.0),
            summary.downloaded_bytes,
            summary.total_bytes,
            on_progress,
        );
        extract_hub_archive(&download_path, &extract_dir)?;
        let source_dir = find_cmake_root(&extract_dir).ok_or_else(|| {
            Error::Hub("no CMakeLists.txt found in box64 source tarball".to_string())
        })?;
        let jobs = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .to_string();
        emit_stage(
            &item_name,
            BOX64_COMPILE_STAGE,
            Some(0.0),
            summary.downloaded_bytes,
            summary.total_bytes,
            on_progress,
        );
        run_logged(
            "cmake",
            &[
                "-B".to_string(),
                "build".to_string(),
                "-DTERMUX=1".to_string(),
                "-DARM_DYNAREC=ON".to_string(),
                "-DCMAKE_BUILD_TYPE=RelWithDebInfo".to_string(),
            ],
            &source_dir,
            log,
        )?;
        run_logged_with_progress(
            "cmake",
            &[
                "--build".to_string(),
                "build".to_string(),
                format!("-j{jobs}"),
            ],
            &source_dir,
            log,
            &item_name,
            summary.downloaded_bytes,
            summary.total_bytes,
            on_progress,
        )?;
        let binary = find_box64_binary(&source_dir.join("build"))
            .ok_or_else(|| Error::Hub("no box64 binary found after build".to_string()))?;
        install_box64_binary(paths, &binary, tag)
    })();

    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_file(&download_path);
    let installed = result?;
    emit_stage(
        &item_name,
        "Done",
        summary.total_bytes.map(|_| 100.0),
        summary.downloaded_bytes,
        summary.total_bytes,
        on_progress,
    );
    Ok(installed)
}

fn install_box64_binary(paths: &DeckPaths, binary: &Path, tag: &str) -> Result<InstalledComponent> {
    let name = format!("box64-{}", sanitize_name(tag));
    let runner_dir = paths.runners_dir().join(&name);
    let bin_dir = runner_dir.join("bin");
    fs::create_dir_all(&bin_dir)
        .map_err(|e| Error::io(format!("create {}", bin_dir.display()), e))?;
    let target = bin_dir.join("box64");
    let _ = fs::remove_file(&target);
    fs::copy(binary, &target).map_err(|e| {
        Error::io(
            format!("copy {} -> {}", binary.display(), target.display()),
            e,
        )
    })?;
    make_executable(&target)?;
    Ok(InstalledComponent {
        kind: HubKind::Runner,
        name,
        path: runner_dir,
    })
}

fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path)
        .map_err(|e| Error::io(format!("stat {}", path.display()), e))?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)
        .map_err(|e| Error::io(format!("chmod {}", path.display()), e))
}

/// Run a build command, streaming its output through `log`.
fn run_logged(program: &str, args: &[String], cwd: &Path, log: &mut dyn FnMut(&str)) -> Result<()> {
    log(&format!("running {program} {}", args.join(" ")));
    let output = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| Error::Hub(format!("failed to run {program}: {e}")))?;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if !line.trim().is_empty() {
            log(line);
        }
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        for line in stderr.lines() {
            if !line.trim().is_empty() {
                log(line);
            }
        }
        return Err(Error::Hub(format!(
            "command failed: {program} {}\n{}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(())
}

/// Which pipe a streamed build line came from.
#[derive(Debug, Clone, Copy)]
enum OutputStream {
    Stdout,
    Stderr,
}

/// Read one child pipe line by line and forward it to the main thread.
fn stream_child_output<R>(
    reader: R,
    stream: OutputStream,
    sender: mpsc::Sender<(OutputStream, String)>,
) where
    R: Read + Send + 'static,
{
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let text = line.trim_end_matches(['\r', '\n']).to_string();
                    if sender.send((stream, text)).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
}

/// Run a build command while streaming both output pipes and reporting the
/// CMake `[ nn%]` progress markers as compile events.
#[allow(clippy::too_many_arguments)]
fn run_logged_with_progress(
    program: &str,
    args: &[String],
    cwd: &Path,
    log: &mut dyn FnMut(&str),
    item_name: &str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<()> {
    log(&format!("running {program} {}", args.join(" ")));
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Hub(format!("failed to run {program}: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Hub("failed to capture build stdout".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::Hub("failed to capture build stderr".to_string()))?;

    let (sender, receiver) = mpsc::channel();
    stream_child_output(stdout, OutputStream::Stdout, sender.clone());
    stream_child_output(stderr, OutputStream::Stderr, sender.clone());
    drop(sender);

    let mut stderr_text = String::new();
    for (stream, line) in receiver {
        if let OutputStream::Stderr = stream {
            if !stderr_text.is_empty() {
                stderr_text.push('\n');
            }
            stderr_text.push_str(&line);
        }
        if !line.trim().is_empty() {
            log(&line);
        }
        if let Some(percent) = parse_cmake_percent(&line) {
            emit_stage(
                item_name,
                BOX64_COMPILE_STAGE,
                Some(percent as f32),
                downloaded_bytes,
                total_bytes,
                on_progress,
            );
        }
    }

    let status = child
        .wait()
        .map_err(|e| Error::Hub(format!("failed to wait for {program}: {e}")))?;
    if !status.success() {
        return Err(Error::Hub(format!(
            "command failed: {program} {}\n{}",
            args.join(" "),
            stderr_text.trim()
        )));
    }
    Ok(())
}

/// Parse a CMake progress line such as `[ 42%] Building C object ...`.
fn parse_cmake_percent(line: &str) -> Option<u8> {
    let rest = line.trim_start().strip_prefix('[')?;
    let (number, _) = rest.split_once('%')?;
    let number = number.trim();
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let value: u32 = number.parse().ok()?;
    (value <= 100).then_some(value as u8)
}

/// Download a direct archive URL, extract it and install the first component.
pub fn download_url(
    paths: &DeckPaths,
    url: &str,
    name_hint: Option<&str>,
    kind_hint: Option<HubKind>,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    download_url_with_progress(paths, url, name_hint, kind_hint, log, &mut |_| {})
}

/// Progress-aware variant of [`download_url`].
pub fn download_url_with_progress(
    paths: &DeckPaths,
    url: &str,
    name_hint: Option<&str>,
    kind_hint: Option<HubKind>,
    log: &mut dyn FnMut(&str),
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<InstalledComponent> {
    let file_name = url_file_name(url);
    if archive_suffix(&file_name).is_none() {
        return Err(Error::Hub(format!(
            "download URL does not point at a supported archive: {file_name}"
        )));
    }

    let stem = Path::new(&file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let item_name = name_hint.unwrap_or(stem);
    let download_name = sanitize_name(item_name);
    let (download_path, extract_dir, summary) =
        fetch_and_extract_with_progress(paths, url, &download_name, item_name, log, on_progress)?;

    let result = install_from_tree(paths, &extract_dir, name_hint, kind_hint, &file_name, log);

    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_file(&download_path);
    let installed = result?;
    emit_stage(
        item_name,
        "Done",
        summary.total_bytes.map(|_| 100.0),
        summary.downloaded_bytes,
        summary.total_bytes,
        on_progress,
    );
    Ok(installed)
}

/// Download and extract an archive into a cache directory.
fn fetch_and_extract_with_progress(
    paths: &DeckPaths,
    url: &str,
    download_name: &str,
    item_name: &str,
    log: &mut dyn FnMut(&str),
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<(PathBuf, PathBuf, DownloadSummary)> {
    paths.ensure_layout()?;
    let file_name = url_file_name(url);
    let suffix = archive_suffix(&file_name).ok_or_else(|| {
        Error::Hub(format!(
            "download URL does not point at a supported archive: {file_name}"
        ))
    })?;

    let download_name = sanitize_name(download_name);
    let download_path = paths.cache_dir().join(format!(
        "download-{}-{}{}",
        download_name,
        std::process::id(),
        suffix
    ));
    let _ = fs::remove_file(&download_path);

    log(&format!("downloading {url}"));
    let summary = curl_download_with_progress(url, &download_path, item_name, on_progress)?;
    log(&format!("downloaded {}", download_path.display()));

    emit_stage(
        item_name,
        "Extracting",
        Some(100.0),
        summary.downloaded_bytes,
        summary.total_bytes,
        on_progress,
    );

    let extract_dir =
        paths
            .cache_dir()
            .join(format!("extract-{}-{}", download_name, std::process::id()));
    let _ = fs::remove_dir_all(&extract_dir);
    if let Err(error) = extract_hub_archive(&download_path, &extract_dir) {
        let _ = fs::remove_dir_all(&extract_dir);
        let _ = fs::remove_file(&download_path);
        return Err(error);
    }
    Ok((download_path, extract_dir, summary))
}

fn install_from_tree(
    paths: &DeckPaths,
    root: &Path,
    name_hint: Option<&str>,
    kind_hint: Option<HubKind>,
    asset_label: &str,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    let found = match kind_hint {
        Some(HubKind::Driver) => find_driver_source(root).map(|p| (ComponentKind::Driver, p)),
        Some(HubKind::Runner) => find_runner_source(root).map(|p| (ComponentKind::Runner, p)),
        Some(HubKind::Dxvk) => find_dxvk_source(root).map(|p| (ComponentKind::Dxvk, p)),
        None => find_driver_source(root)
            .map(|p| (ComponentKind::Driver, p))
            .or_else(|| find_runner_source(root).map(|p| (ComponentKind::Runner, p)))
            .or_else(|| find_dxvk_source(root).map(|p| (ComponentKind::Dxvk, p))),
    };
    let (kind, source) = found.ok_or_else(|| {
        let wanted = match kind_hint {
            Some(HubKind::Driver) => "driver",
            Some(HubKind::Runner) => "runner",
            Some(HubKind::Dxvk) => "DXVK",
            None => "driver, runner or DXVK",
        };
        Error::Hub(format!("no {wanted} found in {asset_label}"))
    })?;

    let default_name = source
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("component")
        .to_string();
    let name = name_hint
        .map(sanitize_name)
        .unwrap_or_else(|| sanitize_name(&default_name));
    log(&format!("installing {} '{}'", kind.as_str(), name));
    let path = match kind {
        ComponentKind::Driver => import_driver(paths, &name, &source, true).map(|p| p.path)?,
        ComponentKind::Runner => import_runner(paths, &name, &source, true)?,
        ComponentKind::Dxvk => import_dxvk(paths, &name, &source, true).map(|p| p.path)?,
    };
    Ok(InstalledComponent {
        kind: hub_kind_of(kind),
        name,
        path,
    })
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
        if !is_downloadable_asset(name) {
            continue;
        }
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
            let matching = match asset_filter {
                Some(filter) if !filter.is_empty() => format!(" matching '{filter}'"),
                _ => String::new(),
            };
            Error::Hub(format!(
                "release '{tag}' has no downloadable binary asset{matching} (only source archives); choose another tag or a direct asset/URL"
            ))
        })
}

/// Resolve a source-specific asset, or `None` when a profile (Box64) has no
/// matching binary and should fall back to building from source.
fn select_source_asset(
    source: &HubSource,
    release_json: &str,
) -> Result<Option<(String, String, String)>> {
    let profile = source_profile(source.repo.as_deref().unwrap_or(""));
    if profile == SourceProfile::Generic {
        let tag = release_tag(release_json);
        return match select_asset(release_json, source.asset.as_deref(), source.kind) {
            Ok(selection) => Ok(Some(selection)),
            Err(error) => match tag {
                Ok(tag) => Err(no_binary_asset_error(
                    &source.name,
                    &tag,
                    source.asset.as_deref(),
                )),
                Err(_) => Err(error),
            },
        };
    }

    let (tag, assets) = parse_release(release_json)?;
    let filter = source.asset.as_deref().map(|f| f.to_ascii_lowercase());
    let mut best: Option<(i32, String, String)> = None;
    for (name, url) in assets {
        if !is_downloadable_asset(&name) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if let Some(filter) = &filter {
            if !lower.contains(filter.as_str()) {
                continue;
            }
        }
        let score = match profile_asset_score(profile, &lower) {
            Some(score) => score,
            None => continue,
        };
        let candidate = (score, url, name);
        best = match best {
            Some((best_score, _, _)) if best_score >= score => best,
            _ => Some(candidate),
        };
    }

    match best {
        Some((_, url, name)) => Ok(Some((tag, url, name))),
        None if profile == SourceProfile::Box64 => Ok(None),
        None => Err(no_binary_asset_error(
            &source.name,
            &tag,
            source.asset.as_deref(),
        )),
    }
}

/// Error shown when a release only publishes source archives.
fn no_binary_asset_error(source_name: &str, tag: &str, asset_filter: Option<&str>) -> Error {
    let matching = match asset_filter {
        Some(filter) if !filter.is_empty() => format!(" matching '{filter}'"),
        _ => String::new(),
    };
    Error::Hub(format!(
        "release '{tag}' for hub source '{source_name}' has no downloadable binary asset{matching} (only source archives); choose another tag or a direct asset/URL"
    ))
}

/// Match an asset by exact name (case-insensitive), ignoring profile filters.
fn select_asset_by_name(release_json: &str, asset_name: &str) -> Result<(String, String, String)> {
    let value: serde_json::Value = serde_json::from_str(release_json)
        .map_err(|e| Error::Hub(format!("invalid GitHub release JSON: {e}")))?;
    let tag = value
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::Hub("release JSON has no tag_name".to_string()))?
        .to_string();
    let target = asset_name.to_ascii_lowercase();
    let assets = value
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| Error::Hub("release JSON has no assets".to_string()))?;
    for asset in assets {
        let Some(name) = asset.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        if name.to_ascii_lowercase() != target {
            continue;
        }
        let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) else {
            continue;
        };
        return Ok((tag, url.to_string(), name.to_string()));
    }
    Err(Error::Hub(format!("no release asset named '{asset_name}'")))
}

fn parse_release(release_json: &str) -> Result<(String, Vec<(String, String)>)> {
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
        .ok_or_else(|| Error::Hub("release JSON has no assets".to_string()))?
        .iter()
        .filter_map(|asset| {
            let name = asset.get("name")?.as_str()?.to_string();
            let url = asset.get("browser_download_url")?.as_str()?.to_string();
            Some((name, url))
        })
        .collect();
    Ok((tag, assets))
}

fn release_tag(release_json: &str) -> Result<String> {
    let value: serde_json::Value = serde_json::from_str(release_json)
        .map_err(|e| Error::Hub(format!("invalid GitHub release JSON: {e}")))?;
    value
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| Error::Hub("release JSON has no tag_name".to_string()))
}

fn release_tarball_url(release_json: &str) -> Result<String> {
    let value: serde_json::Value = serde_json::from_str(release_json)
        .map_err(|e| Error::Hub(format!("invalid GitHub release JSON: {e}")))?;
    value
        .get("tarball_url")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| Error::Hub("release JSON has no tarball_url".to_string()))
}

/// GitHub's auto-generated source archives are never installable binaries.
fn is_source_archive(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("source")
}

/// Whether an asset name points at a downloadable binary or archive rather
/// than release metadata or a GitHub source archive.
fn is_downloadable_asset(name: &str) -> bool {
    if is_source_archive(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    archive_suffix(&lower).is_some() || lower.ends_with(".7z") || lower.ends_with(".so")
}

/// Score an asset for a specific source profile. `name` must be lowercase.
///
/// `None` means the asset is a hard exclusion.
fn profile_asset_score(profile: SourceProfile, name: &str) -> Option<i32> {
    archive_suffix(name)?;

    let mut score = 10;
    match profile {
        SourceProfile::PurpleTurnip => {
            if !(name.contains("turnip") || name.contains("freedreno")) {
                return None;
            }
            if name.contains("x86") || name.contains("i686") || name.contains("amd64") {
                return None;
            }
            score += 20;
            if has_arm_arch(name) {
                score += 15;
            }
            score += extension_bonus(name, &[(".zip", 12), (".adpkg", 10)]);
            if is_tar_archive(name) {
                score += 6;
            }
        }
        SourceProfile::TermuxDesktop => {
            if !(name.contains("mesa-freedreno") || name.contains("turnip")) {
                return None;
            }
            if !(name.contains("aarch64") || name.contains("arm64")) {
                return None;
            }
            if name.contains("x86") || name.contains("i686") || name.contains("amd64") {
                return None;
            }
            score += 20 + 15;
            if name.ends_with(".deb") {
                score += 12;
            } else if is_tar_archive(name) {
                score += 10;
            }
        }
        SourceProfile::AdrenoDriver => {
            if ["linux", "glibc", "symbols", ".tsv", "source"]
                .iter()
                .any(|token| name.contains(token))
            {
                return None;
            }
            score += 20;
            score += extension_bonus(name, &[(".adpkg", 10), (".zip", 12)]);
            if ["turnip", "adreno", "freedreno"]
                .iter()
                .any(|token| name.contains(token))
            {
                score += 10;
            }
            if name.contains("wayland") {
                score -= 15;
            }
            if [
                "a8xx", "a7xx", "a6xx", "aio", "banners", "adpkg", "standard",
            ]
            .iter()
            .any(|token| name.contains(token))
            {
                score += 5;
            }
        }
        SourceProfile::ProtonWine => {
            // ARM64EC is mandatory; x86_64/amd64-only assets never reach here.
            if !name.contains("arm64ec") {
                return None;
            }
            score += 20 + 15;
            if name.ends_with(".wcp.xz") {
                score += 14;
            } else if name.ends_with(".wcp") || name.ends_with(".wcp.zst") {
                score += 12;
            } else if name.ends_with(".tar.xz") {
                score += 8;
            }
        }
        SourceProfile::HangoverTermux => {
            if !name.contains("hangover") {
                return None;
            }
            if !(name.contains("arm64")
                || name.contains("aarch64")
                || name.contains("termux")
                || name.contains("bionic"))
            {
                return None;
            }
            if name.contains("x86") || name.contains("amd64") {
                return None;
            }
            score += 20 + 15;
            if name.ends_with(".deb") {
                score += 10;
            } else if is_tar_archive(name) {
                score += 8;
            }
        }
        SourceProfile::WineBuilds => {
            if !(name.contains("wine") && name.contains("amd64")) {
                return None;
            }
            if name.contains("arm64") || name.contains("aarch64") {
                return None;
            }
            if !(name.ends_with(".tar.xz")
                || name.ends_with(".tar.zst")
                || name.ends_with(".tar.gz"))
            {
                return None;
            }
            score += 20 + 15;
            if name.contains("wow64") {
                score += 15;
            }
            score += 8;
        }
        SourceProfile::DxvkSarek => {
            if !name.contains("sarek") {
                return None;
            }
            if name.contains("vkd3d") {
                return None;
            }
            if !(name.ends_with(".tar.gz") || name.ends_with(".tar.xz") || name.ends_with(".zip")) {
                return None;
            }
            score += 20 + 8;
        }
        SourceProfile::Box64 => {
            if !(name.contains("box64") && (name.contains("aarch64") || name.contains("arm64"))) {
                return None;
            }
            score += 20 + 15;
            // Prefer a runnable archive over a distro package when both exist.
            score += extension_bonus(
                name,
                &[
                    (".tar.gz", 6),
                    (".tgz", 6),
                    (".tar.xz", 6),
                    (".txz", 6),
                    (".tar.zst", 6),
                ],
            );
        }
        SourceProfile::Generic => {}
    }
    Some(score)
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

fn has_arm_arch(name: &str) -> bool {
    ["aarch64", "arm64", "android"]
        .iter()
        .any(|k| name.contains(k))
}

fn extension_bonus(name: &str, bonuses: &[(&str, i32)]) -> i32 {
    bonuses
        .iter()
        .find(|(suffix, _)| name.ends_with(suffix))
        .map(|(_, bonus)| *bonus)
        .unwrap_or(0)
}

fn is_tar_archive(name: &str) -> bool {
    [
        ".tar.zst", ".tzst", ".tar.xz", ".txz", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix))
}

/// Parse a GitHub `/releases` array into versions with suitable assets.
///
/// Releases with no suitable downloadable asset are dropped. GitHub's
/// auto-generated source archives never count as assets.
fn parse_repo_releases(repo: &str, json: &str) -> Result<Vec<ReleaseVersion>> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| Error::Hub(format!("invalid GitHub releases JSON: {e}")))?;
    let releases = value
        .as_array()
        .ok_or_else(|| Error::Hub("GitHub releases response is not an array".to_string()))?;
    let profile = source_profile(repo);

    let mut versions = Vec::new();
    for release in releases {
        let Some(tag) = release.get("tag_name").and_then(|v| v.as_str()) else {
            continue;
        };
        let published_at = release
            .get("published_at")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let mut assets = Vec::new();
        if let Some(items) = release.get("assets").and_then(|v| v.as_array()) {
            for asset in items {
                let Some(name) = asset.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) else {
                    continue;
                };
                if !is_downloadable_asset(name) {
                    continue;
                }
                let lower = name.to_ascii_lowercase();
                let suitable = if profile == SourceProfile::Generic {
                    true
                } else {
                    profile_asset_score(profile, &lower).is_some()
                };
                if !suitable {
                    continue;
                }
                assets.push(ReleaseAsset {
                    name: name.to_string(),
                    url: url.to_string(),
                    size: asset.get("size").and_then(|v| v.as_u64()),
                });
            }
        }
        if assets.is_empty() {
            continue;
        }
        versions.push(ReleaseVersion {
            tag: tag.to_string(),
            published_at,
            assets,
        });
    }
    Ok(versions)
}

/// List GitHub releases for a repository, limited to `1..=30` entries.
pub fn fetch_repo_releases(repo: &str, limit: usize) -> Result<Vec<ReleaseVersion>> {
    let limit = limit.clamp(1, 30);
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page={limit}");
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
            "GitHub releases lookup failed for {repo}: {}",
            stderr.trim()
        )));
    }
    let body = String::from_utf8(output.stdout)
        .map_err(|e| Error::Hub(format!("GitHub releases response is not UTF-8: {e}")))?;
    parse_repo_releases(repo, &body)
}

/// List releases for a hub source, applying its asset-name filter.
pub fn fetch_source_releases(source: &HubSource, limit: usize) -> Result<Vec<ReleaseVersion>> {
    if source_is_catalog(source) {
        let entries = fetch_source_catalog(source)?;
        let versions = catalog_entries_to_releases(&entries);
        return Ok(apply_source_asset_filter(source, versions));
    }
    if source.url.is_some() {
        return Err(Error::Hub(
            "release listing requires a GitHub repository source".to_string(),
        ));
    }
    let repo = source.repo.as_deref().ok_or_else(|| {
        Error::Hub(format!(
            "release listing requires a GitHub repository source for '{}'",
            source.name
        ))
    })?;
    let versions = fetch_repo_releases(repo, limit)?;
    Ok(apply_source_asset_filter(source, versions))
}

/// Keep only assets matching the source filter, then drop releases that no
/// longer have a downloadable binary.
fn apply_source_asset_filter(
    source: &HubSource,
    mut versions: Vec<ReleaseVersion>,
) -> Vec<ReleaseVersion> {
    if let Some(filter) = source.asset.as_deref().filter(|f| !f.is_empty()) {
        let filter = filter.to_ascii_lowercase();
        for version in &mut versions {
            version
                .assets
                .retain(|asset| asset.name.to_ascii_lowercase().contains(&filter));
        }
    }
    versions.retain(|version| !version.assets.is_empty());
    versions
}

type ReleaseListCache = Mutex<HashMap<String, (Instant, Vec<ReleaseVersion>)>>;
type ReleaseJsonCache = Mutex<HashMap<String, (Instant, String)>>;

static RELEASE_MEMORY: OnceLock<ReleaseListCache> = OnceLock::new();
static RELEASE_JSON_MEMORY: OnceLock<ReleaseJsonCache> = OnceLock::new();
static CATALOG_MEMORY: OnceLock<ReleaseJsonCache> = OnceLock::new();

fn release_memory() -> &'static ReleaseListCache {
    RELEASE_MEMORY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn release_json_memory() -> &'static ReleaseJsonCache {
    RELEASE_JSON_MEMORY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn catalog_memory() -> &'static ReleaseJsonCache {
    CATALOG_MEMORY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn catalog_cache_key(source: &HubSource) -> String {
    format!("catalog::{}", source.name.to_ascii_lowercase())
}

fn catalog_cache_path(paths: &DeckPaths, source: &HubSource) -> PathBuf {
    let name = sanitize_name(&source.name.to_ascii_lowercase());
    release_cache_dir(paths).join(format!("catalog-{name}.json"))
}

fn read_memory_catalog(key: &str) -> Option<String> {
    let cache = catalog_memory();
    let guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .get(key)
        .filter(|(stored, _)| stored.elapsed() < HUB_RELEASE_CACHE_TTL)
        .map(|(_, text)| text.clone())
}

fn write_memory_catalog(key: &str, text: &str) {
    let cache = catalog_memory();
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert(key.to_string(), (Instant::now(), text.to_string()));
}

fn cache_key(repo: &str, limit: usize) -> String {
    format!("{}::{limit}", repo.to_ascii_lowercase())
}

fn release_cache_dir(paths: &DeckPaths) -> PathBuf {
    paths.cache_dir().join("hub-releases")
}

fn cache_path(paths: &DeckPaths, repo: &str, limit: usize) -> PathBuf {
    let repo = sanitize_name(&repo.to_ascii_lowercase());
    release_cache_dir(paths).join(format!("list-{repo}-{limit}.json"))
}

fn release_json_cache_path(paths: &DeckPaths, repo: &str, version: Option<&str>) -> PathBuf {
    let repo = sanitize_name(&repo.to_ascii_lowercase());
    let tag = sanitize_name(version.unwrap_or("latest"));
    release_cache_dir(paths).join(format!("release-{repo}-{tag}.json"))
}

fn release_json_cache_key(repo: &str, version: Option<&str>) -> String {
    format!(
        "{}::{}",
        repo.to_ascii_lowercase(),
        version.unwrap_or("latest")
    )
}

fn cache_fresh(path: &Path) -> bool {
    let Ok(modified) = fs::metadata(path).and_then(|metadata| metadata.modified()) else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .map(|age| age < HUB_RELEASE_CACHE_TTL)
        .unwrap_or(false)
}

fn read_memory_release_list(key: &str) -> Option<Vec<ReleaseVersion>> {
    let cache = release_memory();
    let guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .get(key)
        .filter(|(stored, _)| stored.elapsed() < HUB_RELEASE_CACHE_TTL)
        .map(|(_, versions)| versions.clone())
}

fn write_memory_release_list(key: &str, versions: &[ReleaseVersion]) {
    let cache = release_memory();
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert(key.to_string(), (Instant::now(), versions.to_vec()));
}

fn read_memory_release_json(key: &str) -> Option<String> {
    let cache = release_json_memory();
    let guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .get(key)
        .filter(|(stored, _)| stored.elapsed() < HUB_RELEASE_CACHE_TTL)
        .map(|(_, text)| text.clone())
}

fn write_memory_release_json(key: &str, text: &str) {
    let cache = release_json_memory();
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert(key.to_string(), (Instant::now(), text.to_string()));
}

/// List GitHub releases for a repository through the memory and disk caches.
///
/// A cached list is returned without invoking `curl`. `force_refresh` bypasses
/// both caches, fetches GitHub, then refreshes both.
pub fn fetch_repo_releases_cached(
    paths: &DeckPaths,
    repo: &str,
    limit: usize,
    force_refresh: bool,
) -> Result<Vec<ReleaseVersion>> {
    let limit = limit.clamp(1, 30);
    let key = cache_key(repo, limit);
    if !force_refresh {
        if let Some(versions) = read_memory_release_list(&key) {
            return Ok(versions);
        }
        let path = cache_path(paths, repo, limit);
        if cache_fresh(&path) {
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(versions) = serde_json::from_str::<Vec<ReleaseVersion>>(&text) {
                    write_memory_release_list(&key, &versions);
                    return Ok(versions);
                }
            }
        }
    }

    let versions = fetch_repo_releases(repo, limit)?;
    write_memory_release_list(&key, &versions);
    if let Ok(text) = serde_json::to_string(&versions) {
        let _ = atomic_write(&cache_path(paths, repo, limit), text);
    }
    Ok(versions)
}

/// Cached variant of [`fetch_source_releases`] that also drops releases left
/// without assets after the source filter runs.
pub fn fetch_source_releases_cached(
    paths: &DeckPaths,
    source: &HubSource,
    limit: usize,
    force_refresh: bool,
) -> Result<Vec<ReleaseVersion>> {
    if source_is_catalog(source) {
        let entries = fetch_source_catalog_cached(paths, source, force_refresh)?;
        let versions = catalog_entries_to_releases(&entries);
        return Ok(apply_source_asset_filter(source, versions));
    }
    if source.url.is_some() {
        return Err(Error::Hub(
            "release listing requires a GitHub repository source".to_string(),
        ));
    }
    let repo = source.repo.as_deref().ok_or_else(|| {
        Error::Hub(format!(
            "release listing requires a GitHub repository source for '{}'",
            source.name
        ))
    })?;
    let versions = fetch_repo_releases_cached(paths, repo, limit, force_refresh)?;
    Ok(apply_source_asset_filter(source, versions))
}

/// Minimal percent encoding for a release tag used in a URL path.
fn encode_tag(tag: &str) -> String {
    let mut encoded = String::new();
    for ch in tag.chars() {
        match ch {
            '/' => encoded.push_str("%2F"),
            ' ' => encoded.push_str("%20"),
            '#' => encoded.push_str("%23"),
            '?' => encoded.push_str("%3F"),
            '%' => encoded.push_str("%25"),
            other => encoded.push(other),
        }
    }
    encoded
}

fn fetch_release_json_for(
    repo: &str,
    version: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<String> {
    let url = match version {
        Some(tag) => format!(
            "https://api.github.com/repos/{repo}/releases/tags/{}",
            encode_tag(tag)
        ),
        None => format!("https://api.github.com/repos/{repo}/releases/latest"),
    };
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

/// Cached single-release fetch used by installs, so repeated installs of the
/// same tag (including `latest`) reuse the stored JSON within the TTL.
fn fetch_release_json_cached(
    paths: &DeckPaths,
    repo: &str,
    version: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<String> {
    let key = release_json_cache_key(repo, version);
    if let Some(text) = read_memory_release_json(&key) {
        return Ok(text);
    }

    let path = release_json_cache_path(paths, repo, version);
    if cache_fresh(&path) {
        if let Ok(text) = fs::read_to_string(&path) {
            write_memory_release_json(&key, &text);
            return Ok(text);
        }
    }

    let text = fetch_release_json_for(repo, version, log)?;
    write_memory_release_json(&key, &text);
    let _ = atomic_write(&path, &text);
    Ok(text)
}

/// Minimum gap between progress callbacks (~10 per second).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// How often the download monitor samples the target file and headers.
const MONITOR_INTERVAL: Duration = Duration::from_millis(150);

/// Stage label for the Box64 source build.
const BOX64_COMPILE_STAGE: &str = "Compiling Box64 (CMake)";

/// Final byte counts for one completed download.
#[derive(Debug, Clone, Copy, Default)]
struct DownloadSummary {
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
}

/// Emit a non-download stage (extract / compile / done).
fn emit_stage(
    item_name: &str,
    stage: &str,
    percent: Option<f32>,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    on_progress: &mut dyn FnMut(DownloadProgress),
) {
    (on_progress)(DownloadProgress {
        item_name: item_name.to_string(),
        stage: stage.to_string(),
        percent,
        downloaded_bytes,
        total_bytes,
        speed_bps: 0,
    });
}

/// Throttled `Downloading` reporter with byte-delta speed estimation.
struct DownloadReporter<'a> {
    item_name: String,
    last_emit: Instant,
    last_bytes: u64,
    last_time: Instant,
    last_speed: u64,
    on_progress: &'a mut dyn FnMut(DownloadProgress),
}

impl<'a> DownloadReporter<'a> {
    fn new(item_name: &str, on_progress: &'a mut dyn FnMut(DownloadProgress)) -> Self {
        let now = Instant::now();
        let start = now.checked_sub(PROGRESS_INTERVAL).unwrap_or(now);
        Self {
            item_name: item_name.to_string(),
            last_emit: start,
            last_bytes: 0,
            last_time: start,
            last_speed: 0,
            on_progress,
        }
    }

    fn update(&mut self, downloaded_bytes: u64, total_bytes: Option<u64>, force: bool) {
        let now = Instant::now();
        if !force && now.duration_since(self.last_emit) < PROGRESS_INTERVAL {
            return;
        }
        let elapsed = now.duration_since(self.last_time).as_secs_f64();
        let delta = downloaded_bytes.saturating_sub(self.last_bytes);
        // The monitor samples the file on its own cadence, so consecutive emits
        // often see no new bytes. Reuse the last known speed instead of
        // flickering to zero between real measurements.
        let speed_bps = if delta > 0 && elapsed > 0.0 {
            (delta as f64 / elapsed).round().min(u64::MAX as f64) as u64
        } else {
            self.last_speed
        };
        self.last_speed = speed_bps;
        let percent = match total_bytes {
            Some(total) if total > 0 => {
                Some((downloaded_bytes as f64 / total as f64 * 100.0).clamp(0.0, 100.0) as f32)
            }
            Some(_) => Some(100.0),
            None => None,
        };
        (self.on_progress)(DownloadProgress {
            item_name: self.item_name.clone(),
            stage: "Downloading".to_string(),
            percent,
            downloaded_bytes,
            total_bytes,
            speed_bps,
        });
        self.last_emit = now;
        self.last_bytes = downloaded_bytes;
        self.last_time = now;
    }

    fn finish(&mut self, downloaded_bytes: u64, total_bytes: Option<u64>) {
        self.update(downloaded_bytes, total_bytes, true);
    }
}

/// Download `url` into `target` with live progress, and clean up the temporary
/// header file on both success and failure.
fn curl_download_with_progress(
    url: &str,
    target: &Path,
    item_name: &str,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<DownloadSummary> {
    if which("curl").is_none() {
        return Err(Error::Hub("curl not found on PATH".to_string()));
    }

    let header_path = target.with_file_name(format!(
        "{}.headers",
        target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("download")
    ));
    let _ = fs::remove_file(&header_path);

    let result = curl_download_streaming(url, target, &header_path, item_name, on_progress);
    let _ = fs::remove_file(&header_path);
    if result.is_err() {
        let _ = fs::remove_file(target);
    }
    result
}

fn curl_download_streaming(
    url: &str,
    target: &Path,
    header_path: &Path,
    item_name: &str,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<DownloadSummary> {
    let mut child = Command::new("curl")
        .args(["-fL", "-sS", "-D"])
        .arg(header_path)
        .arg("-o")
        .arg(target)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Hub(format!("failed to run curl: {e}")))?;

    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::Hub("failed to capture curl output".to_string()))?;

    let stderr_reader = thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        let mut errors = String::new();
        loop {
            match stderr.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => errors.push_str(&String::from_utf8_lossy(&buffer[..read])),
                Err(_) => break,
            }
        }
        errors
    });

    let downloaded = Arc::new(AtomicU64::new(0));
    let total = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let monitor = spawn_download_monitor(
        target.to_path_buf(),
        header_path.to_path_buf(),
        Arc::clone(&downloaded),
        Arc::clone(&total),
        Arc::clone(&stop),
    );

    let mut reporter = DownloadReporter::new(item_name, on_progress);
    // Always give the UI an immediate `Downloading` event.
    reporter.update(0, None, true);

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let bytes = downloaded.load(Ordering::Relaxed);
                let content_length = total.load(Ordering::Relaxed);
                reporter.update(bytes, (content_length > 0).then_some(content_length), false);
                thread::sleep(PROGRESS_INTERVAL);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                stop.store(true, Ordering::Relaxed);
                let _ = monitor.join();
                let _ = stderr_reader.join();
                return Err(Error::Hub(format!("failed to wait for curl: {e}")));
            }
        }
    };

    stop.store(true, Ordering::Relaxed);
    let _ = monitor.join();
    let errors = stderr_reader.join().unwrap_or_default();

    let downloaded_bytes = file_size(target);
    let total_bytes = parse_content_length(header_path);
    reporter.finish(downloaded_bytes, total_bytes);

    if !status.success() {
        return Err(Error::Hub(format!(
            "download failed for {url}: {}",
            errors.trim()
        )));
    }

    Ok(DownloadSummary {
        downloaded_bytes,
        total_bytes,
    })
}

/// Snapshot the partial target size and the last known total from the headers.
fn read_download_snapshot(target: &Path, header_path: &Path) -> (u64, Option<u64>) {
    (file_size(target), parse_content_length(header_path))
}

/// Poll the partial download and header dump while curl runs.
fn spawn_download_monitor(
    target: PathBuf,
    header_path: PathBuf,
    downloaded: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || loop {
        let (bytes, content_length) = read_download_snapshot(&target, &header_path);
        downloaded.store(bytes, Ordering::Relaxed);
        total.store(content_length.unwrap_or(0), Ordering::Relaxed);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        thread::sleep(MONITOR_INTERVAL);
    })
}

/// Current size of a partial download, or zero while it does not exist yet.
fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// Parse the last case-insensitive `Content-Length` header from a curl `-D`
/// dump, which can contain several redirect response blocks.
fn parse_content_length(path: &Path) -> Option<u64> {
    let text = fs::read_to_string(path).ok()?;
    let mut total = None;
    for line in text.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            if let Ok(parsed) = value.trim().parse::<u64>() {
                total = Some(parsed);
            }
        }
    }
    total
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
    [
        ".wcp.xz", ".wcp.zst", ".wcp", ".tar.zst", ".tzst", ".tar.xz", ".txz", ".tar.bz2", ".tbz2",
        ".tar.gz", ".tgz", ".tar", ".zip", ".deb", ".adpkg",
    ]
    .iter()
    .copied()
    .find(|suffix| lower.ends_with(suffix))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveFormat {
    Zip,
    Gzip,
    Xz,
    Zstd,
    Bzip2,
    Tar,
}

/// Extract any hub archive, using the extension when `extract_archive`
/// understands it and falling back to magic-byte detection otherwise.
fn extract_hub_archive(archive: &Path, destination: &Path) -> Result<()> {
    let lower = archive
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if extract_archive_supports(&lower) {
        return extract_archive(archive, destination);
    }

    let format = detect_archive_format(archive)?;
    let (suffix, tar_flag) = match format {
        ArchiveFormat::Zip => (".zip", None),
        ArchiveFormat::Gzip => (".tar.gz", None),
        ArchiveFormat::Xz => (".tar.xz", None),
        ArchiveFormat::Zstd => (".tar.zst", None),
        ArchiveFormat::Bzip2 => (".tar.bz2", Some("-xjf")),
        ArchiveFormat::Tar => (".tar", Some("-xf")),
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let stamp = COUNTER.fetch_add(1, Ordering::Relaxed);
    let stem = archive
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("archive");
    let temp = archive.with_file_name(format!(
        ".hub-extract-{}-{}-{}{}",
        std::process::id(),
        stamp,
        sanitize_name(stem),
        suffix
    ));
    let _ = fs::remove_file(&temp);
    fs::copy(archive, &temp).map_err(|e| {
        Error::io(
            format!("copy {} -> {}", archive.display(), temp.display()),
            e,
        )
    })?;

    let result = match tar_flag {
        Some(flag) => extract_tar_flag(flag, &temp, destination),
        None => extract_archive(&temp, destination),
    };
    let _ = fs::remove_file(&temp);
    result
}

fn extract_archive_supports(lower: &str) -> bool {
    [
        ".zip", ".tar.zst", ".tzst", ".tar.xz", ".txz", ".tar.gz", ".tgz", ".deb",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
}

fn detect_archive_format(archive: &Path) -> Result<ArchiveFormat> {
    let mut file =
        fs::File::open(archive).map_err(|e| Error::io(format!("read {}", archive.display()), e))?;
    let mut magic = vec![0u8; 512];
    let read = file
        .read(&mut magic)
        .map_err(|e| Error::io(format!("read {}", archive.display()), e))?;
    magic.truncate(read);

    if magic.starts_with(b"PK\x03\x04") {
        return Ok(ArchiveFormat::Zip);
    }
    if magic.starts_with(&[0x1f, 0x8b]) {
        return Ok(ArchiveFormat::Gzip);
    }
    if magic.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) {
        return Ok(ArchiveFormat::Xz);
    }
    if magic.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return Ok(ArchiveFormat::Zstd);
    }
    if magic.starts_with(b"BZh") {
        return Ok(ArchiveFormat::Bzip2);
    }
    if magic.len() > 262 && &magic[257..262] == b"ustar" {
        return Ok(ArchiveFormat::Tar);
    }
    Err(Error::Hub(format!(
        "unsupported archive format: {}",
        archive.display()
    )))
}

fn extract_tar_flag(flag: &str, archive: &Path, destination: &Path) -> Result<()> {
    if which("tar").is_none() {
        return Err(Error::Hub(
            "required tool 'tar' not found on PATH".to_string(),
        ));
    }
    fs::create_dir_all(destination)
        .map_err(|e| Error::io(format!("create {}", destination.display()), e))?;
    let output = Command::new("tar")
        .arg(flag)
        .arg(archive)
        .arg("-C")
        .arg(destination)
        .output()
        .map_err(|e| Error::Hub(format!("failed to run tar: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Hub(format!(
            "tar failed for {}: {}",
            archive.display(),
            stderr.trim()
        )));
    }
    Ok(())
}

/// Sorted child directories, skipping hidden entries, `target` and `.git`.
fn child_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut children: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "target" || name == ".git" {
                return None;
            }
            let file_type = entry.file_type().ok()?;
            (file_type.is_dir() && !file_type.is_symlink()).then_some(entry.path())
        })
        .collect();
    children.sort();
    children
}

fn has_vulkan_lib(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_string();
        entry.file_type().map(|t| t.is_file()).unwrap_or(false)
            && crate::drivers::is_vulkan_library_name(&name)
    })
}

fn find_driver_source(root: &Path) -> Option<PathBuf> {
    fn visit(dir: &Path, depth: usize) -> Option<PathBuf> {
        if has_vulkan_lib(dir) {
            return Some(dir.to_path_buf());
        }
        let lib = dir.join("lib");
        if lib.is_dir() && has_vulkan_lib(&lib) {
            return Some(dir.to_path_buf());
        }
        if depth == 0 {
            return None;
        }
        for child in child_dirs(dir) {
            if let Some(found) = visit(&child, depth - 1) {
                return Some(found);
            }
        }
        None
    }
    visit(root, 7)
}

fn is_runner_root(dir: &Path) -> bool {
    [
        "bin/wine",
        "bin/wine64",
        "wine",
        "wine64",
        "files/bin/wine",
        "files/bin/wine64",
        "dist/bin/wine",
        "dist/bin/wine64",
    ]
    .iter()
    .any(|candidate| dir.join(candidate).is_file())
}

fn find_runner_source(root: &Path) -> Option<PathBuf> {
    fn visit(dir: &Path, depth: usize) -> Option<PathBuf> {
        if is_runner_root(dir) {
            return Some(dir.to_path_buf());
        }
        if depth == 0 {
            return None;
        }
        for child in child_dirs(dir) {
            if let Some(found) = visit(&child, depth - 1) {
                return Some(found);
            }
        }
        None
    }
    visit(root, 7)
}

fn is_dxvk_root(dir: &Path) -> bool {
    dir.join("x64/d3d11.dll").is_file()
        || (dir.join("d3d11.dll").is_file() && dir.join("dxgi.dll").is_file())
}

fn find_dxvk_source(root: &Path) -> Option<PathBuf> {
    fn visit(dir: &Path, depth: usize) -> Option<PathBuf> {
        if is_dxvk_root(dir) {
            return Some(dir.to_path_buf());
        }
        if depth == 0 {
            return None;
        }
        for child in child_dirs(dir) {
            if let Some(found) = visit(&child, depth - 1) {
                return Some(found);
            }
        }
        None
    }
    visit(root, 7)
}

fn find_box64_binary(root: &Path) -> Option<PathBuf> {
    fn visit(dir: &Path, depth: usize, fallback: &mut Option<PathBuf>) -> Option<PathBuf> {
        let candidate = dir.join("box64");
        if candidate.is_file() {
            if dir.file_name().and_then(|n| n.to_str()) == Some("bin") {
                return Some(candidate);
            }
            if fallback.is_none() {
                *fallback = Some(candidate);
            }
        }
        if depth == 0 {
            return None;
        }
        for child in child_dirs(dir) {
            if let Some(found) = visit(&child, depth - 1, fallback) {
                return Some(found);
            }
        }
        None
    }

    let mut fallback = None;
    if let Some(found) = visit(root, 7, &mut fallback) {
        return Some(found);
    }
    fallback
}

fn find_cmake_root(root: &Path) -> Option<PathBuf> {
    fn visit(dir: &Path, depth: usize) -> Option<PathBuf> {
        if dir.join("CMakeLists.txt").is_file() {
            return Some(dir.to_path_buf());
        }
        if depth == 0 {
            return None;
        }
        for child in child_dirs(dir) {
            if let Some(found) = visit(&child, depth - 1) {
                return Some(found);
            }
        }
        None
    }
    visit(root, 7)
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

    fn release(tag: &str, assets: &[(&str, &str)]) -> String {
        let assets: Vec<serde_json::Value> = assets
            .iter()
            .map(|(name, url)| {
                serde_json::json!({
                    "name": name,
                    "browser_download_url": url,
                })
            })
            .collect();
        serde_json::json!({ "tag_name": tag, "assets": assets }).to_string()
    }

    fn source(repo: &str, kind: HubKind, asset: Option<&str>) -> HubSource {
        HubSource {
            name: repo.rsplit('/').next().unwrap_or(repo).to_string(),
            kind,
            repo: Some(repo.to_string()),
            url: None,
            asset: asset.map(str::to_string),
            description: None,
        }
    }

    fn install(tmp: &Path) -> DeckPaths {
        let paths = DeckPaths::new(tmp.join("deck"));
        paths.ensure_layout().unwrap();
        paths
    }

    #[test]
    fn parses_release_list_and_filters_profile_assets() {
        let json = serde_json::json!([
            {
                "tag_name": "11.23",
                "published_at": "2026-01-02T03:04:05Z",
                "assets": [
                    {
                        "name": "wine-11.23-amd64.tar.xz",
                        "browser_download_url": "https://e/wine.tar.xz",
                        "size": 1234
                    },
                    {
                        "name": "wine-11.23-amd64-wow64.tar.xz",
                        "browser_download_url": "https://e/wow64.tar.xz",
                        "size": 2345
                    },
                    {
                        "name": "wine-11.23-arm64.tar.xz",
                        "browser_download_url": "https://e/arm.tar.xz"
                    },
                    {
                        "name": "checksums.txt",
                        "browser_download_url": "https://e/checksums.txt"
                    }
                ]
            },
            {
                "tag_name": "11.22",
                "published_at": null,
                "assets": [
                    {
                        "name": "release-notes.txt",
                        "browser_download_url": "https://e/notes.txt"
                    }
                ]
            }
        ])
        .to_string();

        let versions = parse_repo_releases("Kron4ek/Wine-Builds", &json).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].tag, "11.23");
        assert_eq!(
            versions[0].published_at.as_deref(),
            Some("2026-01-02T03:04:05Z")
        );
        assert_eq!(versions[0].assets.len(), 2);
        assert_eq!(versions[0].assets[0].size, Some(1234));
        assert!(versions[0]
            .assets
            .iter()
            .all(|asset| asset.name.contains("amd64")));
    }

    #[test]
    fn generic_repo_keeps_archive_assets_and_drops_empty_releases() {
        let json = serde_json::json!([
            {
                "tag_name": "2.5.3",
                "assets": [
                    {
                        "name": "dxvk-2.5.3.tar.gz",
                        "browser_download_url": "https://e/dxvk.tar.gz",
                        "size": 10
                    },
                    {
                        "name": "checksums.txt",
                        "browser_download_url": "https://e/checksums.txt"
                    }
                ]
            },
            {
                "tag_name": "2.5.2",
                "assets": [
                    {
                        "name": "readme.md",
                        "browser_download_url": "https://e/readme.md"
                    }
                ]
            }
        ])
        .to_string();

        let versions = parse_repo_releases("doitsujin/dxvk", &json).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].assets.len(), 1);
        assert_eq!(versions[0].assets[0].name, "dxvk-2.5.3.tar.gz");
    }

    #[test]
    fn source_only_release_is_skipped() {
        let json = serde_json::json!([
            {
                "tag_name": "v1.0.0",
                "assets": [
                    {
                        "name": "Source code (zip)",
                        "browser_download_url": "https://e/source.zip"
                    },
                    {
                        "name": "Source code (tar.gz)",
                        "browser_download_url": "https://e/source.tar.gz"
                    }
                ]
            }
        ])
        .to_string();

        let versions = parse_repo_releases("someone/project", &json).unwrap();
        assert!(versions.is_empty());
    }

    #[test]
    fn box64_release_without_arm_asset_is_dropped_from_list() {
        let json = serde_json::json!([
            {
                "tag_name": "v0.3.6",
                "assets": [
                    {
                        "name": "box64-x86_64.tar.gz",
                        "browser_download_url": "https://e/x86.tar.gz"
                    }
                ]
            }
        ])
        .to_string();

        let versions = parse_repo_releases("ptitSeb/box64", &json).unwrap();
        assert!(versions.is_empty());
    }

    #[test]
    fn generic_repo_keeps_so_and_7z_assets() {
        let json = serde_json::json!([
            {
                "tag_name": "v2",
                "assets": [
                    {
                        "name": "libvulkan_freedreno.so",
                        "browser_download_url": "https://e/libvulkan_freedreno.so"
                    },
                    {
                        "name": "driver.7z",
                        "browser_download_url": "https://e/driver.7z"
                    },
                    {
                        "name": "Source code (zip)",
                        "browser_download_url": "https://e/source.zip"
                    }
                ]
            }
        ])
        .to_string();

        let versions = parse_repo_releases("someone/drivers", &json).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].assets.len(), 2);
    }

    #[test]
    fn fetch_source_releases_drops_empty_after_asset_filter() {
        let source = source("someone/project", HubKind::Runner, Some("arm64"));
        let versions = vec![
            ReleaseVersion {
                tag: "v1".to_string(),
                published_at: None,
                assets: vec![ReleaseAsset {
                    name: "tool-arm64.tar.gz".to_string(),
                    url: "https://e/arm.tar.gz".to_string(),
                    size: None,
                }],
            },
            ReleaseVersion {
                tag: "v2".to_string(),
                published_at: None,
                assets: vec![ReleaseAsset {
                    name: "tool-x86_64.tar.gz".to_string(),
                    url: "https://e/x86.tar.gz".to_string(),
                    size: None,
                }],
            },
            ReleaseVersion {
                tag: "v3".to_string(),
                published_at: None,
                assets: Vec::new(),
            },
        ];

        let filtered = apply_source_asset_filter(&source, versions);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].tag, "v1");
    }

    #[test]
    fn release_list_cache_round_trips_without_network() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = install(tmp.path());
        let repo = "cache-check/list-round-trip";
        let cached = vec![ReleaseVersion {
            tag: "v1".to_string(),
            published_at: Some("2026-01-01T00:00:00Z".to_string()),
            assets: vec![ReleaseAsset {
                name: "tool-arm64.tar.gz".to_string(),
                url: "https://e/arm.tar.gz".to_string(),
                size: Some(42),
            }],
        }];
        let path = cache_path(&paths, repo, 15);
        atomic_write(&path, serde_json::to_string(&cached).unwrap()).unwrap();

        let fetched = fetch_repo_releases_cached(&paths, repo, 15, false).unwrap();
        assert_eq!(fetched, cached);
    }

    #[test]
    fn release_json_cache_round_trips_without_network() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = install(tmp.path());
        let repo = "cache-check/json-round-trip";
        let raw = r#"{"tag_name":"v9.9","assets":[]}"#;
        let path = release_json_cache_path(&paths, repo, Some("v9.9"));
        atomic_write(&path, raw).unwrap();

        let fetched = fetch_release_json_cached(&paths, repo, Some("v9.9"), &mut |_| {}).unwrap();
        assert_eq!(fetched, raw);
    }

    #[test]
    fn exact_asset_selection_is_case_insensitive() {
        let json = release(
            "v26.1.0",
            &[
                ("checksums.txt", "https://e/checksums.txt"),
                ("turnip-android-aarch64.zip", "https://e/arm.zip"),
            ],
        );
        let (tag, url, name) = select_asset_by_name(&json, "TURNIP-ANDROID-AARCH64.ZIP").unwrap();
        assert_eq!(tag, "v26.1.0");
        assert_eq!(url, "https://e/arm.zip");
        assert_eq!(name, "turnip-android-aarch64.zip");
        assert!(matches!(
            select_asset_by_name(&json, "missing.zip").unwrap_err(),
            Error::Hub(_)
        ));
    }

    #[test]
    fn versioned_component_names_include_the_tag() {
        assert_eq!(
            versioned_component_name("Wine-Builds", "11.23"),
            "wine-builds-11.23"
        );
        assert_eq!(
            versioned_component_name("purple-turnip", "v26.1.0"),
            "purple-turnip-v26.1.0"
        );
        assert_eq!(versioned_component_name("DXVK", "2.5.3"), "dxvk-2.5.3");

        let long = versioned_component_name(&"x".repeat(80), &"y".repeat(80));
        assert!(long.len() <= 64);
        assert!(!long.is_empty());
        assert!(!long.ends_with('-'));
    }

    #[test]
    fn release_tag_fetch_encodes_url_characters() {
        assert_eq!(
            encode_tag("v1.0/foo bar#tag?x%y"),
            "v1.0%2Ffoo%20bar%23tag%3Fx%25y"
        );
        assert_eq!(encode_tag("v11.23"), "v11.23");
    }

    #[test]
    fn direct_url_source_rejects_a_requested_version() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = install(tmp.path());
        let direct = HubSource {
            name: "direct".to_string(),
            kind: HubKind::Runner,
            repo: None,
            url: Some("https://e/wine.tar.xz".to_string()),
            asset: None,
            description: None,
        };

        for (version, asset_name) in [(Some("v1"), None), (None, Some("wine.tar.xz"))] {
            match install_from_hub(&paths, &direct, version, asset_name, &mut |_| {}).unwrap_err() {
                Error::Hub(message) => assert_eq!(
                    message,
                    "version selection requires a GitHub repository source"
                ),
                other => panic!("unexpected error: {other}"),
            }
        }
    }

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
        assert_eq!(
            load_hub(&paths),
            HubConfig {
                sources: builtin_sources()
            }
        );
    }

    #[test]
    fn available_sources_keeps_builtins_and_appends_custom_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        let custom = HubSource {
            name: "my-runner".to_string(),
            kind: HubKind::Runner,
            repo: Some("me/my-runner".to_string()),
            url: None,
            asset: Some("arm64".to_string()),
            description: Some("custom".to_string()),
        };
        let config = HubConfig {
            // A builtin copy (same name and repo) must not be appended twice.
            sources: vec![builtin_sources()[0].clone(), custom.clone()],
        };
        save_hub(&paths, &config).unwrap();

        let sources = available_sources(&paths);
        let builtins = builtin_sources();
        assert_eq!(sources.len(), builtins.len() + 1);
        assert_eq!(&sources[..builtins.len()], builtins.as_slice());
        assert_eq!(sources.last(), Some(&custom));
    }

    #[test]
    fn builtins_cover_every_kind() {
        let sources = builtin_sources();
        for kind in [HubKind::Driver, HubKind::Runner, HubKind::Dxvk] {
            assert!(sources.iter().any(|source| source.kind == kind));
        }
    }

    #[test]
    fn builtins_ship_only_bionic_termux_sources() {
        let sources = builtin_sources();
        assert_eq!(sources.len(), 14);
        for (index, repo) in [
            "alexvorxx/hangover-termux",
            "wirawira941/box64-termux",
            "MrPurple666/purple-turnip",
            "sabamdarif/termux-desktop",
            "doitsujin/dxvk",
            "pythonlover02/DXVK-Sarek",
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(
                sources[index].repo.as_deref(),
                Some(*repo),
                "unexpected builtin at position {index}"
            );
        }
        for (name, repo) in [
            ("winhub-banner", "The412Banner/winlator-contents"),
            ("winhub-stevenmxz", "StevenMXZ/Winlator-Contents"),
            ("winhub-arihany", "Arihany/WinlatorWCPHub"),
            ("k11mch1-drivers", "K11MCH1/AdrenoToolsDrivers"),
            ("winnative-drivers", "WinNative-Emu/Drivers"),
            ("banners-turnip", "The412Banner/Banners-Turnip"),
            ("whitebelyash-drivers", "whitebelyash/AdrenoToolsDrivers"),
            ("stevenmxz-drivers", "StevenMXZ/Adreno-Tools-Drivers"),
        ] {
            let source = sources
                .iter()
                .find(|source| source.name == name)
                .unwrap_or_else(|| panic!("missing builtin {name}"));
            assert_eq!(
                source.repo.as_deref(),
                Some(repo),
                "unexpected repo for {name}"
            );
        }
        let catalogs: Vec<&HubSource> = sources
            .iter()
            .filter(|source| source_is_catalog(source))
            .collect();
        assert_eq!(catalogs.len(), 3);
        assert!(sources.iter().any(|source| {
            source.name == "winhub-banner"
                && source.url.as_deref()
                    == Some(
                        "https://raw.githubusercontent.com/The412Banner/winlator-contents/main/contents.json",
                    )
        }));
        assert!(sources.iter().any(|source| {
            source.name == "winhub-arihany"
                && source.url.as_deref()
                    == Some(
                        "https://raw.githubusercontent.com/Arihany/WinlatorWCPHub/main/pack.json",
                    )
        }));
        for repo in ["GameNative/proton-wine", "Kron4ek/Wine-Builds"] {
            assert!(
                !sources.iter().any(|source| source
                    .repo
                    .as_deref()
                    .map(|value| value.eq_ignore_ascii_case(repo))
                    .unwrap_or(false)),
                "unsupported builtin {repo} must not ship"
            );
        }
    }

    #[test]
    fn parses_winlator_contents_and_pack_json() {
        let entries = parse_catalog(
            r#"[
                {"type":"DXVK","verName":"1.10.3","verCode":"0","remoteUrl":"https://e/dxvk-1.10.3.wcp"},
                {"type":"Turnip","versionName":"25.1.0","versionCode":42,"downloadUrl":"https://e/turnip.zip","channel":"stable"},
                {"type":"DXVK","verName":"2.0","verCode":"1","versionName":"2.0-dup","versionCode":2,"category":"DXVK","remoteUrl":"https://e/dup.wcp","url":"https://e/dup2.wcp"},
                {"type":"Wine","verName":"missing","verCode":"1","remoteUrl":""},
                {"type":"Wine","verName":"ftp","verCode":"1","remoteUrl":"ftp://e/wine.wcp"}
            ]"#,
        )
        .unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].content_type, "DXVK");
        assert_eq!(entries[0].name, "1.10.3");
        assert_eq!(entries[0].version_code, "0");
        assert_eq!(entries[0].url, "https://e/dxvk-1.10.3.wcp");
        assert_eq!(entries[1].name, "25.1.0");
        assert_eq!(entries[1].version_code, "42");
        assert_eq!(entries[1].channel.as_deref(), Some("stable"));
        assert_eq!(entries[2].name, "2.0");
        assert_eq!(entries[2].version_code, "1");
        assert_eq!(entries[2].url, "https://e/dup.wcp");

        let serialized = serde_json::to_string(&entries).unwrap();
        assert_eq!(parse_catalog(&serialized).unwrap(), entries);

        for key in ["contents", "pack", "items"] {
            let wrapped = serde_json::json!({
                key: [
                    {"type": "D7VK", "verName": "1.0", "verCode": 7, "url": "https://e/d7vk.wcp"}
                ]
            })
            .to_string();
            let wrapped = parse_catalog(&wrapped).unwrap();
            assert_eq!(wrapped.len(), 1, "wrapper {key}");
            assert_eq!(wrapped[0].content_type, "D7VK");
            assert_eq!(wrapped[0].version_code, "7");
        }
    }

    #[test]
    fn catalog_category_matches_types() {
        assert_eq!(
            CatalogCategory::ALL.map(|category| category.label()),
            [
                "All",
                "GPU Drivers",
                "DXVK",
                "D7VK",
                "VKD3D",
                "Box64",
                "WOWBox64",
                "FEXCore",
                "Wine",
                "Proton"
            ]
        );
        assert!(CatalogCategory::All.matches_type("anything"));
        for kind in ["Turnip", "GPU", "Adreno", "driver"] {
            assert!(CatalogCategory::GpuDrivers.matches_type(kind), "{kind}");
        }
        assert!(CatalogCategory::Dxvk.matches_type("dxvk"));
        assert!(CatalogCategory::D7vk.matches_type("D7VK"));
        assert!(CatalogCategory::Vkd3d.matches_type("VKD3D"));
        assert!(CatalogCategory::Box64.matches_type("Box64"));
        assert!(CatalogCategory::WowBox64.matches_type("WOWBox64"));
        assert!(CatalogCategory::FexCore.matches_type("FEXCore"));
        assert!(CatalogCategory::Wine.matches_type("wine"));
        assert!(CatalogCategory::Proton.matches_type("Proton"));
        assert!(!CatalogCategory::Dxvk.matches_type("D7VK"));
        assert_eq!(CatalogCategory::from_type("DXVK"), CatalogCategory::Dxvk);
        assert_eq!(
            CatalogCategory::from_type("wowbox64"),
            CatalogCategory::WowBox64
        );
        assert_eq!(
            CatalogCategory::from_type("Turnip"),
            CatalogCategory::GpuDrivers
        );
        assert_eq!(CatalogCategory::from_type("unknown"), CatalogCategory::All);
    }

    #[test]
    fn filter_catalog_matches_query_and_category() {
        let entries = parse_catalog(
            r#"[
                {"type":"DXVK","verName":"2.4","remoteUrl":"https://e/a.wcp"},
                {"type":"DXVK","verName":"1.10.3","remoteUrl":"https://e/b.wcp"},
                {"type":"Turnip","verName":"25.1","remoteUrl":"https://e/c.zip"},
                {"type":"Wine","verName":"9.0","remoteUrl":"https://e/d.wcp"}
            ]"#,
        )
        .unwrap();

        let dxvk = filter_catalog(&entries, CatalogCategory::Dxvk, "");
        assert_eq!(dxvk.len(), 2);
        let matching = filter_catalog(&entries, CatalogCategory::All, "1.10");
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].name, "1.10.3");
        let by_type = filter_catalog(&entries, CatalogCategory::All, "turnip");
        assert_eq!(by_type.len(), 1);
        assert_eq!(by_type[0].name, "25.1");
        assert!(filter_catalog(&entries, CatalogCategory::Proton, "").is_empty());

        let releases = catalog_entries_to_releases(&matching);
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag, "1.10.3");
        assert_eq!(releases[0].assets[0].name, "b.wcp");
        assert_eq!(releases[0].assets[0].url, "https://e/b.wcp");
    }

    #[test]
    fn adreno_driver_scoring_rejects_linux_and_wayland_prefers_standard() {
        assert_eq!(
            profile_asset_score(SourceProfile::AdrenoDriver, "turnip-v25-linux.zip"),
            None
        );
        assert_eq!(
            profile_asset_score(SourceProfile::AdrenoDriver, "turnip-v25-source.zip"),
            None
        );
        assert!(profile_asset_score(SourceProfile::AdrenoDriver, "turnip-v25-glibc.zip").is_none());
        assert!(
            profile_asset_score(SourceProfile::AdrenoDriver, "turnip-v25-symbols.zip").is_none()
        );
        assert_eq!(
            source_profile("K11MCH1/AdrenoToolsDrivers"),
            SourceProfile::AdrenoDriver
        );

        let banners = release(
            "v25.1",
            &[
                ("Turnip-v25.1.0-Linux.zip", "https://e/linux.zip"),
                ("Turnip-v25.1.0-Wayland.zip", "https://e/wayland.zip"),
                ("Turnip-v25.1.0-A8xx.zip", "https://e/a8xx.zip"),
            ],
        );
        let (_, url, name) = select_source_asset(
            &source(
                "The412Banner/Banners-Turnip",
                HubKind::Driver,
                Some("Turnip"),
            ),
            &banners,
        )
        .unwrap()
        .unwrap();
        assert_eq!(name, "Turnip-v25.1.0-A8xx.zip");
        assert_eq!(url, "https://e/a8xx.zip");

        let standard = release(
            "v25.1",
            &[
                ("Turnip-v25.1.0-Wayland.zip", "https://e/wayland.zip"),
                ("Turnip-v25.1.0-standard.zip", "https://e/standard.zip"),
            ],
        );
        let (_, _, name) = select_source_asset(
            &source(
                "The412Banner/Banners-Turnip",
                HubKind::Driver,
                Some("Turnip"),
            ),
            &standard,
        )
        .unwrap()
        .unwrap();
        assert_eq!(name, "Turnip-v25.1.0-standard.zip");

        let winnative = release(
            "v1",
            &[
                ("WN-Turnip-25.1-Linux.zip", "https://e/linux.zip"),
                ("WN-Turnip-25.1-A7xx.zip", "https://e/a7xx.zip"),
            ],
        );
        let (_, _, name) = select_source_asset(
            &source("WinNative-Emu/Drivers", HubKind::Driver, Some("Turnip")),
            &winnative,
        )
        .unwrap()
        .unwrap();
        assert_eq!(name, "WN-Turnip-25.1-A7xx.zip");

        // Generic profile still accepts .wcp and .zip without arm64 in the name.
        let generic = release(
            "v1",
            &[
                ("runner-android.wcp", "https://e/android.wcp"),
                ("runner-x86_64.zip", "https://e/x86.zip"),
            ],
        );
        let selected =
            select_source_asset(&source("someone/project", HubKind::Runner, None), &generic)
                .unwrap()
                .unwrap();
        assert!(selected.2 == "runner-android.wcp" || selected.2 == "runner-x86_64.zip");
    }

    #[test]
    fn catalog_sources_are_detected() {
        let by_url = HubSource {
            name: "custom".to_string(),
            kind: HubKind::Dxvk,
            repo: None,
            url: Some("https://example.test/LIST.JSON?raw=1".to_string()),
            asset: None,
            description: None,
        };
        assert!(source_is_catalog(&by_url));

        let by_repo = HubSource {
            name: "known".to_string(),
            kind: HubKind::Dxvk,
            repo: Some("The412Banner/winlator-contents".to_string()),
            url: None,
            asset: None,
            description: None,
        };
        assert!(source_is_catalog(&by_repo));

        let direct = HubSource {
            name: "direct".to_string(),
            kind: HubKind::Runner,
            repo: None,
            url: Some("https://example.test/wine.tar.xz".to_string()),
            asset: None,
            description: None,
        };
        assert!(!source_is_catalog(&direct));

        let release = source("doitsujin/dxvk", HubKind::Dxvk, None);
        assert!(!source_is_catalog(&release));
    }

    #[test]
    fn catalog_cached_releases_round_trip_without_network() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = install(tmp.path());
        let catalog_source = HubSource {
            name: "cached-catalog-test".to_string(),
            kind: HubKind::Dxvk,
            repo: None,
            url: Some("https://example.test/contents.json".to_string()),
            asset: None,
            description: None,
        };
        let raw = r#"[
            {"type":"DXVK","verName":"2.5","verCode":"1","remoteUrl":"https://e/dxvk-2.5.wcp"},
            {"type":"Turnip","verName":"25.1","verCode":"2","remoteUrl":"https://e/turnip-25.1.zip"}
        ]"#;
        let path = catalog_cache_path(&paths, &catalog_source);
        atomic_write(&path, raw).unwrap();

        let releases = fetch_source_releases_cached(&paths, &catalog_source, 10, false).unwrap();
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].tag, "2.5");
        assert_eq!(releases[0].assets[0].name, "dxvk-2.5.wcp");
        assert_eq!(releases[1].tag, "25.1");

        let clipped = fetch_source_releases_cached(
            &paths,
            &HubSource {
                asset: Some("turnip".to_string()),
                ..catalog_source
            },
            10,
            false,
        )
        .unwrap();
        assert_eq!(clipped.len(), 1);
        assert_eq!(clipped[0].tag, "25.1");
    }

    #[test]
    fn builtins_keep_only_the_termux_hangover_runner() {
        let sources = builtin_sources();
        assert!(sources.iter().any(|source| source
            .repo
            .as_deref()
            .map(|repo| repo.eq_ignore_ascii_case("alexvorxx/hangover-termux"))
            .unwrap_or(false)));
        assert!(!sources.iter().any(|source| source
            .repo
            .as_deref()
            .map(|repo| repo.eq_ignore_ascii_case("AndreRH/hangover"))
            .unwrap_or(false)));
    }

    #[test]
    fn builtins_include_ready_box64_termux() {
        let sources = builtin_sources();
        let source = sources
            .iter()
            .find(|source| source.name == "box64-termux")
            .expect("missing box64-termux builtin");
        assert_eq!(source.kind, HubKind::Runner);
        assert_eq!(source.repo.as_deref(), Some("wirawira941/box64-termux"));
        assert_eq!(source.asset.as_deref(), Some("termux_arm64"));
        assert_eq!(
            source_profile("wirawira941/box64-termux"),
            SourceProfile::Box64
        );
        assert_eq!(source_profile("ptitSeb/box64"), SourceProfile::Box64);
    }

    #[test]
    fn box64_termux_selects_the_arm64_tarball() {
        let json = release(
            "v0.4.5-termux.1",
            &[
                (
                    "box64_0.4.5_termux_aarch64.tar.gz",
                    "https://e/aarch64.tar.gz",
                ),
                ("box64_0.4.5_termux_arm64.tar.gz", "https://e/arm64.tar.gz"),
                ("box64_0.4.5_termux_arm64.deb", "https://e/arm64.deb"),
            ],
        );
        let source = HubSource {
            name: "box64-termux".to_string(),
            kind: HubKind::Runner,
            repo: Some("wirawira941/box64-termux".to_string()),
            url: None,
            asset: Some("termux_arm64".to_string()),
            description: None,
        };
        let (tag, url, name) = select_source_asset(&source, &json).unwrap().unwrap();
        assert_eq!(tag, "v0.4.5-termux.1");
        assert_eq!(name, "box64_0.4.5_termux_arm64.tar.gz");
        assert_eq!(url, "https://e/arm64.tar.gz");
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
    fn purple_turnip_prefers_arm_zip_over_x86_and_source() {
        let json = release(
            "v1",
            &[
                ("turnip-x86_64.zip", "https://e/x86.zip"),
                ("turnip-source.tar.gz", "https://e/source.tar.gz"),
                ("turnip-android-aarch64.adpkg", "https://e/arm.adpkg"),
                ("turnip-driver-android-aarch64.zip", "https://e/arm.zip"),
            ],
        );
        let (tag, url, name) = select_source_asset(
            &source("MrPurple666/purple-turnip", HubKind::Driver, Some("turnip")),
            &json,
        )
        .unwrap()
        .unwrap();
        assert_eq!(tag, "v1");
        assert_eq!(name, "turnip-driver-android-aarch64.zip");
        assert_eq!(url, "https://e/arm.zip");
    }

    #[test]
    fn termux_desktop_prefers_arm_mesa_freedreno() {
        let json = release(
            "v2",
            &[
                ("mesa-freedreno-x86_64.tar.xz", "https://e/x86.tar.xz"),
                ("mesa-freedreno-aarch64.tar.xz", "https://e/tar.tar.xz"),
                ("mesa-freedreno-aarch64.deb", "https://e/arm.deb"),
            ],
        );
        let (_, _, name) = select_source_asset(
            &source(
                "sabamdarif/termux-desktop",
                HubKind::Driver,
                Some("mesa-freedreno"),
            ),
            &json,
        )
        .unwrap()
        .unwrap();
        assert_eq!(name, "mesa-freedreno-aarch64.deb");
    }

    #[test]
    fn proton_wine_requires_arm64ec() {
        let json = release(
            "v3",
            &[
                ("proton-arm64ec-9.0.tar.xz", "https://e/arm.tar.xz"),
                ("proton-arm64ec-9.0.wcp.xz", "https://e/arm.wcp.xz"),
                ("proton-x86_64-9.0.wcp.xz", "https://e/x86.wcp.xz"),
            ],
        );
        let (_, url, name) = select_source_asset(
            &source("GameNative/proton-wine", HubKind::Runner, Some("arm64ec")),
            &json,
        )
        .unwrap()
        .unwrap();
        assert_eq!(name, "proton-arm64ec-9.0.wcp.xz");
        assert_eq!(url, "https://e/arm.wcp.xz");
    }

    #[test]
    fn hangover_termux_prefers_arm64() {
        let json = release(
            "v4",
            &[
                ("hangover-x86_64.tar.gz", "https://e/x86.tar.gz"),
                ("hangover-arm64.tar.gz", "https://e/arm.tar.gz"),
            ],
        );
        let (_, _, name) = select_source_asset(
            &source(
                "alexvorxx/hangover-termux",
                HubKind::Runner,
                Some("hangover"),
            ),
            &json,
        )
        .unwrap()
        .unwrap();
        assert_eq!(name, "hangover-arm64.tar.gz");
    }

    #[test]
    fn hangover_termux_accepts_real_bionic_asset() {
        let json = release(
            "v9.22",
            &[(
                "wine_hangover_9.22_bionic_build_patched.tar.xz",
                "https://e/bionic.tar.xz",
            )],
        );
        let (_, url, name) = select_source_asset(
            &source(
                "alexvorxx/hangover-termux",
                HubKind::Runner,
                Some("hangover"),
            ),
            &json,
        )
        .unwrap()
        .unwrap();
        assert_eq!(name, "wine_hangover_9.22_bionic_build_patched.tar.xz");
        assert_eq!(url, "https://e/bionic.tar.xz");
    }

    #[test]
    fn wine_builds_prefers_amd64_wow64() {
        let json = release(
            "v5",
            &[
                ("wine-9.0-amd64.tar.xz", "https://e/plain.tar.xz"),
                ("wine-9.0-amd64-wow64.tar.xz", "https://e/wow64.tar.xz"),
            ],
        );
        let (_, _, name) = select_source_asset(
            &source("Kron4ek/Wine-Builds", HubKind::Runner, Some("amd64")),
            &json,
        )
        .unwrap()
        .unwrap();
        assert_eq!(name, "wine-9.0-amd64-wow64.tar.xz");
    }

    #[test]
    fn dxvk_sarek_rejects_vkd3d_and_text() {
        let json = release(
            "v6",
            &[
                ("dxvk-sarek-README.txt", "https://e/readme.txt"),
                ("vkd3d-sarek.tar.gz", "https://e/vkd3d.tar.gz"),
                ("dxvk-sarek-1.0.tar.gz", "https://e/dxvk.tar.gz"),
            ],
        );
        let (_, _, name) = select_source_asset(
            &source("pythonlover02/DXVK-Sarek", HubKind::Dxvk, Some("sarek")),
            &json,
        )
        .unwrap()
        .unwrap();
        assert_eq!(name, "dxvk-sarek-1.0.tar.gz");
    }

    #[test]
    fn box64_selects_arm64_or_falls_back() {
        let json = release(
            "v7",
            &[
                ("box64-x86_64.tar.gz", "https://e/x86.tar.gz"),
                ("box64-aarch64.tar.gz", "https://e/arm.tar.gz"),
            ],
        );
        let (_, _, name) =
            select_source_asset(&source("ptitSeb/box64", HubKind::Runner, None), &json)
                .unwrap()
                .unwrap();
        assert_eq!(name, "box64-aarch64.tar.gz");

        let x86_only = release("v8", &[("box64-x86_64.tar.gz", "https://e/x86.tar.gz")]);
        assert!(
            select_source_asset(&source("ptitSeb/box64", HubKind::Runner, None), &x86_only)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn box64_tarball_fallback_reads_tarball_url() {
        let json = r#"{
            "tag_name": "v0.3.6",
            "assets": [{"name": "box64-x86_64.tar.gz", "browser_download_url": "https://e/x86.tar.gz"}],
            "tarball_url": "https://api.github.com/repos/ptitSeb/box64/tarball/v0.3.6"
        }"#;
        assert!(
            select_source_asset(&source("ptitSeb/box64", HubKind::Runner, None), json)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            release_tarball_url(json).unwrap(),
            "https://api.github.com/repos/ptitSeb/box64/tarball/v0.3.6"
        );
        assert_eq!(release_tag(json).unwrap(), "v0.3.6");
    }

    #[test]
    fn archive_suffix_recognises_supported_formats() {
        assert_eq!(archive_suffix("foo.tar.zst"), Some(".tar.zst"));
        assert_eq!(archive_suffix("FOO.ZIP"), Some(".zip"));
        assert_eq!(archive_suffix("foo.adpkg"), Some(".adpkg"));
        assert_eq!(archive_suffix("foo.wcp"), Some(".wcp"));
        assert_eq!(archive_suffix("foo.wcp.xz"), Some(".wcp.xz"));
        assert_eq!(archive_suffix("foo.tar.bz2"), Some(".tar.bz2"));
        assert_eq!(archive_suffix("foo.tar"), Some(".tar"));
        assert_eq!(archive_suffix("foo.dmg"), None);
    }

    #[test]
    fn extracts_fake_adpkg_zip_by_magic() {
        if which("zip").is_none() || which("unzip").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        fs::create_dir_all(work.join("pkg")).unwrap();
        fs::write(work.join("pkg/hello.txt"), b"hi").unwrap();

        let archive = tmp.path().join("driver.adpkg");
        let status = Command::new("zip")
            .args(["-qr"])
            .arg(&archive)
            .arg("pkg")
            .current_dir(&work)
            .status()
            .unwrap();
        assert!(status.success());

        let destination = tmp.path().join("out");
        extract_hub_archive(&archive, &destination).unwrap();
        assert!(destination.join("pkg/hello.txt").is_file());

        let leftovers = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".hub-extract")
            })
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn finds_runner_under_files_bin() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let runner = root.join("deep");
        fs::create_dir_all(runner.join("files/bin")).unwrap();
        fs::write(runner.join("files/bin/wine"), b"#!/bin/sh\n").unwrap();
        assert_eq!(find_runner_source(&root), Some(runner));
    }

    #[test]
    fn finds_driver_under_lib() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let driver = root.join("turnip");
        fs::create_dir_all(driver.join("lib")).unwrap();
        fs::write(driver.join("lib/libvulkan_freedreno.so"), b"ELF").unwrap();
        assert_eq!(find_driver_source(&root), Some(driver));
    }

    #[test]
    fn finds_adrenotools_driver_at_archive_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let driver = root.join("Qualcomm_840_adpkg");
        fs::create_dir_all(&driver).unwrap();
        fs::write(driver.join("meta.json"), b"{}").unwrap();
        fs::write(driver.join("vulkan.adreno.so"), b"ELF").unwrap();
        fs::write(driver.join("notadreno_utils.so"), b"ELF").unwrap();
        assert_eq!(find_driver_source(&root), Some(driver));
    }

    #[test]
    fn finds_dxvk_under_x64() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let dxvk = root.join("release");
        fs::create_dir_all(dxvk.join("x64")).unwrap();
        fs::write(dxvk.join("x64/d3d11.dll"), b"MZ").unwrap();
        assert_eq!(find_dxvk_source(&root), Some(dxvk));
    }

    #[test]
    fn finds_box64_binary_preferring_bin() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir_all(root.join("tool/bin")).unwrap();
        fs::write(root.join("box64"), b"bin").unwrap();
        let preferred = root.join("tool/bin/box64");
        fs::write(&preferred, b"bin").unwrap();
        assert_eq!(find_box64_binary(&root), Some(preferred));
    }

    #[test]
    fn installs_driver_into_lib_with_icd() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = install(tmp.path());
        let root = tmp.path().join("root");
        let driver = root.join("turnip");
        fs::create_dir_all(driver.join("lib")).unwrap();
        fs::write(driver.join("lib/libvulkan_freedreno.so"), b"ELF").unwrap();

        let installed = install_from_tree(
            &paths,
            &root,
            Some("MyTurnip"),
            Some(HubKind::Driver),
            "x",
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(installed.kind, HubKind::Driver);
        assert_eq!(installed.name, "MyTurnip");
        assert!(paths
            .drivers_dir()
            .join("MyTurnip/lib/libvulkan_freedreno.so")
            .is_file());
        assert!(paths.drivers_dir().join("MyTurnip/icd.json").is_file());
    }

    #[test]
    fn parses_cmake_progress_percent_lines() {
        assert_eq!(parse_cmake_percent("[  7%] Building C object"), Some(7));
        assert_eq!(parse_cmake_percent("[ 42%] Building C object"), Some(42));
        assert_eq!(
            parse_cmake_percent("[100%] Linking C executable"),
            Some(100)
        );
        assert_eq!(parse_cmake_percent("   [  0%] Generating"), Some(0));
        assert_eq!(parse_cmake_percent("Building C object"), None);
        assert_eq!(parse_cmake_percent("[abc%] broken"), None);
        assert_eq!(parse_cmake_percent("[101%] broken"), None);
    }

    #[test]
    fn download_reporter_keeps_last_speed_without_byte_delta() {
        let mut emitted = Vec::new();
        {
            let mut sink = |progress: DownloadProgress| emitted.push(progress.speed_bps);
            let mut reporter = DownloadReporter::new("item", &mut sink);
            reporter.update(0, None, true);
            assert_eq!(reporter.last_speed, 0);

            // Simulate a prior emit that measured a real speed, then force an
            // update with no new bytes.
            reporter.last_speed = 12_345;
            reporter.last_bytes = 1_024;
            reporter.update(1_024, None, true);
            assert_eq!(reporter.last_speed, 12_345);
        }
        assert_eq!(emitted, vec![0, 12_345]);
    }

    #[test]
    fn download_snapshot_reads_target_and_headers() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("download.bin");
        let header = tmp.path().join("download.bin.headers");
        assert_eq!(read_download_snapshot(&target, &header), (0, None));

        fs::write(&target, b"12345").unwrap();
        fs::write(&header, "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n").unwrap();
        assert_eq!(read_download_snapshot(&target, &header), (5, Some(10)));
    }

    #[test]
    fn parses_last_content_length_across_redirects() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("headers.txt");
        fs::write(
            &path,
            "HTTP/1.1 302 Found\r\ncontent-length: 0\r\nLocation: https://e/final\r\n\r\n\
             HTTP/1.1 200 OK\r\nContent-Length: 12345\r\n\r\n",
        )
        .unwrap();
        assert_eq!(parse_content_length(&path), Some(12345));
        assert_eq!(parse_content_length(&tmp.path().join("missing.txt")), None);
    }
}
