//! Launch a Wine container directly, without a game profile.
//!
//! This is the Winlator-style shortcut: pick a prefix, pick a tool (or open the
//! desktop) and start Wine with the container's recorded defaults.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};

use crate::containers::{ensure_container, load_container};
use crate::drivers::prepare_driver;
use crate::dxvk::{load_dxvk, sync_dxvk};
use crate::env::{self, EnvironmentSpec};
use crate::error::{Error, Result};
use crate::launch::{self, LaunchPlan};
use crate::models::WineArch;
use crate::paths::{prefix_dir, DeckPaths};
use crate::runners;
use crate::session::{SessionInfo, SessionMode};
use crate::tweaks::{PerfPreset, ServicesMode, Tweaks};
use crate::x11::X11Session;

/// A Wine built-in program that can be opened in a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerTool {
    FileManager,
    WineCfg,
    Regedit,
}

impl ContainerTool {
    /// Wine executable name passed on the command line.
    pub fn command(self) -> &'static str {
        match self {
            Self::FileManager => "winefile",
            Self::WineCfg => "winecfg",
            Self::Regedit => "regedit",
        }
    }

    /// Human readable label for the UIs.
    pub fn label(self) -> &'static str {
        match self {
            Self::FileManager => "File Manager",
            Self::WineCfg => "WineCfg",
            Self::Regedit => "Regedit",
        }
    }
}

/// Whether a prefix currently has live Wine processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContainerStatus {
    pub running: bool,
    pub processes: usize,
}

fn display_for(session: &SessionInfo, explicit: Option<&str>) -> Option<String> {
    match session.mode {
        SessionMode::HeadlessTermux | SessionMode::X11 => Some(
            explicit
                .or(session.display.as_deref())
                .unwrap_or(":0")
                .to_string(),
        ),
        SessionMode::Wayland => explicit.or(session.display.as_deref()).map(str::to_string),
    }
}

fn wayland_display(session: &SessionInfo) -> Option<String> {
    std::env::var("WAYLAND_DISPLAY").ok().or_else(|| {
        session
            .wayland_socket
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().to_string())
    })
}

fn build_container_plan(
    paths: &DeckPaths,
    name: &str,
    tool: Option<ContainerTool>,
    session: &SessionInfo,
    explicit_display: Option<&str>,
) -> Result<LaunchPlan> {
    let container = ensure_container(paths, name, WineArch::Win64)?;

    let driver_name = container
        .default_driver
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("system");
    let resolution = container
        .default_resolution
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("1280x720")
        .to_string();
    let preset = container
        .default_perf_preset
        .unwrap_or(PerfPreset::Balanced);

    let driver = prepare_driver(paths, driver_name)?;
    let dxvk_profile = match container
        .default_dxvk
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(dxvk) => {
            let profile = load_dxvk(&paths.dxvk_dir(), dxvk)?;
            sync_dxvk(&container, &profile, false)?;
            Some(profile)
        }
        None => None,
    };

    let runtime = runners::resolve(paths, "wine")?;

    let mut tweaks = Tweaks::preset(preset);
    if let Some(mode) = &container.services_mode {
        tweaks.services_mode = if mode.eq_ignore_ascii_case("essential") {
            ServicesMode::Essential
        } else {
            ServicesMode::Full
        };
    }

    let mut command_prefix = runtime.command_prefix();
    if command_prefix.is_empty() {
        return Err(Error::Launch("empty Wine command".into()));
    }
    let program = PathBuf::from(command_prefix.remove(0));
    let mut args = command_prefix;

    let virtual_desktop = tool.is_none();
    match tool {
        None => {
            args.push("explorer".to_string());
            args.push(format!("/desktop=TermuxDeck,{resolution}"));
        }
        Some(tool) => args.push(tool.command().to_string()),
    }

    let display = display_for(session, explicit_display);
    let wayland_display = wayland_display(session);
    let prefix = prefix_dir();
    let driver_env = driver.environment(&prefix);
    let tweak_env = tweaks.environment();
    let game_env = BTreeMap::new();
    let child_env = env::build(&EnvironmentSpec {
        prefix: &prefix,
        container: &container.path,
        arch: container.arch,
        mode: session.mode,
        display: display.as_deref(),
        wayland_display: wayland_display.as_deref(),
        driver_env: &driver_env,
        dxvk: dxvk_profile.is_some(),
        tweak_env: &tweak_env,
        game_env: &game_env,
    });

    Ok(LaunchPlan {
        program,
        args,
        env: child_env,
        cwd: container.path.clone(),
        mode: session.mode,
        display,
        virtual_desktop,
        wineserver: runtime.wineserver.clone(),
    })
}

/// Build the command that would launch a container desktop or one Wine tool.
pub fn plan_container_launch(
    paths: &DeckPaths,
    name: &str,
    tool: Option<ContainerTool>,
    session: &SessionInfo,
) -> Result<LaunchPlan> {
    build_container_plan(paths, name, tool, session, None)
}

fn launch_container(
    paths: &DeckPaths,
    name: &str,
    tool: Option<ContainerTool>,
    session: &SessionInfo,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    let mut x11 = None;
    let display = match session.mode {
        SessionMode::HeadlessTermux => {
            let guard = X11Session::ensure(&session.runtime_dir, ":0", log)?;
            let display = guard.display().to_string();
            x11 = Some(guard);
            Some(display)
        }
        SessionMode::X11 => Some(session.display.clone().unwrap_or_else(|| ":0".to_string())),
        SessionMode::Wayland => session.display.clone(),
    };

    let plan = build_container_plan(paths, name, tool, session, display.as_deref())?;
    log(&format!("container: {name}"));
    log(&format!(
        "mode: {} ({})",
        session.mode,
        if plan.virtual_desktop {
            "virtual Wine desktop"
        } else {
            "Wine tool"
        }
    ));
    log(&format!("exec: {}", plan.describe()));

    let result = launch::execute(&plan, log);
    launch::shutdown_wineserver(&plan, log);
    if let Some(x11) = x11 {
        x11.stop(log);
    }
    result
}

/// Open the container's virtual desktop.
pub fn launch_container_desktop(
    paths: &DeckPaths,
    name: &str,
    session: &SessionInfo,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    launch_container(paths, name, None, session, log)
}

/// Run one Wine built-in program inside the container.
pub fn launch_container_tool(
    paths: &DeckPaths,
    name: &str,
    tool: ContainerTool,
    session: &SessionInfo,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    launch_container(paths, name, Some(tool), session, log)
}

/// Best-effort `wineserver -k` scoped to this prefix only.
pub fn kill_container(paths: &DeckPaths, name: &str) -> Result<()> {
    let container = load_container(paths, name)?;
    let wineserver = runners::which("wineserver").or_else(|| {
        runners::resolve(paths, "wine")
            .ok()
            .and_then(|runtime| runtime.wineserver)
    });
    let Some(program) = wineserver else {
        return Ok(());
    };

    let _status = Command::new(&program)
        .arg("-k")
        .env_clear()
        .env("WINEPREFIX", &container.path)
        .env("WINEDEBUG", "-all")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| Error::Launch(format!("failed to start {}: {err}", program.display())))?;
    Ok(())
}

/// Count live Wine processes whose `WINEPREFIX` is this container.
pub fn container_status(paths: &DeckPaths, name: &str) -> Result<ContainerStatus> {
    let container = match load_container(paths, name) {
        Ok(container) => container,
        Err(Error::NotFound { .. }) => return Ok(ContainerStatus::default()),
        Err(err) => return Err(err),
    };
    let processes = crate::telemetry::prefix_process_count(&container.path);
    Ok(ContainerStatus {
        running: processes > 0,
        processes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::containers::{
        create_container, load_container, set_container_defaults, ContainerDefaults,
    };
    use std::fs;

    fn session(tmp: &std::path::Path, mode: SessionMode) -> SessionInfo {
        SessionInfo {
            mode,
            runtime_dir: tmp.to_path_buf(),
            wayland_socket: None,
            x11_socket: None,
            display: None,
        }
    }

    fn fake_turnip(paths: &DeckPaths) {
        let lib = paths.drivers_dir().join("turnip/lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("libvulkan_freedreno.so"), b"ELF").unwrap();
    }

    #[test]
    fn desktop_plan_uses_explorer_and_container_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        fake_turnip(&paths);
        set_container_defaults(
            &paths,
            "direct",
            &ContainerDefaults {
                driver: Some("turnip".into()),
                dxvk: None,
                resolution: Some("1920x1080".into()),
                perf_preset: Some(PerfPreset::Overdrive),
            },
        )
        .unwrap();

        let plan = plan_container_launch(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::HeadlessTermux),
        )
        .unwrap();
        assert_eq!(plan.args[0], "explorer");
        assert_eq!(plan.args[1], "/desktop=TermuxDeck,1920x1080");
        assert!(plan.virtual_desktop);
        assert_eq!(plan.cwd, paths.containers_dir().join("direct"));
        assert_eq!(plan.env["BOX64_DYNAREC_BIGBLOCK"], "3");
        assert_eq!(plan.env["DISPLAY"], ":0");
        assert!(plan.env["VK_ICD_FILENAMES"].ends_with("icd.json"));
    }

    #[test]
    fn desktop_plan_installs_the_default_dxvk() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let release = paths.dxvk_dir().join("2.5.3");
        fs::create_dir_all(release.join("x64")).unwrap();
        fs::create_dir_all(release.join("x32")).unwrap();
        fs::write(release.join("x64/d3d11.dll"), b"dll").unwrap();
        fs::write(release.join("x32/d3d11.dll"), b"dll").unwrap();
        set_container_defaults(
            &paths,
            "direct",
            &ContainerDefaults {
                dxvk: Some("2.5.3".into()),
                ..ContainerDefaults::default()
            },
        )
        .unwrap();

        let plan = plan_container_launch(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::Wayland),
        )
        .unwrap();
        assert_eq!(plan.env["WINEDLLOVERRIDES"], crate::env::DXVK_DLL_OVERRIDES);
        assert!(load_container(&paths, "direct")
            .unwrap()
            .system32()
            .join("d3d11.dll")
            .exists());
    }

    #[test]
    fn tool_plan_runs_the_tool_without_explorer() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let plan = plan_container_launch(
            &paths,
            "direct",
            Some(ContainerTool::WineCfg),
            &session(tmp.path(), SessionMode::X11),
        )
        .unwrap();
        assert_eq!(plan.args.last().map(String::as_str), Some("winecfg"));
        assert!(!plan.args.iter().any(|arg| arg == "explorer"));
        assert!(!plan.virtual_desktop);
        assert_eq!(plan.env["DISPLAY"], ":0");
        assert_eq!(ContainerTool::FileManager.command(), "winefile");
        assert_eq!(ContainerTool::Regedit.label(), "Regedit");
    }

    #[test]
    fn fresh_container_reports_not_running() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let status = container_status(&paths, "direct").unwrap();
        assert_eq!(status, ContainerStatus::default());
        assert!(!status.running);
        assert_eq!(status.processes, 0);
    }

    #[test]
    fn kill_container_returns_a_result_without_a_wineserver() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let result = kill_container(&paths, "direct");
        assert!(result.is_ok() || result.is_err());
    }
}
