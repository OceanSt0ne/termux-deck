//! The `tdeck` binary: environment-aware launcher frontend and commands.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use tdeck_core::bootstrap::system_runner_status;
use tdeck_core::config::{load_games_report, save_game};
use tdeck_core::containers::{create_container, load_container, scan_containers};
use tdeck_core::drivers::{import_driver, scan_drivers};
use tdeck_core::hub::{
    available_sources, download_url, fetch_repo_releases_cached, fetch_source_releases_cached,
    install_from_hub, HubKind, HubSource,
};
use tdeck_core::paths::prefix_dir;
use tdeck_core::runners::{find_box64, resolve, scan_all_runner_info, system_wine_candidates, which};
use tdeck_core::session::detect;
use tdeck_core::{
    kill_container, launch_container_desktop_with, launch_container_tool_with,
    launch_game_with_x11_backend, run_ad_hoc_exe_with, set_container_defaults,
    set_container_runner, test_driver_icd, ContainerDefaults, ContainerLaunchOptions, ContainerTool,
    DeckPaths, GameConfig, SessionMode, WineArch, X11Backend, VERSION,
};

#[derive(Debug, Parser)]
#[command(
    name = "tdeck",
    version,
    about = "Native game launcher for Termux",
    long_about = "TermuxDeck runs Windows games through Wine/Proton with isolated \
                  graphics drivers and per-game Wine containers. Without a subcommand it \
                  opens the TUI outside a display session and the native imgui window inside \
                  Wayland or X11. `tdeck hub` lists the catalogue, shows release tags for a \
                  source and installs drivers, Wine runners and DXVK builds; pin one with \
                  `--version <tag>` or `--asset <name>`."
)]
struct Cli {
    /// Override the data root (default: ~/.local/share/termux-deck)
    #[arg(long, global = true, value_name = "DIR")]
    root: Option<PathBuf>,

    /// Force the terminal interface
    #[arg(long, global = true, conflicts_with = "gui")]
    tui: bool,

    /// Force the native imgui window (requires --features sdl2)
    #[arg(long, global = true)]
    gui: bool,

    /// Internal: run only the native GUI window (used by the isolated worker)
    #[arg(long, global = true, hide = true)]
    gui_worker: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Launch one game profile without opening an interface
    Run {
        /// Profile id (the file name without .toml)
        game_id: String,
        /// External X11 client for Wayland launches
        #[arg(
            long,
            value_name = "auto|termux-x11-extra|termux-x11",
            value_parser = parse_x11_backend
        )]
        x11_backend: Option<X11Backend>,
    },
    /// Create the data layout and a default Wine container
    Init {
        /// Also write an example game profile
        #[arg(long)]
        sample: bool,
    },
    /// Copy an isolated driver into drivers/<name> and generate icd.json
    ImportDriver {
        /// Driver name, e.g. turnip-25
        name: String,
        /// Directory containing libvulkan_*.so (or a directory with lib/)
        #[arg(value_name = "DIR")]
        source: PathBuf,
        /// Replace an existing driver
        #[arg(long)]
        force: bool,
    },
    /// Print every game profile
    List,
    /// Show detected session, components and environment
    Doctor,
    /// Remove leftover test containers and test game profiles
    Clean {
        /// Only list what would be removed
        #[arg(long)]
        dry_run: bool,
    },
    /// Launch the terminal cockpit directly
    Tui,
    /// Check host runtime dependencies and optionally install them
    Deps {
        /// Install missing host packages with pkg/apt
        #[arg(long)]
        repair: bool,
    },
    /// Manage isolated Wine containers
    Container {
        #[command(subcommand)]
        action: ContainerCommand,
    },
    /// List available Wine/Proton runners
    Runners,
    /// List drivers or smoke-test one driver's Vulkan stack
    Driver {
        #[command(subcommand)]
        action: DriverCommand,
    },
    /// List, inspect and install drivers, Wine runners and DXVK builds
    Hub {
        #[command(subcommand)]
        action: HubCommand,
    },
}

#[derive(Debug, Subcommand)]
enum DriverCommand {
    /// Check the ICD manifest, Vulkan library and vulkaninfo for a driver
    Test { name: String },
    /// Print every driver with its kind
    List,
}

#[derive(Debug, Subcommand)]
enum HubCommand {
    /// Print every available hub source
    List,
    /// Print release tags and assets for a hub source or owner/repo
    Versions {
        /// Source name or owner/repo
        id_or_repo: String,
    },
    /// Download and install one hub source
    Install {
        /// Source name, owner/repo, or direct archive URL
        id_or_repo: String,
        /// Component kind; required for direct URLs and uncatalogued owner/repo sources
        #[arg(long, value_parser = ["driver","runner","dxvk"])]
        kind: Option<String>,
        /// Release tag to install, e.g. 11.23 or v26.1.0
        #[arg(long, value_name = "TAG")]
        version: Option<String>,
        /// Exact release asset name to download
        #[arg(long, value_name = "NAME")]
        asset: Option<String>,
    },
}

#[derive(Debug, Args)]
struct LaunchFlags {
    #[arg(long, value_name = "NAME")]
    runner: Option<String>,
    #[arg(long, value_name = "NAME")]
    driver: Option<String>,
    #[arg(long, value_name = "NAME")]
    dxvk: Option<String>,
    #[arg(long, value_name = "WxH")]
    resolution: Option<String>,
    /// External X11 client for Wayland launches
    #[arg(
        long,
        value_name = "auto|termux-x11-extra|termux-x11",
        value_parser = parse_x11_backend
    )]
    x11_backend: Option<X11Backend>,
}

impl LaunchFlags {
    fn options(&self) -> ContainerLaunchOptions {
        ContainerLaunchOptions {
            runner: self.runner.clone(),
            driver: self.driver.clone(),
            dxvk: self.dxvk.clone(),
            resolution: self.resolution.clone(),
            x11_backend: self.x11_backend,
            extra_env: BTreeMap::new(),
        }
    }
}

#[derive(Debug)]
struct X11BackendParseError(String);

impl std::fmt::Display for X11BackendParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for X11BackendParseError {}

fn parse_x11_backend(value: &str) -> std::result::Result<X11Backend, X11BackendParseError> {
    value.parse::<X11Backend>().map_err(X11BackendParseError)
}

#[derive(Debug, Subcommand)]
enum ContainerCommand {
    /// List containers with their defaults and game counts
    List,
    /// Open a container's virtual desktop
    Desktop {
        name: String,
        #[command(flatten)]
        launch: LaunchFlags,
    },
    /// Run one Wine built-in program in a container
    Tool {
        name: String,
        #[arg(value_name = "TOOL", value_parser = ["winefile","winecfg","regedit","cmd"])]
        tool: String,
        #[command(flatten)]
        launch: LaunchFlags,
    },
    /// Run an ad-hoc .exe inside a container
    Exe {
        name: String,
        #[arg(value_name = "EXE")]
        exe: PathBuf,
        #[command(flatten)]
        launch: LaunchFlags,
    },
    /// Stop a container's Wine processes
    Kill { name: String },
    /// Create a container
    Create {
        name: String,
        #[arg(long, default_value = "win64", value_parser = ["win64","win32"])]
        arch: String,
        #[arg(long, value_name = "NAME")]
        runner: Option<String>,
        #[arg(long, value_name = "NAME")]
        driver: Option<String>,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("tdeck: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<u8> {
    let cli = Cli::parse();
    let paths = match cli.root {
        Some(root) => DeckPaths::new(root),
        None => DeckPaths::discover()?,
    };
    tdeck_core::auto_bootstrap(&paths)?;

    if cli.gui_worker {
        return match tdeck_gui::run(paths) {
            Ok(()) => Ok(0),
            Err(err) => {
                eprintln!("tdeck: GUI worker failed: {err}");
                Ok(1)
            }
        };
    }

    match cli.command {
        Some(Command::Run {
            game_id,
            x11_backend,
        }) => run_game(&paths, &game_id, x11_backend),
        Some(Command::Init { sample }) => init(&paths, sample),
        Some(Command::ImportDriver {
            name,
            source,
            force,
        }) => import(&paths, &name, &source, force),
        Some(Command::List) => list(&paths),
        Some(Command::Doctor) => doctor(&paths),
        Some(Command::Clean { dry_run }) => clean(&paths, dry_run),
        Some(Command::Tui) => {
            // `tdeck tui` stays attached to the current terminal: never spawn
            // Termux:X11 or a GUI worker here.
            tdeck_tui::run(paths)?;
            Ok(0)
        }
        Some(Command::Deps { repair }) => deps(&paths, repair),
        Some(Command::Container { action }) => match action {
            ContainerCommand::List => container_list(&paths),
            ContainerCommand::Desktop { name, launch } => container_desktop(&paths, &name, &launch),
            ContainerCommand::Tool { name, tool, launch } => {
                container_tool(&paths, &name, &tool, &launch)
            }
            ContainerCommand::Exe { name, exe, launch } => {
                container_exe(&paths, &name, &exe, &launch)
            }
            ContainerCommand::Kill { name } => container_kill(&paths, &name),
            ContainerCommand::Create {
                name,
                arch,
                runner,
                driver,
            } => container_create(&paths, &name, &arch, runner.as_deref(), driver.as_deref()),
        },
        Some(Command::Runners) => runners_command(&paths),
        Some(Command::Driver { action }) => driver_command(&paths, action),
        Some(Command::Hub { action }) => match action {
            HubCommand::List => hub_list(&paths),
            HubCommand::Versions { id_or_repo } => hub_versions(&paths, &id_or_repo),
            HubCommand::Install {
                id_or_repo,
                kind,
                version,
                asset,
            } => hub_install(
                &paths,
                &id_or_repo,
                kind.as_deref(),
                version.as_deref(),
                asset.as_deref(),
            ),
        },
        None => frontend(paths, cli.tui, cli.gui),
    }
}

fn init(paths: &DeckPaths, sample: bool) -> Result<u8> {
    paths.ensure_layout()?;
    let container = create_container(paths, "default", WineArch::Win64)?;
    println!("TermuxDeck {VERSION}");
    println!("root: {}", paths.root().display());
    println!(
        "  drivers/     {}",
        paths.drivers_dir().display()
    );
    println!("  runners/     {}", paths.runners_dir().display());
    println!("  dxvk/        {}", paths.dxvk_dir().display());
    println!(
        "  containers/  {} (default -> {})",
        paths.containers_dir().display(),
        container.path.display()
    );
    println!("  games/       {}", paths.games_dir().display());

    if sample {
        let path = tdeck_core::config::game_path(&paths.games_dir(), "example");
        if path.exists() {
            println!("sample profile already exists: {}", path.display());
        } else {
            let mut game = GameConfig::sample("example");
            game.title = "Example Game".into();
            game.container = "default".into();
            game.executable = "C:/Games/example.exe".into();
            game.description = Some(
                "Replace executable and driver, then delete this comment.".into(),
            );
            save_game(&paths.games_dir(), &game)?;
            println!("sample profile: {}", path.display());
        }
    }
    Ok(0)
}

fn import(paths: &DeckPaths, name: &str, source: &Path, force: bool) -> Result<u8> {
    let profile = import_driver(paths, name, source, force)
        .with_context(|| format!("import driver '{name}' from {}", source.display()))?;
    println!(
        "imported {} ({}) -> {}",
        profile.name,
        profile.kind.as_str(),
        profile.path.display()
    );
    println!("icd manifest: {}", profile.icd_path.display());
    if let Some(lib) = &profile.vulkan_lib {
        println!("vulkan library: {lib}");
    }
    Ok(0)
}

fn list(paths: &DeckPaths) -> Result<u8> {
    let (games, errors) = load_games_report(&paths.games_dir());
    for (path, err) in &errors {
        eprintln!("warning: {}: {err}", path.display());
    }
    if games.is_empty() {
        println!("no games in {}", paths.games_dir().display());
    }
    for game in &games {
        println!(
            "{:<24} {:<32} container={} driver={} dxvk={} {}",
            game.id,
            game.title,
            game.container,
            game.driver,
            game.dxvk.as_deref().unwrap_or("-"),
            game.resolution
        );
    }
    Ok(if errors.is_empty() { 0 } else { 2 })
}

fn container_list(paths: &DeckPaths) -> Result<u8> {
    let (games, errors) = load_games_report(&paths.games_dir());
    for (path, err) in &errors {
        eprintln!("warning: {}: {err}", path.display());
    }
    let containers = scan_containers(paths, &games);
    if containers.is_empty() {
        println!("no containers in {}", paths.containers_dir().display());
    } else {
        println!(
            "{:<20} {:<6} {:<10} {:<10} {:<12} GAMES",
            "NAME", "ARCH", "DRIVER", "RUNNER", "RESOLUTION"
        );
        for container in &containers {
            println!(
                "{:<20} {:<6} {:<10} {:<10} {:<12} {}",
                container.name,
                container.arch.as_str(),
                container.default_driver.as_deref().unwrap_or("system"),
                container.default_runner.as_deref().unwrap_or("wine"),
                container
                    .default_resolution
                    .as_deref()
                    .unwrap_or("1280x720"),
                container.game_count
            );
        }
    }
    Ok(if errors.is_empty() { 0 } else { 2 })
}

fn container_desktop(paths: &DeckPaths, name: &str, flags: &LaunchFlags) -> Result<u8> {
    let session = detect();
    eprintln!(
        "tdeck: session {} — container '{name}' desktop",
        session.mode.label()
    );
    let options = flags.options();
    let mut log = |line: &str| println!("{line}");
    let status = launch_container_desktop_with(paths, name, &session, &options, &mut log)?;
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}

fn container_tool(paths: &DeckPaths, name: &str, tool: &str, flags: &LaunchFlags) -> Result<u8> {
    let tool: ContainerTool = match tool {
        "winefile" => ContainerTool::FileManager,
        "winecfg" => ContainerTool::WineCfg,
        "regedit" => ContainerTool::Regedit,
        "cmd" => ContainerTool::Cmd,
        other => bail!("unknown tool '{other}'"),
    };
    let session = detect();
    eprintln!(
        "tdeck: session {} — container '{name}' tool {}",
        session.mode.label(),
        tool.command()
    );
    let options = flags.options();
    let mut log = |line: &str| println!("{line}");
    let status = launch_container_tool_with(paths, name, tool, &session, &options, &mut log)?;
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}

fn container_exe(
    paths: &DeckPaths,
    name: &str,
    exe: &Path,
    flags: &LaunchFlags,
) -> Result<u8> {
    let session = detect();
    eprintln!(
        "tdeck: session {} — container '{name}' exe {}",
        session.mode.label(),
        exe.display()
    );
    let options = flags.options();
    let mut log = |line: &str| println!("{line}");
    let status = run_ad_hoc_exe_with(paths, name, exe, &session, &options, &mut log)?;
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}

fn container_kill(paths: &DeckPaths, name: &str) -> Result<u8> {
    kill_container(paths, name)?;
    println!("container '{name}': wineserver -k sent");
    Ok(0)
}

fn container_create(
    paths: &DeckPaths,
    name: &str,
    arch: &str,
    runner: Option<&str>,
    driver: Option<&str>,
) -> Result<u8> {
    let arch = match arch {
        "win64" => WineArch::Win64,
        "win32" => WineArch::Win32,
        other => bail!("unknown arch '{other}'"),
    };
    if paths.containers_dir().join(name).exists() {
        bail!("container '{name}' already exists");
    }
    if let Some(runner) = runner {
        resolve(paths, runner).with_context(|| format!("runner '{runner}' is not available"))?;
    }
    create_container(paths, name, arch)?;
    if let Some(runner) = runner {
        set_container_runner(paths, name, Some(runner))?;
    }
    if let Some(driver) = driver {
        let info = load_container(paths, name)?;
        let mut defaults = ContainerDefaults::from_info(&info);
        defaults.driver = Some(driver.to_string());
        set_container_defaults(paths, name, &defaults)?;
    }
    let info = load_container(paths, name)?;
    println!(
        "created container '{name}' (arch={}, runner={}, driver={})",
        info.arch.as_str(),
        info.default_runner.as_deref().unwrap_or("wine"),
        info.default_driver.as_deref().unwrap_or("system")
    );
    println!("path: {}", info.path.display());
    Ok(0)
}

fn hub_list(paths: &DeckPaths) -> Result<u8> {
    let sources = available_sources(paths);
    if sources.is_empty() {
        println!("no hub sources available");
        return Ok(0);
    }
    println!(
        "{:<24} {:<8} {:<40} DESCRIPTION",
        "NAME", "KIND", "REPO/URL"
    );
    for source in &sources {
        let location = source
            .repo
            .as_deref()
            .or(source.url.as_deref())
            .unwrap_or("-");
        println!(
            "{:<24} {:<8} {:<40} {}",
            source.name,
            hub_kind_label(source.kind),
            location,
            source.description.as_deref().unwrap_or("-")
        );
    }
    println!("{} source(s)", sources.len());
    Ok(0)
}

fn hub_versions(paths: &DeckPaths, query: &str) -> Result<u8> {
    let query = query.trim();
    if query.is_empty() {
        bail!("hub source is empty; run `tdeck hub list` to see available sources");
    }
    let sources = available_sources(paths);

    let (label, versions) = if let Some(source) = find_hub_source(&sources, query) {
        let versions = fetch_source_releases_cached(paths, source, 15, false)
            .with_context(|| format!("list hub releases for '{}'", source.name))?;
        (source.name.clone(), versions)
    } else if is_hub_repo(query) {
        let repo = query.trim_end_matches('/');
        let versions = fetch_repo_releases_cached(paths, repo, 15, false)
            .with_context(|| format!("list GitHub releases for '{repo}'"))?;
        (repo.to_string(), versions)
    } else {
        bail!("unknown hub source '{query}'; run `tdeck hub list` to see available sources");
    };

    if versions.is_empty() {
        println!("no releases found for {label}");
        return Ok(0);
    }

    println!("{label}: {} release(s)", versions.len());
    for version in &versions {
        match version.published_at.as_deref() {
            Some(published) => println!(
                "{}  {}",
                version.tag,
                published.split('T').next().unwrap_or(published)
            ),
            None => println!("{}", version.tag),
        }
        if version.assets.is_empty() {
            println!("  (source build)");
        } else {
            for asset in &version.assets {
                println!("  {}", asset.name);
            }
        }
    }
    Ok(0)
}

fn hub_install(
    paths: &DeckPaths,
    query: &str,
    kind_override: Option<&str>,
    version: Option<&str>,
    asset: Option<&str>,
) -> Result<u8> {
    let query = query.trim();
    if query.is_empty() {
        bail!("hub source is empty; run `tdeck hub list` to see available sources");
    }
    let kind_override = kind_override.map(parse_hub_kind).transpose()?;
    let sources = available_sources(paths);
    let mut log = |line: &str| println!("{line}");

    let installed = if let Some(source) = find_hub_source(&sources, query) {
        let mut source = source.clone();
        if let Some(kind) = kind_override {
            source.kind = kind;
        }
        install_from_hub(paths, &source, version, asset, &mut log)
            .with_context(|| format!("install hub source '{}'", source.name))?
    } else if is_hub_url(query) {
        if version.is_some() || asset.is_some() {
            bail!("version selection requires a GitHub repository source");
        }
        let kind = kind_override
            .ok_or_else(|| anyhow::anyhow!("direct URLs need --kind driver|runner|dxvk"))?;
        download_url(paths, query, None, Some(kind), &mut log)
            .with_context(|| format!("install hub URL {query}"))?
    } else if query.contains('/') {
        let kind = kind_override.ok_or_else(|| {
            anyhow::anyhow!("'{query}' is not in the hub catalogue; pass --kind driver|runner|dxvk")
        })?;
        let name = repo_name(query)
            .ok_or_else(|| anyhow::anyhow!("'{query}' has no repository name"))?
            .to_string();
        let source = HubSource {
            name,
            kind,
            repo: Some(query.to_string()),
            url: None,
            asset: None,
            description: None,
        };
        install_from_hub(paths, &source, version, asset, &mut log)
            .with_context(|| format!("install hub repo '{query}'"))?
    } else {
        bail!("unknown hub source '{query}'; run `tdeck hub list` to see available sources");
    };

    println!(
        "installed {} '{}' -> {}",
        hub_kind_label(installed.kind),
        installed.name,
        installed.path.display()
    );
    Ok(0)
}

fn find_hub_source<'a>(sources: &'a [HubSource], query: &str) -> Option<&'a HubSource> {
    sources
        .iter()
        .find(|source| source.name.eq_ignore_ascii_case(query))
        .or_else(|| {
            sources.iter().find(|source| {
                source
                    .repo
                    .as_deref()
                    .map(|repo| repo.eq_ignore_ascii_case(query))
                    .unwrap_or(false)
            })
        })
}

fn is_hub_repo(query: &str) -> bool {
    let trimmed = query.trim_end_matches('/');
    !trimmed.is_empty()
        && !trimmed.contains("://")
        && !trimmed.starts_with('/')
        && trimmed.matches('/').count() == 1
}

fn is_hub_url(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn repo_name(repo: &str) -> Option<&str> {
    repo.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
}

fn parse_hub_kind(value: &str) -> Result<HubKind> {
    match value.to_ascii_lowercase().as_str() {
        "driver" => Ok(HubKind::Driver),
        "runner" => Ok(HubKind::Runner),
        "dxvk" => Ok(HubKind::Dxvk),
        other => bail!("unknown hub kind '{other}'; use driver, runner or dxvk"),
    }
}

fn hub_kind_label(kind: HubKind) -> &'static str {
    match kind {
        HubKind::Driver => "driver",
        HubKind::Runner => "runner",
        HubKind::Dxvk => "dxvk",
    }
}

fn driver_command(paths: &DeckPaths, action: DriverCommand) -> Result<u8> {
    match action {
        DriverCommand::Test { name } => driver_test(paths, &name),
        DriverCommand::List => driver_list(paths),
    }
}

fn driver_test(paths: &DeckPaths, name: &str) -> Result<u8> {
    let report = test_driver_icd(paths, name)?;
    println!("driver:      {}", report.name);
    println!(
        "status:      {}",
        if report.ok { "ok" } else { "fail" }
    );
    println!(
        "icd:         {}",
        if report.icd_ok { "ok" } else { "fail" }
    );
    println!(
        "library:     {}",
        if report.library_ok { "ok" } else { "fail" }
    );
    println!(
        "vulkaninfo:  {}",
        if report.vulkaninfo_ok { "ok" } else { "fail" }
    );
    match report.exit_code {
        Some(code) => println!("exit code:   {code}"),
        None => println!("exit code:   -"),
    }
    println!("message:     {}", report.message);
    if !report.output.is_empty() {
        println!("output:");
        println!("{}", report.output);
    }
    Ok(if report.ok { 0 } else { 1 })
}

fn driver_list(paths: &DeckPaths) -> Result<u8> {
    let drivers = scan_drivers(&paths.drivers_dir());
    if drivers.is_empty() {
        println!("no drivers in {}", paths.drivers_dir().display());
        return Ok(0);
    }
    println!("{:<24} KIND", "NAME");
    for driver in &drivers {
        println!("{:<24} {}", driver.name, driver.kind.as_str());
    }
    Ok(0)
}

fn runners_command(paths: &DeckPaths) -> Result<u8> {
    for alias in ["wine", "proton"] {
        println!(
            "{alias:<10} {}",
            which(alias)
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "not found".to_string())
        );
    }

    let runners = scan_all_runner_info(paths);
    println!("{:<24} {:<8} WINESERVER", "NAME", "KIND");
    for info in &runners {
        println!(
            "{:<24} {:<8} {}",
            info.name,
            info.kind.as_str(),
            info.wineserver
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "-".to_string())
        );
    }
    if let Some(box64) = find_box64(paths) {
        println!("{:<14}{}", "box64", box64.display());
    }
    println!("{} runner(s)", runners.len());
    println!("hint: use --runner <name> with tdeck container desktop/tool");
    Ok(0)
}

fn run_game(paths: &DeckPaths, game_id: &str, x11_backend: Option<X11Backend>) -> Result<u8> {
    let session = detect();
    eprintln!(
        "tdeck: session {} — launching {}",
        session.mode.label(),
        game_id
    );
    let mut log = |line: &str| println!("{line}");
    let status = launch_game_with_x11_backend(paths, game_id, &session, x11_backend, &mut log)?;
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrontendPlan {
    /// Run the TUI directly on the current terminal (explicit `--tui` or no display).
    DirectTui,
    /// Native GUI not compiled in; report and fall back to the TUI.
    GuiUnavailableTui,
    /// Spawn an isolated `--gui-worker` subprocess (terminal stdout).
    SpawnGuiWorker,
    /// Run the GUI in-process (stdout is not a terminal).
    InProcessGui,
}

fn frontend_plan(
    force_tui: bool,
    wants_gui: bool,
    backend_available: bool,
    stdout_is_terminal: bool,
) -> FrontendPlan {
    if force_tui || !wants_gui {
        FrontendPlan::DirectTui
    } else if !backend_available {
        FrontendPlan::GuiUnavailableTui
    } else if stdout_is_terminal {
        FrontendPlan::SpawnGuiWorker
    } else {
        FrontendPlan::InProcessGui
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuiFailureAction {
    FallbackToTui,
    PropagateError,
}

fn gui_failure_action(force_gui: bool) -> GuiFailureAction {
    if force_gui {
        GuiFailureAction::PropagateError
    } else {
        GuiFailureAction::FallbackToTui
    }
}

fn worker_command_args(root: &Path) -> Vec<OsString> {
    vec![
        OsString::from("--root"),
        root.as_os_str().to_os_string(),
        OsString::from("--gui-worker"),
    ]
}

fn describe_exit_status(status: &std::process::ExitStatus) -> String {
    if let Some(code) = status.code() {
        return format!("exit code {code}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!("signal {signal}");
        }
    }
    status.to_string()
}

fn spawn_gui_worker(paths: &DeckPaths) -> Result<std::process::ExitStatus> {
    let exe = std::env::current_exe().context("resolve current executable for GUI worker")?;
    let status = std::process::Command::new(exe)
        .args(worker_command_args(paths.root()))
        .status()
        .context("spawn GUI worker")?;
    Ok(status)
}

fn frontend(paths: DeckPaths, force_tui: bool, force_gui: bool) -> Result<u8> {
    let session = detect();

    if force_tui {
        eprintln!("tdeck: TUI (session {})", session.mode.label());
        tdeck_tui::run(paths)?;
        return Ok(0);
    }

    if force_gui && !session.mode.is_graphical() {
        anyhow::bail!(
            "--gui needs a live Wayland or X11 session (detected {})",
            session.mode.label()
        );
    }

    let wants_gui = force_gui || session.mode.is_graphical();
    let stdout_is_terminal = std::io::stdout().is_terminal();
    let plan = frontend_plan(
        force_tui,
        wants_gui,
        tdeck_gui::BACKEND_AVAILABLE,
        stdout_is_terminal,
    );

    match plan {
        FrontendPlan::DirectTui => {}
        FrontendPlan::GuiUnavailableTui => {
            eprintln!(
                "tdeck: native GUI not compiled in; rebuild with \
                 `pkg install sdl2` and `cargo build --release --features sdl2`"
            );
        }
        FrontendPlan::SpawnGuiWorker => {
            eprintln!("tdeck: GUI (session {})", session.mode.label());
            let failure = match spawn_gui_worker(&paths) {
                Ok(status) if status.success() => return Ok(0),
                Ok(status) => {
                    let detail = describe_exit_status(&status);
                    eprintln!("tdeck: GUI worker exited with {detail}");
                    detail
                }
                Err(err) => {
                    eprintln!("tdeck: GUI worker could not be started: {err:#}");
                    format!("{err:#}")
                }
            };
            if gui_failure_action(force_gui) == GuiFailureAction::PropagateError {
                bail!("GUI worker failed ({failure})");
            }
            eprintln!("tdeck: GUI worker failed, falling back to TUI: {failure}");
        }
        FrontendPlan::InProcessGui => {
            eprintln!("tdeck: GUI (session {})", session.mode.label());
            match tdeck_gui::run(paths.clone()) {
                Ok(()) => return Ok(0),
                Err(err) if force_gui => return Err(err.into()),
                Err(err) => eprintln!("tdeck: GUI failed, falling back to TUI: {err}"),
            }
        }
    }

    eprintln!("tdeck: TUI (session {})", session.mode.label());
    tdeck_tui::run(paths)?;
    Ok(0)
}

fn deps(paths: &DeckPaths, repair: bool) -> Result<u8> {
    let report = tdeck_core::bootstrap::ensure_system_deps(paths, repair);
    println!("runtime deps");
    for (label, value) in report.lines() {
        println!("  {label:<14} {value}");
    }
    if !report.installed.is_empty() {
        println!("installed: {}", report.installed.join(" "));
    }
    Ok(if report.all_ok() || !report.installed.is_empty() {
        0
    } else {
        2
    })
}

fn clean(paths: &DeckPaths, dry_run: bool) -> Result<u8> {
    let report = if dry_run {
        tdeck_core::preview_test_artifacts(paths)?
    } else {
        tdeck_core::clean_test_artifacts(paths)?
    };
    let action = if dry_run { "would remove" } else { "removed" };
    let mut count = 0usize;
    if !report.containers.is_empty() {
        println!(
            "{action} {} container(s): {}",
            report.containers.len(),
            report.containers.join(", ")
        );
        count += report.containers.len();
    }
    if !report.games.is_empty() {
        println!(
            "{action} {} game profile(s): {}",
            report.games.len(),
            report.games.join(", ")
        );
        count += report.games.len();
    }
    if count == 0 {
        println!("nothing to clean");
    } else if dry_run {
        println!("dry run: no files removed");
    }
    Ok(0)
}

fn display_dri3_status_line(display: &str, xwayland: bool, dri3: Option<bool>) -> String {
    if xwayland || dri3 == Some(false) {
        let detail = if xwayland {
            "missing (Xwayland)"
        } else {
            "missing"
        };
        format!("display DRI3: {detail} — launches will fall back to Termux:X11")
    } else if dri3 == Some(true) {
        format!("display DRI3: ok (display {display})")
    } else {
        format!("display DRI3: unknown (display {display})")
    }
}

fn doctor(paths: &DeckPaths) -> Result<u8> {
    let session = detect();
    let (games, errors) = load_games_report(&paths.games_dir());
    let drivers = scan_drivers(&paths.drivers_dir());
    let containers = scan_containers(paths, &games);

    println!("TermuxDeck {VERSION}");
    println!("root          {}", paths.root().display());
    println!(
        "session       {}{}",
        session.mode.label(),
        match session.mode {
            SessionMode::Wayland => format!(
                " ({})",
                session
                    .wayland_socket
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            ),
            SessionMode::X11 => format!(
                " (display {})",
                session.display.as_deref().unwrap_or(":0")
            ),
            SessionMode::Terminal => " (no live display; TUI only)".to_string(),
        }
    );
    if session.mode == SessionMode::Terminal {
        println!(
            "{:<13} desktop/tool/game launches start Termux:X11 automatically (termux-x11-extra preferred)",
            "display"
        );
    }
    if let Some(display) = session
        .display
        .clone()
        .or_else(|| std::env::var("DISPLAY").ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        let xwayland = tdeck_core::x11::display_is_xwayland(&display);
        let dri3 = tdeck_core::x11::probe_display_dri3(&display);
        println!("{}", display_dri3_status_line(&display, xwayland, dri3));
    }
    println!("runtime dir   {}", session.runtime_dir.display());
    println!("gui backend   {}", if tdeck_gui::BACKEND_AVAILABLE {
        "sdl2 + GLES compiled"
    } else {
        "not compiled (cargo build --features sdl2)"
    });
    println!("games         {} ({} errors)", games.len(), errors.len());
    println!("drivers       {}", drivers.len());
    println!("containers    {}", containers.len());
    println!("runners       {}", scan_all_runner_info(paths).len());
    println!(
        "{:<13} {}",
        "vulkaninfo",
        which("vulkaninfo")
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "not found".to_string())
    );
    let system_runners = system_wine_candidates();
    println!("system runners");
    if system_runners.is_empty() {
        println!("  (none)");
    }
    for candidate in &system_runners {
        println!(
            "  {:<16} wine={} wineserver={}",
            candidate.name,
            candidate.wine.display(),
            candidate
                .wineserver
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "-".to_string())
        );
    }
    for (label, backend) in [
        ("x11 extra", X11Backend::TermuxX11Extra),
        ("x11 standard", X11Backend::TermuxX11),
    ] {
        println!(
            "{:<13} {}",
            label,
            backend
                .binary_path()
                .map(|path| format!("found: {}", path.display()))
                .unwrap_or_else(|| "not found".to_string())
        );
    }
    for tool in ["wine", "wineserver", "FEXInterpreter", "am"] {
        println!(
            "{:<13} {}",
            tool,
            which(tool)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not found".to_string())
        );
    }
    println!(
        "{:<13} {}",
        "box64",
        find_box64(paths)
            .or_else(|| which("box64"))
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".to_string())
    );
    let runner = system_runner_status(paths);
    println!(
        "{:<13} {}",
        "x11-repo",
        if runner.x11_repo {
            "installed"
        } else {
            "not installed"
        }
    );
    println!(
        "{:<13} {}",
        "tur-repo",
        if runner.tur_repo {
            "installed"
        } else {
            "not installed"
        }
    );
    if let Some(hint) = runner.install_hint() {
        println!("{:<13} {}", "hint", hint);
        println!(
            "{:<13} tdeck hub install hangover-termux && tdeck hub install box64-termux",
            "no-pkg"
        );
    }
    println!("runtime deps");
    for (label, value) in tdeck_core::system_deps::report_lines() {
        println!("  {label:<14} {value}");
    }
    let shmem = prefix_dir().join("lib/libandroid-shmem.so");
    println!(
        "{:<13} {}",
        "shmem",
        if shmem.is_file() {
            format!("present: {}", shmem.display())
        } else {
            "not found".to_string()
        }
    );
    println!(
        "/dev/shm      {}",
        if std::path::Path::new("/dev/shm").is_dir() {
            "present"
        } else {
            "absent (Termux uses $PREFIX/tmp)"
        }
    );

    for (path, err) in &errors {
        eprintln!("warning: {}: {err}", path.display());
    }
    Ok(if errors.is_empty() { 0 } else { 2 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_explicit_frontends() {
        let cli = Cli::try_parse_from(["tdeck", "--tui"]).unwrap();
        assert!(cli.tui);
        assert!(!cli.gui);
        let cli = Cli::try_parse_from(["tdeck", "--gui"]).unwrap();
        assert!(cli.gui);
    }

    #[test]
    fn tui_and_gui_conflict() {
        assert!(Cli::try_parse_from(["tdeck", "--tui", "--gui"]).is_err());
    }

    #[test]
    fn tui_subcommand_parses() {
        let cli = Cli::try_parse_from(["tdeck", "tui"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Tui)));
    }

    #[test]
    fn gui_worker_flag_is_hidden_and_parses() {
        let cli = Cli::try_parse_from(["tdeck", "--gui-worker"]).unwrap();
        assert!(cli.gui_worker);
        assert!(!cli.tui);
        assert!(!cli.gui);

        let command = Cli::command();
        let arg = command
            .get_arguments()
            .find(|arg| arg.get_long() == Some("gui-worker"))
            .expect("gui-worker flag is defined");
        assert!(arg.is_hide_set(), "--gui-worker must stay hidden");

        // Global flag, so it does not conflict with frontend flags or subcommands.
        assert!(Cli::try_parse_from(["tdeck", "--gui-worker", "--tui"]).is_ok());
        assert!(Cli::try_parse_from(["tdeck", "--gui-worker", "--gui"]).is_ok());
        assert!(Cli::try_parse_from(["tdeck", "tui", "--gui-worker"]).is_ok());
    }

    #[test]
    fn worker_command_args_include_root_and_worker_flag() {
        assert_eq!(
            worker_command_args(Path::new("/tmp/deck root")),
            vec![
                OsString::from("--root"),
                OsString::from("/tmp/deck root"),
                OsString::from("--gui-worker"),
            ]
        );
    }

    #[test]
    fn frontend_plan_covers_spawn_in_process_and_tui_paths() {
        // Terminal stdout + graphical session: isolate the GUI in a worker.
        assert_eq!(
            frontend_plan(false, true, true, true),
            FrontendPlan::SpawnGuiWorker
        );
        // Non-terminal stdout keeps the in-process behavior.
        assert_eq!(
            frontend_plan(false, true, true, false),
            FrontendPlan::InProcessGui
        );
        // Explicit --tui always runs the TUI directly on the current terminal.
        assert_eq!(
            frontend_plan(true, true, true, true),
            FrontendPlan::DirectTui
        );
        assert_eq!(
            frontend_plan(true, false, true, true),
            FrontendPlan::DirectTui
        );
        // No GUI wanted: TUI.
        assert_eq!(
            frontend_plan(false, false, true, true),
            FrontendPlan::DirectTui
        );
        // GUI backend not compiled in.
        assert_eq!(
            frontend_plan(false, true, false, true),
            FrontendPlan::GuiUnavailableTui
        );
    }

    #[test]
    fn gui_worker_failure_falls_back_only_for_auto_launch() {
        assert_eq!(gui_failure_action(false), GuiFailureAction::FallbackToTui);
        assert_eq!(gui_failure_action(true), GuiFailureAction::PropagateError);
    }

    #[cfg(unix)]
    #[test]
    fn describe_exit_status_reports_code_and_signal() {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            describe_exit_status(&std::process::ExitStatus::from_raw(1 << 8)),
            "exit code 1"
        );
        assert_eq!(
            describe_exit_status(&std::process::ExitStatus::from_raw(11)),
            "signal 11"
        );
    }

    #[test]
    fn deps_subcommand_parses() {
        let cli = Cli::try_parse_from(["tdeck", "deps"]).unwrap();
        match cli.command {
            Some(Command::Deps { repair }) => assert!(!repair),
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from(["tdeck", "deps", "--repair"]).unwrap();
        match cli.command {
            Some(Command::Deps { repair }) => assert!(repair),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_run_import_and_root() {
        let cli = Cli::try_parse_from(["tdeck", "--root", "/tmp/deck", "run", "witcher3"]).unwrap();
        assert_eq!(cli.root, Some(PathBuf::from("/tmp/deck")));
        match cli.command {
            Some(Command::Run {
                game_id,
                x11_backend,
            }) => {
                assert_eq!(game_id, "witcher3");
                assert!(x11_backend.is_none());
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from([
            "tdeck",
            "import-driver",
            "turnip",
            "/tmp/incoming",
            "--force",
        ])
        .unwrap();
        match cli.command {
            Some(Command::ImportDriver { name, force, .. }) => {
                assert_eq!(name, "turnip");
                assert!(force);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_x11_backend_flags() {
        let cli = Cli::try_parse_from([
            "tdeck",
            "run",
            "witcher3",
            "--x11-backend",
            "termux-x11-extra",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Run {
                game_id,
                x11_backend,
            }) => {
                assert_eq!(game_id, "witcher3");
                assert_eq!(x11_backend, Some(X11Backend::TermuxX11Extra));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        assert!(
            Cli::try_parse_from(["tdeck", "run", "witcher3", "--x11-backend", "system"]).is_err()
        );
        assert!(Cli::try_parse_from([
            "tdeck",
            "container",
            "desktop",
            "default",
            "--x11-backend",
            "system",
        ])
        .is_err());
    }

    #[test]
    fn parses_container_commands_and_runners() {
        let cli = Cli::try_parse_from(["tdeck", "container", "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Container {
                action: ContainerCommand::List
            })
        ));

        let cli = Cli::try_parse_from([
            "tdeck",
            "container",
            "desktop",
            "default",
            "--runner",
            "proton",
            "--driver",
            "turnip",
            "--dxvk",
            "2.5",
            "--resolution",
            "800x600",
            "--x11-backend",
            "auto",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Container {
                action: ContainerCommand::Desktop { name, launch },
            }) => {
                assert_eq!(name, "default");
                let options = launch.options();
                assert_eq!(options.runner.as_deref(), Some("proton"));
                assert_eq!(options.driver.as_deref(), Some("turnip"));
                assert_eq!(options.dxvk.as_deref(), Some("2.5"));
                assert_eq!(options.resolution.as_deref(), Some("800x600"));
                assert_eq!(options.x11_backend, Some(X11Backend::Auto));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from([
            "tdeck",
            "container",
            "tool",
            "default",
            "cmd",
            "--runner",
            "wine",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Container {
                action: ContainerCommand::Tool { name, tool, launch },
            }) => {
                assert_eq!(name, "default");
                assert_eq!(tool, "cmd");
                assert_eq!(launch.options().runner.as_deref(), Some("wine"));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from(["tdeck", "container", "kill", "default"]).unwrap();
        match cli.command {
            Some(Command::Container {
                action: ContainerCommand::Kill { name },
            }) => assert_eq!(name, "default"),
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from([
            "tdeck",
            "container",
            "create",
            "fresh",
            "--arch",
            "win32",
            "--runner",
            "wine",
            "--driver",
            "system",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Container {
                action:
                    ContainerCommand::Create {
                        name,
                        arch,
                        runner,
                        driver,
                    },
            }) => {
                assert_eq!(name, "fresh");
                assert_eq!(arch, "win32");
                assert_eq!(runner.as_deref(), Some("wine"));
                assert_eq!(driver.as_deref(), Some("system"));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from(["tdeck", "runners"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Runners)));
    }

    #[test]
    fn parses_driver_and_container_exe_commands() {
        let cli = Cli::try_parse_from(["tdeck", "driver", "test", "turnip"]).unwrap();
        match cli.command {
            Some(Command::Driver {
                action: DriverCommand::Test { name },
            }) => assert_eq!(name, "turnip"),
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from(["tdeck", "driver", "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Driver {
                action: DriverCommand::List
            })
        ));

        let cli = Cli::try_parse_from([
            "tdeck",
            "container",
            "exe",
            "default",
            "/tmp/game.exe",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Container {
                action: ContainerCommand::Exe { name, exe, launch },
            }) => {
                assert_eq!(name, "default");
                assert_eq!(exe, PathBuf::from("/tmp/game.exe"));
                assert!(launch.options().extra_env.is_empty());
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_hub_commands() {
        let cli = Cli::try_parse_from(["tdeck", "hub", "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Hub {
                action: HubCommand::List
            })
        ));

        let cli =
            Cli::try_parse_from(["tdeck", "hub", "install", "turnip", "--kind", "driver"]).unwrap();
        match cli.command {
            Some(Command::Hub {
                action:
                    HubCommand::Install {
                        id_or_repo,
                        kind,
                        version,
                        asset,
                    },
            }) => {
                assert_eq!(id_or_repo, "turnip");
                assert_eq!(kind.as_deref(), Some("driver"));
                assert!(version.is_none());
                assert!(asset.is_none());
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from([
            "tdeck",
            "hub",
            "install",
            "wine-builds",
            "--version",
            "11.23",
            "--asset",
            "wine-11.23-amd64.tar.xz",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Hub {
                action:
                    HubCommand::Install {
                        id_or_repo,
                        kind,
                        version,
                        asset,
                    },
            }) => {
                assert_eq!(id_or_repo, "wine-builds");
                assert!(kind.is_none());
                assert_eq!(version.as_deref(), Some("11.23"));
                assert_eq!(asset.as_deref(), Some("wine-11.23-amd64.tar.xz"));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from(["tdeck", "hub", "versions", "purple-turnip"]).unwrap();
        match cli.command {
            Some(Command::Hub {
                action: HubCommand::Versions { id_or_repo },
            }) => assert_eq!(id_or_repo, "purple-turnip"),
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from(["tdeck", "hub", "versions", "owner/repo"]).unwrap();
        match cli.command {
            Some(Command::Hub {
                action: HubCommand::Versions { id_or_repo },
            }) => assert_eq!(id_or_repo, "owner/repo"),
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from(["tdeck", "hub", "install", "owner/repo"]).unwrap();
        match cli.command {
            Some(Command::Hub {
                action: HubCommand::Install { kind, .. },
            }) => assert!(kind.is_none()),
            other => panic!("unexpected command: {other:?}"),
        }

        assert!(
            Cli::try_parse_from(["tdeck", "hub", "install", "turnip", "--kind", "bogus"]).is_err()
        );
    }

    #[test]
    fn hub_list_without_hub_toml_succeeds() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        assert_eq!(hub_list(&paths).unwrap(), 0);
    }

    #[test]
    fn hub_install_rejects_unknown_and_kindless_repos() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));

        let err = hub_install(&paths, "definitely-not-a-source", None, None, None).unwrap_err();
        assert!(err.to_string().contains("tdeck hub list"));

        let err = hub_install(&paths, "owner/repo", None, None, None).unwrap_err();
        assert!(err.to_string().contains("--kind"));

        let err =
            hub_install(&paths, "https://example.test/turnip.zip", None, None, None).unwrap_err();
        assert!(err.to_string().contains("--kind"));

        let err = hub_install(
            &paths,
            "https://example.test/turnip.zip",
            Some("driver"),
            Some("v1"),
            None,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("requires a GitHub repository source"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn hub_versions_rejects_unknown_source() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));

        let err = hub_versions(&paths, "definitely-not-a-source").unwrap_err();
        assert!(err.to_string().contains("tdeck hub list"));

        let err = hub_versions(&paths, "   ").unwrap_err();
        assert!(err.to_string().contains("hub source is empty"));

        assert!(hub_versions(&paths, "owner/repo/extra").is_err());
    }

    #[test]
    fn hub_versions_uses_disk_cache_without_curl() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        let cache_dir = paths.cache_dir().join("hub-releases");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::write(
            cache_dir.join("list-cached-repo-15.json"),
            r#"[{"tag":"v9.9.9","published_at":"2026-01-02T03:04:05Z","assets":[{"name":"cached.zip","url":"https://example.test/cached.zip"}]}]"#,
        )
        .unwrap();

        // The repo does not exist on GitHub, so any real fetch would fail.
        assert_eq!(hub_versions(&paths, "cached/repo").unwrap(), 0);
    }

    #[test]
    fn container_create_and_list() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));

        container_create(&paths, "fresh", "win32", None, None).unwrap();
        let info = load_container(&paths, "fresh").unwrap();
        assert_eq!(info.arch, WineArch::Win32);
        assert!(info.default_driver.is_none());
        assert_eq!(container_list(&paths).unwrap(), 0);
    }

    #[test]
    fn init_creates_layout_and_default_container() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        init(&paths, true).unwrap();
        assert!(paths.games_dir().join("example.toml").is_file());
        assert!(paths.containers_dir().join("default/drive_c").is_dir());
        assert!(paths.drivers_dir().is_dir());
    }

    #[test]
    fn clean_subcommand_parses_with_dry_run() {
        let cli = Cli::try_parse_from(["tdeck", "clean"]).unwrap();
        match cli.command {
            Some(Command::Clean { dry_run }) => assert!(!dry_run),
            other => panic!("unexpected command: {other:?}"),
        }
        let cli = Cli::try_parse_from(["tdeck", "clean", "--dry-run"]).unwrap();
        match cli.command {
            Some(Command::Clean { dry_run }) => assert!(dry_run),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn clean_handler_dry_run_and_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "default", WineArch::Win64).unwrap();
        create_container(&paths, "rt-leftover", WineArch::Win64).unwrap();
        let mut test_game = GameConfig::sample("rt-test");
        test_game.container = "default".into();
        save_game(&paths.games_dir(), &test_game).unwrap();
        let mut real_game = GameConfig::sample("aio32");
        real_game.title = "AIO Graphics Test 32".into();
        real_game.container = "default".into();
        save_game(&paths.games_dir(), &real_game).unwrap();

        assert_eq!(clean(&paths, true).unwrap(), 0);
        assert!(paths.containers_dir().join("rt-leftover").is_dir());
        assert!(paths.games_dir().join("rt-test.toml").is_file());

        assert_eq!(clean(&paths, false).unwrap(), 0);
        assert!(!paths.containers_dir().join("rt-leftover").exists());
        assert!(!paths.games_dir().join("rt-test.toml").exists());
        assert!(paths.containers_dir().join("default").is_dir());
        assert!(paths.games_dir().join("aio32.toml").is_file());
    }

    #[test]
    fn doctor_display_dri3_status_reports_problem_and_ok() {
        let xwayland = display_dri3_status_line(":0", true, Some(false));
        assert!(xwayland.contains("missing (Xwayland)"));
        assert!(xwayland.contains("fall back to Termux:X11"));
        let missing = display_dri3_status_line(":2", false, Some(false));
        assert!(missing.contains("display DRI3: missing —"));
        assert!(display_dri3_status_line(":1", false, Some(true)).contains("ok"));
        assert!(display_dri3_status_line(":1", false, None).contains("unknown"));
    }
}
