//! Remote Hub: a small catalogue of well-known GitHub projects that ship
//! drivers, Wine runners and DXVK / VKD3D-Proton builds.
//!
//! The catalogue lives in `hub.toml`. Downloading resolves a release asset,
//! fetches it with `curl`, then reuses the discovery helpers to extract and
//! import it. Tests never touch the network.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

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

/// A component that was downloaded and installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledComponent {
    pub kind: HubKind,
    pub name: String,
    pub path: PathBuf,
}

/// How a repository's release assets should be filtered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceProfile {
    PurpleTurnip,
    TermuxDesktop,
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
        "gamenative/proton-wine" => SourceProfile::ProtonWine,
        "alexvorxx/hangover-termux" => SourceProfile::HangoverTermux,
        "kron4ek/wine-builds" => SourceProfile::WineBuilds,
        "pythonlover02/dxvk-sarek" => SourceProfile::DxvkSarek,
        "ptitseb/box64" => SourceProfile::Box64,
        _ => SourceProfile::Generic,
    }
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
            name: "proton-wine".to_string(),
            kind: HubKind::Runner,
            repo: Some("GameNative/proton-wine".to_string()),
            url: None,
            asset: Some("arm64ec".to_string()),
            description: Some("ARM64EC Proton/Wine builds".to_string()),
        },
        HubSource {
            name: "hangover-termux".to_string(),
            kind: HubKind::Runner,
            repo: Some("alexvorxx/hangover-termux".to_string()),
            url: None,
            asset: Some("hangover".to_string()),
            description: Some("Native Hangover Wine for Termux Bionic (no proot)".to_string()),
        },
        HubSource {
            name: "wine-builds".to_string(),
            kind: HubKind::Runner,
            repo: Some("Kron4ek/Wine-Builds".to_string()),
            url: None,
            asset: Some("amd64".to_string()),
            description: Some("Wine Staging/Proton amd64 builds for Box64".to_string()),
        },
        HubSource {
            name: "dxvk-sarek".to_string(),
            kind: HubKind::Dxvk,
            repo: Some("pythonlover02/DXVK-Sarek".to_string()),
            url: None,
            asset: Some("sarek".to_string()),
            description: Some("Lightweight DXVK-Sarek for Vulkan 1.1/1.2".to_string()),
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

    if source_profile(repo) == SourceProfile::Box64 {
        return download_box64(paths, source, repo, log);
    }

    let release = fetch_release_json(repo, log)?;
    let (tag, url, asset) = select_source_asset(source, &release)?
        .ok_or_else(|| Error::Hub(format!("no release asset for hub source '{}'", source.name)))?;
    log(&format!("selected {asset} ({tag})"));
    download_url(paths, &url, Some(&source.name), Some(source.kind), log)
}

/// Box64: use a prebuilt ARM64 binary when one is published, else build from
/// the release tarball.
fn download_box64(
    paths: &DeckPaths,
    source: &HubSource,
    repo: &str,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    let release = fetch_release_json(repo, log)?;
    if let Some((tag, url, asset)) = select_source_asset(source, &release)? {
        log(&format!("selected {asset} ({tag})"));
        return install_box64_archive(paths, &url, &asset, &tag, log);
    }

    let tag = release_tag(&release)?;
    log("no ARM64 box64 asset published; building from source");
    build_box64(paths, &release, &tag, log)
}

fn install_box64_archive(
    paths: &DeckPaths,
    url: &str,
    asset: &str,
    tag: &str,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    let (download_path, extract_dir) =
        fetch_and_extract(paths, url, &format!("box64-{}", sanitize_name(tag)), log)?;
    let result = (|| {
        let binary = find_box64_binary(&extract_dir)
            .ok_or_else(|| Error::Hub(format!("no box64 binary found in {asset}")))?;
        install_box64_binary(paths, &binary, tag)
    })();
    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_file(&download_path);
    result
}

/// Build Box64 from the GitHub source tarball with the Termux CMake flags.
fn build_box64(
    paths: &DeckPaths,
    release_json: &str,
    tag: &str,
    log: &mut dyn FnMut(&str),
) -> Result<InstalledComponent> {
    if which("cmake").is_none() {
        return Err(Error::Hub("cmake not found on PATH".to_string()));
    }
    let tarball = release_tarball_url(release_json)?;
    paths.ensure_layout()?;

    let stamp = format!("{}-{}", std::process::id(), sanitize_name(tag));
    let download_path = paths
        .cache_dir()
        .join(format!("box64-source-{stamp}.tar.gz"));
    let _ = fs::remove_file(&download_path);
    log(&format!("downloading {tarball}"));
    curl_download(&tarball, &download_path)?;

    let extract_dir = paths.cache_dir().join(format!("box64-source-{stamp}"));
    let _ = fs::remove_dir_all(&extract_dir);

    let result = (|| {
        extract_hub_archive(&download_path, &extract_dir)?;
        let source_dir = find_cmake_root(&extract_dir).ok_or_else(|| {
            Error::Hub("no CMakeLists.txt found in box64 source tarball".to_string())
        })?;
        let jobs = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .to_string();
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
        run_logged(
            "cmake",
            &[
                "--build".to_string(),
                "build".to_string(),
                format!("-j{jobs}"),
            ],
            &source_dir,
            log,
        )?;
        let binary = find_box64_binary(&source_dir.join("build"))
            .ok_or_else(|| Error::Hub("no box64 binary found after build".to_string()))?;
        install_box64_binary(paths, &binary, tag)
    })();

    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_file(&download_path);
    result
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

/// Download a direct archive URL, extract it and install the first component.
pub fn download_url(
    paths: &DeckPaths,
    url: &str,
    name_hint: Option<&str>,
    kind_hint: Option<HubKind>,
    log: &mut dyn FnMut(&str),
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
    let download_name = sanitize_name(name_hint.unwrap_or(stem));
    let (download_path, extract_dir) = fetch_and_extract(paths, url, &download_name, log)?;

    let result = install_from_tree(paths, &extract_dir, name_hint, kind_hint, &file_name, log);

    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_file(&download_path);
    result
}

/// Download and extract an archive into a cache directory.
fn fetch_and_extract(
    paths: &DeckPaths,
    url: &str,
    name_hint: &str,
    log: &mut dyn FnMut(&str),
) -> Result<(PathBuf, PathBuf)> {
    paths.ensure_layout()?;
    let file_name = url_file_name(url);
    let suffix = archive_suffix(&file_name).ok_or_else(|| {
        Error::Hub(format!(
            "download URL does not point at a supported archive: {file_name}"
        ))
    })?;

    let download_name = sanitize_name(name_hint);
    let download_path = paths.cache_dir().join(format!(
        "download-{}-{}{}",
        download_name,
        std::process::id(),
        suffix
    ));
    let _ = fs::remove_file(&download_path);

    log(&format!("downloading {url}"));
    curl_download(url, &download_path)?;
    log(&format!("downloaded {}", download_path.display()));

    let extract_dir =
        paths
            .cache_dir()
            .join(format!("extract-{}-{}", download_name, std::process::id()));
    let _ = fs::remove_dir_all(&extract_dir);
    extract_hub_archive(&download_path, &extract_dir)?;
    Ok((download_path, extract_dir))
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

/// Resolve a source-specific asset, or `None` when a profile (Box64) has no
/// matching binary and should fall back to building from source.
fn select_source_asset(
    source: &HubSource,
    release_json: &str,
) -> Result<Option<(String, String, String)>> {
    let profile = source_profile(source.repo.as_deref().unwrap_or(""));
    if profile == SourceProfile::Generic {
        let (tag, url, name) = select_asset(release_json, source.asset.as_deref(), source.kind)?;
        return Ok(Some((tag, url, name)));
    }

    let (tag, assets) = parse_release(release_json)?;
    let filter = source.asset.as_deref().map(|f| f.to_ascii_lowercase());
    let mut best: Option<(i32, String, String)> = None;
    for (name, url) in assets {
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
        None => Err(Error::Hub(format!(
            "no release asset for hub source '{}'",
            source.name
        ))),
    }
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

/// Score an asset for a specific source profile. `name` must be lowercase.
///
/// `None` means the asset is a hard exclusion.
fn profile_asset_score(profile: SourceProfile, name: &str) -> Option<i32> {
    if archive_suffix(name).is_none() {
        return None;
    }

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
            && name.starts_with("libvulkan_")
            && name.ends_with(".so")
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
        assert!(sources.iter().any(|source| source
            .repo
            .as_deref()
            .map(|repo| repo.contains("AdrenoToolsDrivers"))
            .unwrap_or(false)));
    }

    #[test]
    fn builtins_include_requested_sources() {
        let sources = builtin_sources();
        for repo in [
            "MrPurple666/purple-turnip",
            "sabamdarif/termux-desktop",
            "GameNative/proton-wine",
            "alexvorxx/hangover-termux",
            "Kron4ek/Wine-Builds",
            "pythonlover02/DXVK-Sarek",
            "doitsujin/dxvk",
            "ptitSeb/box64",
        ] {
            assert!(
                sources.iter().any(|source| source
                    .repo
                    .as_deref()
                    .map(|value| value.eq_ignore_ascii_case(repo))
                    .unwrap_or(false)),
                "missing builtin {repo}"
            );
        }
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
}
