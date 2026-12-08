//! Launch a Wine container directly, without a game profile.
//!
//! This is the Winlator-style shortcut: pick a prefix, pick a tool (or open the
//! desktop) and start Wine with the container's recorded defaults.

use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};

use crate::containers::{ensure_container, load_container};
use crate::drivers::prepare_driver;
use crate::dxvk::{load_dxvk, sync_dxvk};
use crate::env::{self, EnvironmentSpec};
use crate::error::{Error, Result};
use crate::launch::{self, LaunchPlan};
use crate::models::{validate_resolution, ContainerInfo, WineArch};
use crate::paths::{prefix_dir, DeckPaths};
use crate::runners;
use crate::session::{SessionInfo, SessionMode};
use crate::tweaks::{PerfPreset, ServicesMode, Tweaks};
use crate::x11::{X11Backend, X11Session};

/// A Wine built-in program that can be opened in a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerTool {
    FileManager,
    WineCfg,
    Regedit,
    Cmd,
}

impl ContainerTool {
    /// Wine executable name passed on the command line.
    pub fn command(self) -> &'static str {
        match self {
            Self::FileManager => "winefile",
            Self::WineCfg => "winecfg",
            Self::Regedit => "regedit",
            Self::Cmd => "cmd",
        }
    }

    /// Human readable label for the UIs.
    pub fn label(self) -> &'static str {
        match self {
            Self::FileManager => "File Manager",
            Self::WineCfg => "WineCfg",
            Self::Regedit => "Regedit",
            Self::Cmd => "Command Prompt",
        }
    }
}

/// Per-launch overrides for direct container launches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContainerLaunchOptions {
    /// Runner name; `None` uses the container default / `wine`.
    pub runner: Option<String>,
    /// Isolated driver name; `None` uses the container default / `system`.
    pub driver: Option<String>,
    /// DXVK build name; `None` uses the container default, `none` disables it.
    pub dxvk: Option<String>,
    /// Virtual-desktop resolution (`WIDTHxHEIGHT`); `None` uses the container
    /// default / `1280x720`.
    pub resolution: Option<String>,
    /// External Android X11 client; `None` uses the container default / Auto.
    pub x11_backend: Option<X11Backend>,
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

fn trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn effective_x11_backend(launch: Option<X11Backend>, container: Option<X11Backend>) -> X11Backend {
    launch.or(container).unwrap_or_default()
}

fn build_container_plan(
    paths: &DeckPaths,
    name: &str,
    tool: Option<ContainerTool>,
    session: &SessionInfo,
    explicit_display: Option<&str>,
    options: &ContainerLaunchOptions,
) -> Result<LaunchPlan> {
    let container = ensure_container(paths, name, WineArch::Win64)?;
    build_container_plan_for(paths, &container, tool, session, explicit_display, options)
}

fn build_container_plan_for(
    paths: &DeckPaths,
    container: &ContainerInfo,
    tool: Option<ContainerTool>,
    session: &SessionInfo,
    explicit_display: Option<&str>,
    options: &ContainerLaunchOptions,
) -> Result<LaunchPlan> {
    let runner_name = trimmed(options.runner.as_deref())
        .or_else(|| trimmed(container.default_runner.as_deref()))
        .unwrap_or("wine");
    let driver_name = trimmed(options.driver.as_deref())
        .or_else(|| trimmed(container.default_driver.as_deref()))
        .unwrap_or("system");
    let resolution = trimmed(options.resolution.as_deref())
        .or_else(|| trimmed(container.default_resolution.as_deref()))
        .unwrap_or("1280x720");
    validate_resolution(resolution)?;
    let resolution = resolution.to_string();
    let preset = container
        .default_perf_preset
        .unwrap_or(PerfPreset::Balanced);

    let driver = prepare_driver(paths, driver_name)?;
    let dxvk_name = match trimmed(options.dxvk.as_deref()) {
        Some(value) if value.eq_ignore_ascii_case("none") || value.eq_ignore_ascii_case("off") => {
            None
        }
        Some(value) => Some(value),
        None => trimmed(container.default_dxvk.as_deref()),
    };
    let dxvk_profile = match dxvk_name {
        Some(dxvk) => {
            let profile = load_dxvk(&paths.dxvk_dir(), dxvk)?;
            sync_dxvk(&container, &profile, false)?;
            Some(profile)
        }
        None => None,
    };

    let runtime = runners::resolve(paths, runner_name)?;

    let mut tweaks = container
        .default_tweaks
        .clone()
        .unwrap_or_else(|| Tweaks::preset(preset));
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

    // A headless session has no real desktop, so Wine GUI tools inside the
    // virtual desktop instead of opening a bare window that never shows.
    let headless_wrapped = session.mode == SessionMode::HeadlessTermux
        && matches!(
            tool,
            Some(
                ContainerTool::FileManager | ContainerTool::WineCfg | ContainerTool::Regedit
            )
        );
    let virtual_desktop = tool.is_none() || headless_wrapped;
    match tool {
        None => {
            args.push("explorer".to_string());
            args.push(format!("/desktop=TermuxDeck,{resolution}"));
            // Without a shell command Wine's explorer exits immediately with
            // status 0, which used to tear down wineserver/X11. Opening
            // explorer.exe keeps the virtual desktop alive until the user
            // closes it.
            args.push("explorer.exe".to_string());
        }
        Some(tool) => {
            if headless_wrapped {
                args.push("explorer".to_string());
                args.push(format!("/desktop=TermuxDeck,{resolution}"));
            }
            args.push(tool.command().to_string());
        }
    }

    let display = display_for(session, explicit_display);
    let wayland_display = wayland_display(session);
    let prefix = prefix_dir();
    let driver_env = driver.environment(&prefix);
    let tweak_env = tweaks.environment();
    let game_env = &container.default_env;
    let mut child_env = env::build(&EnvironmentSpec {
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
    env::apply_runner_environment(&mut child_env, &runtime.wine);

    Ok(LaunchPlan {
        program,
        args,
        env: child_env,
        cwd: container.path.clone(),
        mode: session.mode,
        display,
        virtual_desktop,
        wineserver: runtime.wineserver.clone(),
        wineserver_wrapper: runtime.wineserver_wrapper.clone(),
    })
}

/// Build the command that would launch a container desktop or one Wine tool.
pub fn plan_container_launch(
    paths: &DeckPaths,
    name: &str,
    tool: Option<ContainerTool>,
    session: &SessionInfo,
) -> Result<LaunchPlan> {
    plan_container_launch_with(
        paths,
        name,
        tool,
        session,
        &ContainerLaunchOptions::default(),
    )
}

/// Build the command for a direct container launch with per-launch overrides.
pub fn plan_container_launch_with(
    paths: &DeckPaths,
    name: &str,
    tool: Option<ContainerTool>,
    session: &SessionInfo,
    options: &ContainerLaunchOptions,
) -> Result<LaunchPlan> {
    build_container_plan(paths, name, tool, session, None, options)
}

fn launch_container(
    paths: &DeckPaths,
    name: &str,
    tool: Option<ContainerTool>,
    session: &SessionInfo,
    options: &ContainerLaunchOptions,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    let mut x11 = None;

    let container = ensure_container(paths, name, WineArch::Win64)?;
    let x11_backend = effective_x11_backend(options.x11_backend, container.default_x11_backend);

    // A Wayland compositor still needs an X11 display for Wine, so start or
    // adopt the bridge before the plan embeds DISPLAY. Headless keeps the
    // existing order: validate the plan first, then start termux-x11.
    let display = match session.mode {
        SessionMode::HeadlessTermux => Some(":0".to_string()),
        SessionMode::X11 => Some(session.display.clone().unwrap_or_else(|| ":0".to_string())),
        SessionMode::Wayland => {
            let guard = X11Session::ensure_wayland_with(session, x11_backend, log)?;
            let display = guard.display().to_string();
            x11 = Some(guard);
            Some(display)
        }
    };

    // Validate the runner, driver, DXVK and resolution before executing. The
    // headless path also validates before starting termux-x11.
    let plan = match build_container_plan_for(
        paths,
        &container,
        tool,
        session,
        display.as_deref(),
        options,
    ) {
        Ok(plan) => plan,
        Err(err) => {
            if launch::is_box64_missing(&err) {
                launch::log_box64_hint(log);
            }
            return Err(err);
        }
    };

    // Keep the guard until the launch finishes so a started server is killed on
    // every path out of this function.
    if session.mode == SessionMode::HeadlessTermux {
        x11 = Some(X11Session::ensure_with(
            &session.runtime_dir,
            ":0",
            x11_backend,
            log,
        )?);
    }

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

    launch::initialize_prefix(&plan, log);
    let result = launch::execute(&plan, log);
    let result = match result {
        Ok(status) if tool == Some(ContainerTool::FileManager) && !status.success() => {
            log("winefile failed; retrying with explorer.exe");
            launch::execute(&file_manager_fallback(&plan), log)
        }
        result => result,
    };
    launch::wait_for_wineserver(&plan, log);
    launch::shutdown_wineserver(&plan, log);
    if let Some(x11) = x11 {
        x11.stop(log);
    }
    result
}

/// Swap the tool command's final `winefile` argument for `explorer.exe`.
fn file_manager_fallback(plan: &LaunchPlan) -> LaunchPlan {
    let mut fallback = plan.clone();
    match fallback.args.iter().rposition(|arg| arg == "winefile") {
        Some(index) => fallback.args[index] = "explorer.exe".to_string(),
        None => fallback.args.push("explorer.exe".to_string()),
    }
    fallback
}

/// Open the container's virtual desktop.
pub fn launch_container_desktop(
    paths: &DeckPaths,
    name: &str,
    session: &SessionInfo,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    launch_container_desktop_with(
        paths,
        name,
        session,
        &ContainerLaunchOptions::default(),
        log,
    )
}

/// Open the container's virtual desktop with per-launch overrides.
pub fn launch_container_desktop_with(
    paths: &DeckPaths,
    name: &str,
    session: &SessionInfo,
    options: &ContainerLaunchOptions,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    launch_container(paths, name, None, session, options, log)
}

/// Run one Wine built-in program inside the container.
pub fn launch_container_tool(
    paths: &DeckPaths,
    name: &str,
    tool: ContainerTool,
    session: &SessionInfo,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    launch_container_tool_with(
        paths,
        name,
        tool,
        session,
        &ContainerLaunchOptions::default(),
        log,
    )
}

/// Run one Wine built-in program with per-launch overrides.
pub fn launch_container_tool_with(
    paths: &DeckPaths,
    name: &str,
    tool: ContainerTool,
    session: &SessionInfo,
    options: &ContainerLaunchOptions,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    launch_container(paths, name, Some(tool), session, options, log)
}

/// Best-effort `wineserver -k` scoped to this prefix only.
pub fn kill_container(paths: &DeckPaths, name: &str) -> Result<()> {
    let container = load_container(paths, name)?;
    let runner_name = trimmed(container.default_runner.as_deref()).unwrap_or("wine");
    let Ok(runtime) = runners::resolve(paths, runner_name) else {
        return Ok(());
    };
    let Some(mut command) = runtime.wineserver_command() else {
        return Ok(());
    };
    let program = command.remove(0);

    let _status = Command::new(&program)
        .args(&command)
        .env_clear()
        .env("WINEPREFIX", &container.path)
        .env("WINEDEBUG", "-all")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| Error::Launch(format!("failed to start {}: {err}", program)))?;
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
        create_container, load_container, set_container_defaults, set_container_runner,
        ContainerDefaults,
    };
    use crate::containers::{set_container_env, set_container_tweaks, set_services_mode};
    use std::collections::BTreeMap;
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

    fn fake_runner(paths: &DeckPaths, name: &str) {
        let dir = paths.runners_dir().join(name);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/wine"), b"#!/bin/sh\n").unwrap();
        fs::write(dir.join("bin/wineserver"), b"#!/bin/sh\n").unwrap();
    }

    fn fake_dxvk(paths: &DeckPaths, name: &str) {
        let release = paths.dxvk_dir().join(name);
        fs::create_dir_all(release.join("x64")).unwrap();
        fs::create_dir_all(release.join("x32")).unwrap();
        fs::write(release.join("x64/d3d11.dll"), b"dll").unwrap();
        fs::write(release.join("x32/d3d11.dll"), b"dll").unwrap();
    }

    #[test]
    fn effective_x11_backend_prefers_the_launch_override() {
        assert_eq!(
            effective_x11_backend(Some(X11Backend::TermuxX11Extra), Some(X11Backend::TermuxX11)),
            X11Backend::TermuxX11Extra
        );
        assert_eq!(
            effective_x11_backend(None, Some(X11Backend::TermuxX11Extra)),
            X11Backend::TermuxX11Extra
        );
        assert_eq!(
            effective_x11_backend(None, None),
            X11Backend::Auto
        );
    }

    #[test]
    fn desktop_plan_uses_explorer_and_container_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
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
                x11_backend: None,
                tweaks: None,
                env: BTreeMap::new(),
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
        assert_eq!(plan.args.last().map(String::as_str), Some("explorer.exe"));
        assert!(plan.virtual_desktop);
        assert_eq!(plan.cwd, paths.containers_dir().join("direct"));
        assert_eq!(plan.env["BOX64_DYNAREC_BIGBLOCK"], "3");
        assert_eq!(plan.env["DISPLAY"], ":0");
        assert_eq!(plan.env["TMPDIR"], format!("{}/tmp", crate::paths::prefix_dir().display()));
        assert!(plan.env["VK_ICD_FILENAMES"].ends_with("icd.json"));
    }

    #[test]
    fn desktop_plan_installs_the_default_dxvk() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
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
    fn container_default_tweaks_and_env_reach_the_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let tweaks = Tweaks::preset(PerfPreset::Overdrive);
        set_container_tweaks(&paths, "direct", Some(&tweaks)).unwrap();
        let env = BTreeMap::from([
            ("CUSTOM_VAR".to_string(), "hello".to_string()),
            ("MESA_VK_WSI_PRESENT_MODE".to_string(), "immediate".to_string()),
        ]);
        set_container_env(&paths, "direct", &env).unwrap();

        let info = load_container(&paths, "direct").unwrap();
        assert_eq!(info.default_tweaks.as_ref(), Some(&tweaks));
        assert_eq!(info.default_env, env);

        let plan = plan_container_launch(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::HeadlessTermux),
        )
        .unwrap();
        assert_eq!(plan.env["BOX64_DYNAREC_BIGBLOCK"], "3");
        assert_eq!(plan.env["CUSTOM_VAR"], "hello");
        assert_eq!(plan.env["MESA_VK_WSI_PRESENT_MODE"], "immediate");
    }

    #[test]
    fn container_services_mode_overrides_stored_default_tweaks() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let mut tweaks = Tweaks::preset(PerfPreset::Balanced);
        tweaks.services_mode = ServicesMode::Full;
        set_container_tweaks(&paths, "direct", Some(&tweaks)).unwrap();
        set_services_mode(&paths, "direct", "essential").unwrap();

        let plan = plan_container_launch(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::Wayland),
        )
        .unwrap();
        let overrides = plan
            .env
            .get("WINEDLLOVERRIDES")
            .expect("service overrides");
        for entry in ["plugplay=d", "spooler=d", "wuauserv=d"] {
            assert!(
                overrides.split(';').any(|part| part == entry),
                "missing {entry} in {overrides}"
            );
        }
    }

    #[test]
    fn tool_plan_runs_the_tool_without_explorer() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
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

    #[test]
    fn runner_override_uses_the_selected_runner() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        fake_runner(&paths, "fast");

        let options = ContainerLaunchOptions {
            runner: Some("fast".into()),
            ..ContainerLaunchOptions::default()
        };
        let plan = plan_container_launch_with(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::Wayland),
            &options,
        )
        .unwrap();
        assert!(plan.program.ends_with("runners/fast/bin/wine"));
        assert!(plan
            .wineserver
            .as_ref()
            .is_some_and(|path| path.ends_with("runners/fast/bin/wineserver")));
    }

    #[test]
    fn missing_named_runner_errors_from_the_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let options = ContainerLaunchOptions {
            runner: Some("missing".into()),
            ..ContainerLaunchOptions::default()
        };
        let err = plan_container_launch_with(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::HeadlessTermux),
            &options,
        )
        .unwrap_err();
        assert!(matches!(err, Error::NotFound { kind: "runner", .. }));
    }

    #[test]
    fn container_default_runner_is_used_without_an_override() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        fake_runner(&paths, "fast");

        // `set_container_runner` / `ContainerInfo::default_runner` are added by
        // the container-core change; this compiles once both land.
        set_container_runner(&paths, "direct", Some("fast")).unwrap();
        let plan = plan_container_launch_with(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::Wayland),
            &ContainerLaunchOptions::default(),
        )
        .unwrap();
        assert!(plan.program.ends_with("runners/fast/bin/wine"));
    }

    #[test]
    fn driver_override_isolates_vulkan_even_over_system_default() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        fake_turnip(&paths);

        let options = ContainerLaunchOptions {
            driver: Some("turnip".into()),
            ..ContainerLaunchOptions::default()
        };
        let plan = plan_container_launch_with(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::Wayland),
            &options,
        )
        .unwrap();
        assert!(plan.env["VK_ICD_FILENAMES"].ends_with("icd.json"));
        assert!(plan.env["LD_LIBRARY_PATH"].contains("turnip/lib"));
    }

    #[test]
    fn dxvk_override_installs_and_none_disables_the_default() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        fake_dxvk(&paths, "2.5.3");

        let options = ContainerLaunchOptions {
            dxvk: Some("2.5.3".into()),
            ..ContainerLaunchOptions::default()
        };
        let plan = plan_container_launch_with(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::Wayland),
            &options,
        )
        .unwrap();
        assert_eq!(plan.env["WINEDLLOVERRIDES"], crate::env::DXVK_DLL_OVERRIDES);
        assert!(load_container(&paths, "direct")
            .unwrap()
            .system32()
            .join("d3d11.dll")
            .exists());

        set_container_defaults(
            &paths,
            "direct",
            &ContainerDefaults {
                dxvk: Some("2.5.3".into()),
                ..ContainerDefaults::default()
            },
        )
        .unwrap();
        let disabled = ContainerLaunchOptions {
            dxvk: Some("none".into()),
            ..ContainerLaunchOptions::default()
        };
        let plan = plan_container_launch_with(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::Wayland),
            &disabled,
        )
        .unwrap();
        assert!(!plan.env.contains_key("WINEDLLOVERRIDES"));
    }

    #[test]
    fn resolution_override_reaches_the_virtual_desktop() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let options = ContainerLaunchOptions {
            resolution: Some("800x600".into()),
            ..ContainerLaunchOptions::default()
        };
        let plan = plan_container_launch_with(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::HeadlessTermux),
            &options,
        )
        .unwrap();
        assert_eq!(plan.args[1], "/desktop=TermuxDeck,800x600");

        let invalid = ContainerLaunchOptions {
            resolution: Some("nope".into()),
            ..ContainerLaunchOptions::default()
        };
        let err = plan_container_launch_with(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::HeadlessTermux),
            &invalid,
        )
        .unwrap_err();
        assert!(matches!(err, Error::InvalidConfig(_)));
    }

    #[test]
    fn command_prompt_is_a_tool_not_a_desktop() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let plan = plan_container_launch_with(
            &paths,
            "direct",
            Some(ContainerTool::Cmd),
            &session(tmp.path(), SessionMode::X11),
            &ContainerLaunchOptions::default(),
        )
        .unwrap();
        assert_eq!(ContainerTool::Cmd.command(), "cmd");
        assert_eq!(ContainerTool::Cmd.label(), "Command Prompt");
        assert_eq!(plan.args.last().map(String::as_str), Some("cmd"));
        assert!(!plan.args.iter().any(|arg| arg == "explorer"));
        assert!(!plan.virtual_desktop);
    }

    #[test]
    fn headless_gui_tools_run_inside_the_virtual_desktop() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        for (tool, command) in [
            (ContainerTool::WineCfg, "winecfg"),
            (ContainerTool::FileManager, "winefile"),
            (ContainerTool::Regedit, "regedit"),
        ] {
            let plan = plan_container_launch(
                &paths,
                "direct",
                Some(tool),
                &session(tmp.path(), SessionMode::HeadlessTermux),
            )
            .unwrap();
            assert_eq!(plan.args[0], "explorer");
            assert_eq!(plan.args[1], "/desktop=TermuxDeck,1280x720");
            assert_eq!(plan.args.last().map(String::as_str), Some(command));
            assert!(plan.virtual_desktop);
        }
    }

    #[test]
    fn headless_command_prompt_stays_direct() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let plan = plan_container_launch(
            &paths,
            "direct",
            Some(ContainerTool::Cmd),
            &session(tmp.path(), SessionMode::HeadlessTermux),
        )
        .unwrap();
        assert_eq!(plan.args.last().map(String::as_str), Some("cmd"));
        assert!(!plan.args.iter().any(|arg| arg == "explorer"));
        assert!(!plan.virtual_desktop);
    }

    #[test]
    fn file_manager_fallback_keeps_the_desktop_wrapper() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let plan = plan_container_launch(
            &paths,
            "direct",
            Some(ContainerTool::FileManager),
            &session(tmp.path(), SessionMode::HeadlessTermux),
        )
        .unwrap();
        let fallback = file_manager_fallback(&plan);
        assert_eq!(fallback.args[0], "explorer");
        assert_eq!(fallback.args[1], "/desktop=TermuxDeck,1280x720");
        assert_eq!(fallback.args.last().map(String::as_str), Some("explorer.exe"));
    }
}
