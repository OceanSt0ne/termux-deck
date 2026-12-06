//! The `tdeck` binary: environment-aware launcher frontend and commands.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tdeck_core::config::{load_games_report, save_game};
use tdeck_core::containers::{create_container, scan_containers};
use tdeck_core::drivers::{import_driver, scan_drivers};
use tdeck_core::runners::which;
use tdeck_core::session::detect;
use tdeck_core::{DeckPaths, GameConfig, SessionMode, WineArch, VERSION};

#[derive(Debug, Parser)]
#[command(
    name = "tdeck",
    version,
    about = "Native game launcher for Termux",
    long_about = "TermuxDeck runs Windows games through Wine/Proton with isolated \
                  graphics drivers and per-game Wine containers. Without a subcommand it \
                  opens the TUI outside a display session and the native imgui window inside \
                  Wayland or X11."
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

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Launch one game profile without opening an interface
    Run {
        /// Profile id (the file name without .toml)
        game_id: String,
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

    match cli.command {
        Some(Command::Run { game_id }) => run_game(&paths, &game_id),
        Some(Command::Init { sample }) => init(&paths, sample),
        Some(Command::ImportDriver {
            name,
            source,
            force,
        }) => import(&paths, &name, &source, force),
        Some(Command::List) => list(&paths),
        Some(Command::Doctor) => doctor(&paths),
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

fn import(paths: &DeckPaths, name: &str, source: &PathBuf, force: bool) -> Result<u8> {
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

fn run_game(paths: &DeckPaths, game_id: &str) -> Result<u8> {
    let session = detect();
    eprintln!(
        "tdeck: session {} — launching {}",
        session.mode.label(),
        game_id
    );
    let mut log = |line: &str| println!("{line}");
    let status = tdeck_core::launch::launch_game(paths, game_id, &session, &mut log)?;
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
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
    if wants_gui && tdeck_gui::BACKEND_AVAILABLE {
        eprintln!("tdeck: GUI (session {})", session.mode.label());
        match tdeck_gui::run(paths.clone()) {
            Ok(()) => return Ok(0),
            Err(err) if force_gui => return Err(err.into()),
            Err(err) => eprintln!("tdeck: GUI failed, falling back to TUI: {err}"),
        }
    } else if wants_gui {
        eprintln!(
            "tdeck: native GUI not compiled in; rebuild with \
             `pkg install sdl2` and `cargo build --release --features sdl2`"
        );
    }

    eprintln!("tdeck: TUI (session {})", session.mode.label());
    tdeck_tui::run(paths)?;
    Ok(0)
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
            SessionMode::HeadlessTermux => " (termux-x11 will be started on launch)".to_string(),
        }
    );
    println!("runtime dir   {}", session.runtime_dir.display());
    println!("gui backend   {}", if tdeck_gui::BACKEND_AVAILABLE {
        "sdl2 + GLES compiled"
    } else {
        "not compiled (cargo build --features sdl2)"
    });
    println!("games         {} ({} errors)", games.len(), errors.len());
    println!("drivers       {}", drivers.len());
    println!("containers    {}", containers.len());
    for tool in ["wine", "wineserver", "termux-x11", "box64", "FEXInterpreter", "am"] {
        println!(
            "{:<13} {}",
            tool,
            which(tool)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not found".to_string())
        );
    }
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
    fn parses_run_import_and_root() {
        let cli =
            Cli::try_parse_from(["tdeck", "--root", "/tmp/deck", "run", "witcher3"]).unwrap();
        assert_eq!(cli.root, Some(PathBuf::from("/tmp/deck")));
        match cli.command {
            Some(Command::Run { game_id }) => assert_eq!(game_id, "witcher3"),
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
    fn init_creates_layout_and_default_container() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        init(&paths, true).unwrap();
        assert!(paths.games_dir().join("example.toml").is_file());
        assert!(paths.containers_dir().join("default/drive_c").is_dir());
        assert!(paths.drivers_dir().is_dir());
    }
}
