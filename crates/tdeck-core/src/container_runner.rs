//! Launch a Wine container directly, without a game profile.
//!
//! This is the Winlator-style shortcut: pick a prefix, pick a tool (or open the
//! desktop) and start Wine with the container's recorded defaults.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use crate::containers::{ensure_container, ensure_unix_drive, load_container};
use crate::drivers::prepare_driver;
use crate::dxvk::{load_dxvk, sync_dxvk};
use crate::env::{self, EnvironmentSpec};
use crate::error::{Error, Result};
use crate::inject;
use crate::launch::{self, LaunchPlan};
use crate::models::{validate_resolution, ContainerInfo, WineArch};
use crate::paths::{prefix_dir, DeckPaths};
use crate::runners;
use crate::session::{SessionInfo, SessionMode};
use crate::tweaks::{PerfPreset, ServicesMode, Tweaks};
use crate::x11::X11Backend;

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
    /// default / the detected screen resolution.
    pub resolution: Option<String>,
    /// External Android X11 client; `None` uses the container default / Auto.
    pub x11_backend: Option<X11Backend>,
    /// Extra environment variables applied after the runtime environment.
    pub extra_env: BTreeMap<String, String>,
}

/// Whether a prefix currently has live Wine processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContainerStatus {
    pub running: bool,
    pub processes: usize,
}

fn display_for(session: &SessionInfo, explicit: Option<&str>) -> Option<String> {
    match session.mode {
        SessionMode::Terminal => trimmed(explicit).map(str::to_string),
        SessionMode::X11 => Some(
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

/// Runner precedence: per-launch override, container default, then system wine.
fn effective_runner_name(container: &ContainerInfo, options: &ContainerLaunchOptions) -> String {
    trimmed(options.runner.as_deref())
        .or_else(|| trimmed(container.default_runner.as_deref()))
        .unwrap_or("wine")
        .to_string()
}

/// Resolution precedence: per-launch override, container default, then detect.
fn effective_resolution_with(
    options: &ContainerLaunchOptions,
    container: &ContainerInfo,
    detect: &dyn Fn() -> String,
) -> String {
    trimmed(options.resolution.as_deref())
        .or_else(|| trimmed(container.default_resolution.as_deref()))
        .map(str::to_string)
        .unwrap_or_else(detect)
}

/// [`effective_resolution_with`] using the live screen size.
fn effective_resolution(options: &ContainerLaunchOptions, container: &ContainerInfo) -> String {
    effective_resolution_with(options, container, &|| {
        crate::util::detect_screen_resolution()
    })
}

/// Runner recorded for a prefix's last launch, if any.
pub const LAST_RUNNER_FILE: &str = ".tdeck-last-runner";

/// Remember the runner used for a container so Kill can stop its wineserver.
pub(crate) fn record_last_runner(container_path: &Path, runner: &str) {
    let path = container_path.join(LAST_RUNNER_FILE);
    let _ = crate::util::atomic_write(&path, format!("{runner}\n"));
}

/// Read the runner recorded by [`record_last_runner`].
pub fn last_runner(container_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(container_path.join(LAST_RUNNER_FILE)).ok()?;
    let runner = raw.trim();
    if runner.is_empty() {
        None
    } else {
        Some(runner.to_string())
    }
}

/// Runner used by Kill: the last launch, then the container default, then wine.
fn kill_runner_name(container: &ContainerInfo) -> String {
    last_runner(&container.path)
        .or_else(|| trimmed(container.default_runner.as_deref()).map(str::to_string))
        .unwrap_or_else(|| "wine".to_string())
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
    let display = display_for(session, explicit_display);
    if session.mode == SessionMode::Terminal && display.is_none() {
        return Err(crate::launch::no_display_error());
    }
    // Old prefixes may predate the `z:` drive; repair before Wine sees the cwd.
    ensure_unix_drive(&container.path)?;
    let runner_name = effective_runner_name(container, options);
    let driver_name = trimmed(options.driver.as_deref())
        .or_else(|| trimmed(container.default_driver.as_deref()))
        .unwrap_or("system");
    let resolution = effective_resolution(options, container);
    validate_resolution(&resolution)?;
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
            sync_dxvk(container, &profile, false)?;
            Some(profile)
        }
        None => None,
    };

    let _ = crate::system_deps::ensure_runtime_shims(paths);
    let _ = crate::system_deps::ensure_runtime_shims(paths);
    let mut effective_env = container.default_env.clone();
    for (key, value) in &options.extra_env {
        effective_env.insert(key.clone(), value.clone());
    }
    let injection =
        inject::inject_container_components(paths, container, &effective_env, &mut |_line: &str| {})?;

    let runtime = runners::resolve(paths, &runner_name)?;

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

    let virtual_desktop = tool.is_none();
    match tool {
        None => {
            // Launch only the virtual desktop. Trailing `explorer.exe` spawned
            // extra overlapping legacy winefile windows; the desktop shell
            // itself now provides the taskbar and file manager.
            args.push("explorer".to_string());
            args.push(format!("/desktop=TermuxDeck,{resolution}"));
        }
        Some(tool) => {
            args.push(tool.command().to_string());
        }
    }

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
        game_env,
    });
    env::apply_runtime_environment(&mut child_env, &runtime.wine, runtime.wrapper.as_deref());
    env::normalize_library_path(&mut child_env, &prefix);
    for (key, value) in &options.extra_env {
        child_env.insert(key.clone(), value.clone());
    }
    if !injection.overrides.is_empty() {
        inject::merge_overrides(&mut child_env, &injection.overrides);
    }
    // Per-launch overrides must not drop the driver/runtime library dirs.
    env::normalize_library_path(&mut child_env, &prefix);
    env::add_library_path_if_exists(
        &mut child_env,
        &prefix,
        &crate::system_deps::runtime_lib_dir(paths),
    );
    env::add_library_path_if_exists(
        &mut child_env,
        &prefix,
        &container.path.join(".tdeck-translator"),
    );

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
    let container = ensure_container(paths, name, WineArch::Win64)?;
    let runner_name = effective_runner_name(&container, options);
    record_last_runner(&container.path, &runner_name);
    let x11_backend = effective_x11_backend(options.x11_backend, container.default_x11_backend);

    // A Wayland compositor or a plain terminal still needs an X11 display for
    // Wine, so start or adopt the bridge before the plan embeds DISPLAY. The
    // presentation helper also handles the Xwayland -> Termux:X11 fallback and
    // the optional native Wayland (winewayland.drv) route.
    let native_requested = env::native_wayland_requested();
    let runner_supports_native = native_requested
        && launch::session_wayland_display(session).is_some()
        && runners::resolve(paths, &runner_name)
            .map(|runtime| env::runner_has_winewayland(&runtime.wine))
            .unwrap_or(false);
    let presentation =
        launch::select_presentation(session, x11_backend, runner_supports_native, log)?;
    let native_wayland = presentation.native_wayland;
    let wayland_display = presentation.wayland_display;
    let display = presentation.display;
    let mut x11 = presentation.x11;
    let planning_session = if native_wayland {
        SessionInfo {
            mode: SessionMode::Wayland,
            ..session.clone()
        }
    } else {
        session.clone()
    };

    // Validate the runner, driver, DXVK and resolution before executing.
    let mut plan = match build_container_plan_for(
        paths,
        &container,
        tool,
        &planning_session,
        display.as_deref(),
        options,
    ) {
        Ok(plan) => plan,
        Err(err) => {
            if launch::is_box64_missing(&err) {
                launch::log_box64_hint(log);
            }
            if let Some(guard) = x11.take() {
                log("stopping the X11 session");
                guard.stop(log);
            }
            return Err(err);
        }
    };
    if native_wayland {
        launch::apply_native_wayland(&mut plan, session.mode, wayland_display.as_deref());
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
    launch::log_session_env(&plan, log);

    if tool.is_none() {
        stop_previous_desktop_session(paths, &container, &runner_name, log);
    }

    launch::initialize_prefix(&plan, log);
    if let Ok(runtime) = runners::resolve(paths, &effective_runner_name(&container, options)) {
        let linked = runners::ensure_syswow64_builtins(&runtime, &container.path);
        if linked > 0 {
            log(&format!(
                "wow64: linked {linked} 32-bit Wine libraries into syswow64"
            ));
        }
    }
    if tool.is_none() {
        populate_desktop_shortcuts(paths, &container, log);
    }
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
    if let Some(x11) = x11.take() {
        log("stopping the X11 session");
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

/// Bound for `wineserver -k` during Desktop cleanup.
const WINESERVER_KILL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
/// Bound for `wineserver -w` so a wedged server cannot hang a Desktop launch.
const WINESERVER_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Bound for waiting for another Desktop `tdeck` process to finish cleanup.
const DESKTOP_HANDOFF_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
/// Poll cadence while waiting for a previous Desktop `tdeck` to exit.
const DESKTOP_HANDOFF_POLL: std::time::Duration = std::time::Duration::from_millis(100);

enum WineserverOutcome {
    Exited(ExitStatus),
    TimedOut,
    Missing,
    Failed(String),
}

fn run_wineserver_bounded(
    program: &str,
    base_args: &[String],
    flag: &str,
    prefix: &Path,
    timeout: std::time::Duration,
) -> WineserverOutcome {
    let mut command = Command::new(program);
    command
        .args(base_args)
        .arg(flag)
        .env_clear()
        .env("WINEPREFIX", prefix)
        .env("WINEDEBUG", "-all")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return WineserverOutcome::Missing;
        }
        Err(err) => return WineserverOutcome::Failed(err.to_string()),
    };
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return WineserverOutcome::Exited(status),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return WineserverOutcome::TimedOut;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return WineserverOutcome::Failed(err.to_string());
            }
        }
    }
}

/// Stop any previous Wine session for `container` before opening its virtual
/// desktop so Desktop launches never stack duplicate windows.
///
/// Runs the runner's own wrapped `wineserver -k` then `-w` (both bounded),
/// falling back to prefix process cleanup when the command is unavailable,
/// fails, times out, or leaves processes behind. Best effort: never fails.
pub(crate) fn stop_previous_desktop_session(
    paths: &DeckPaths,
    container: &ContainerInfo,
    runner_name: &str,
    log: &mut dyn FnMut(&str),
) {
    stop_previous_desktop_session_with_timeouts(
        paths,
        container,
        runner_name,
        WINESERVER_KILL_TIMEOUT,
        WINESERVER_WAIT_TIMEOUT,
        DESKTOP_HANDOFF_TIMEOUT,
        log,
    );
}

fn stop_previous_desktop_session_with_timeouts(
    paths: &DeckPaths,
    container: &ContainerInfo,
    runner_name: &str,
    kill_timeout: std::time::Duration,
    wait_timeout: std::time::Duration,
    handoff_timeout: std::time::Duration,
    log: &mut dyn FnMut(&str),
) {
    let mut needs_fallback = false;
    match runners::resolve(paths, runner_name) {
        Ok(runtime) => match runtime.wineserver_command() {
            Some(parts) if !parts.is_empty() => {
                let program = &parts[0];
                let base_args = &parts[1..];
                for (flag, timeout) in [("-k", kill_timeout), ("-w", wait_timeout)] {
                    match run_wineserver_bounded(program, base_args, flag, &container.path, timeout)
                    {
                        WineserverOutcome::Exited(status) if status.success() => {}
                        WineserverOutcome::Exited(status) => {
                            log(&format!(
                                "desktop cleanup: wineserver {flag} for '{}' exited with {status}",
                                container.name
                            ));
                        }
                        WineserverOutcome::TimedOut => {
                            log(&format!(
                                "desktop cleanup: wineserver {flag} for '{}' timed out after {}ms",
                                container.name,
                                timeout.as_millis()
                            ));
                            needs_fallback = true;
                        }
                        WineserverOutcome::Missing => {
                            log("desktop cleanup: wineserver not found; killing prefix processes directly");
                            needs_fallback = true;
                        }
                        WineserverOutcome::Failed(err) => {
                            log(&format!(
                                "desktop cleanup: wineserver {flag} failed for '{}': {err}",
                                container.name
                            ));
                            needs_fallback = true;
                        }
                    }
                }
            }
            _ => {
                log("desktop cleanup: runner has no wineserver; killing prefix processes directly");
                needs_fallback = true;
            }
        },
        Err(err) => {
            log(&format!(
                "desktop cleanup: runner '{runner_name}' unavailable ({err}); killing prefix processes directly"
            ));
            needs_fallback = true;
        }
    }
    if !needs_fallback {
        let remaining = crate::telemetry::prefix_process_ids(&container.path);
        if !remaining.is_empty() {
            log(&format!(
                "desktop cleanup: {} Wine process(es) still running; killing them",
                remaining.len()
            ));
            needs_fallback = true;
        }
    }
    if needs_fallback {
        kill_prefix_processes(&container.path);
        kill_cmdline_prefix_processes(&container.path);
    }
    wait_for_previous_desktop_processes_for(
        &container.name,
        Path::new("/proc"),
        std::process::id(),
        handoff_timeout,
        log,
    );
}

fn is_tdeck_executable_arg(arg: &[u8]) -> bool {
    let text = String::from_utf8_lossy(arg);
    Path::new(text.trim())
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "tdeck")
}

/// Does a process argv describe `tdeck container desktop <container_name>`?
///
/// `args` includes argv0. Flags before the subcommand are allowed; a plain
/// `tdeck tui` or `tdeck --gui-worker` does not match.
pub(crate) fn cmdline_is_container_desktop_for(args: &[&[u8]], container_name: &str) -> bool {
    let Some((argv0, rest)) = args.split_first() else {
        return false;
    };
    if !is_tdeck_executable_arg(argv0) {
        return false;
    }
    let name = container_name.as_bytes();
    rest.windows(3)
        .any(|window| window[0] == b"container" && window[1] == b"desktop" && window[2] == name)
}

/// Other live `tdeck` processes running `container desktop <container_name>`.
pub(crate) fn other_desktop_tdeck_processes_in(
    proc_root: &Path,
    container_name: &str,
    exclude_pid: u32,
) -> Vec<u32> {
    let mut ids = Vec::new();
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return ids;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if pid == exclude_pid {
            continue;
        }
        let dir = entry.path();
        if process_dir_is_zombie(&dir) {
            continue;
        }
        let Ok(cmdline) = std::fs::read(dir.join("cmdline")) else {
            continue;
        };
        let args: Vec<&[u8]> = cmdline
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .collect();
        if cmdline_is_container_desktop_for(&args, container_name) {
            ids.push(pid);
        }
    }
    ids.sort_unstable();
    ids
}

fn process_dir_is_zombie(proc_pid_dir: &Path) -> bool {
    if let Ok(stat) = std::fs::read_to_string(proc_pid_dir.join("stat")) {
        if let Some((_, rest)) = stat.rsplit_once(')') {
            if let Some(state) = rest.trim_start().chars().next() {
                return state == 'Z' || state == 'X';
            }
        }
    }
    if let Ok(status) = std::fs::read_to_string(proc_pid_dir.join("status")) {
        for line in status.lines() {
            if let Some(value) = line.strip_prefix("State:") {
                return value
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(|state| state == 'Z' || state == 'X');
            }
        }
    }
    false
}

/// Bounded wait for other Desktop `tdeck` processes (same container) to finish
/// their cleanup and exit before this launch starts Wine in the shared prefix.
fn wait_for_previous_desktop_processes_for(
    container_name: &str,
    proc_root: &Path,
    exclude_pid: u32,
    timeout: std::time::Duration,
    log: &mut dyn FnMut(&str),
) {
    let initial = other_desktop_tdeck_processes_in(proc_root, container_name, exclude_pid);
    if initial.is_empty() {
        return;
    }
    let list = initial
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    log(&format!(
        "waiting for previous Desktop tdeck process(es) {list} to exit"
    ));
    let start = std::time::Instant::now();
    loop {
        let remaining = other_desktop_tdeck_processes_in(proc_root, container_name, exclude_pid);
        if remaining.is_empty() {
            log(&format!(
                "previous Desktop tdeck process(es) exited after {}ms; continuing",
                start.elapsed().as_millis()
            ));
            return;
        }
        if start.elapsed() >= timeout {
            let list = remaining
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            log(&format!(
                "warning: previous Desktop tdeck process(es) {list} still running after {}s; continuing",
                timeout.as_secs()
            ));
            return;
        }
        std::thread::sleep(DESKTOP_HANDOFF_POLL.min(timeout.saturating_sub(start.elapsed())));
    }
}

const DESKTOP_UTILITY_LAUNCHERS: [(&str, &str); 4] = [
    ("Winecfg.bat", "winecfg.exe"),
    ("Taskmgr.bat", "taskmgr.exe"),
    ("CMD.bat", "cmd.exe"),
    ("FileManager.bat", "winefile.exe"),
];

fn sanitize_launcher_stem(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                || c.is_control()
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    cleaned
        .trim()
        .trim_end_matches(['.', ' '])
        .trim()
        .to_string()
}

fn sanitize_user_component(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.').to_string();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        String::new()
    } else {
        trimmed
    }
}

fn desktop_user_from_env() -> String {
    ["USER", "LOGNAME"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .map(|value| sanitize_user_component(&value))
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| "xuser".to_string())
}

fn windows_quote(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\\\""))
}

/// Map a host path to a Windows path for the container: files under
/// `<container>/drive_c` become `C:\...`, everything else uses Wine's `Z:`
/// drive (`/` -> `Z:\`).
fn windows_path_for(container_path: &Path, path: &Path) -> String {
    let drive_c = container_path.join("drive_c");
    let (drive, rest) = match path.strip_prefix(&drive_c) {
        Ok(rest) => ("C:", rest),
        Err(_) => ("Z:", path.strip_prefix("/").unwrap_or(path)),
    };
    let mut parts = Vec::new();
    for component in rest.components() {
        if let std::path::Component::Normal(name) = component {
            parts.push(name.to_string_lossy().to_string());
        }
    }
    format!("{drive}\\{}", parts.join("\\"))
}

fn game_launcher_content(game: &crate::models::GameConfig, container_path: &Path) -> String {
    let executable = game.executable_path(container_path);
    let executable_win = windows_path_for(container_path, &executable);
    let working_dir = game.resolved_working_dir(container_path);
    let working_dir_win = windows_path_for(container_path, &working_dir);
    let mut command = format!("start \"\" {}", windows_quote(&executable_win));
    for arg in &game.args {
        command.push(' ');
        command.push_str(&windows_quote(arg));
    }
    format!(
        "@echo off\r\ncd /d {}\r\n{command}\r\n",
        windows_quote(&working_dir_win)
    )
}

fn launcher_file_name(game: &crate::models::GameConfig, used: &mut BTreeSet<String>) -> String {
    let title = sanitize_launcher_stem(&game.title);
    let id = sanitize_launcher_stem(&game.id);
    let base = if !title.is_empty() {
        title
    } else if !id.is_empty() {
        id
    } else {
        "game".to_string()
    };
    let mut candidate = base.clone();
    let mut suffix = 2;
    while used.contains(&candidate.to_ascii_lowercase()) {
        candidate = format!("{base}_{suffix}");
        suffix += 1;
    }
    used.insert(candidate.to_ascii_lowercase());
    format!("{candidate}.bat")
}

/// Write clickable game launchers and Wine utilities into the container user's
/// Desktop, Public Desktop and any existing non-Public user desktops. Never
/// removes unrelated files; known `.bat` launchers are overwritten
/// idempotently. Returns the number of game launchers.
pub(crate) fn populate_desktop_shortcuts_with(
    paths: &DeckPaths,
    container: &ContainerInfo,
    raw_user: &str,
    log: &mut dyn FnMut(&str),
) -> usize {
    let user = {
        let sanitized = sanitize_user_component(raw_user);
        if sanitized.is_empty() {
            "xuser".to_string()
        } else {
            sanitized
        }
    };
    let users_dir = container.path.join("drive_c/users");
    let user_desktop = users_dir.join(&user).join("Desktop");
    let public_desktop = users_dir.join("Public").join("Desktop");
    let mut desktops = vec![user_desktop.clone()];
    if public_desktop != user_desktop {
        desktops.push(public_desktop.clone());
    }
    if let Ok(entries) = std::fs::read_dir(&users_dir) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        for name in names {
            if name == "Public" || name == user {
                continue;
            }
            let desktop = users_dir.join(&name).join("Desktop");
            if !desktops.contains(&desktop) {
                desktops.push(desktop);
            }
        }
    }
    let mut live_desktops = Vec::new();
    for desktop in desktops {
        match std::fs::create_dir_all(&desktop) {
            Ok(()) => live_desktops.push(desktop),
            Err(err) => log(&format!(
                "desktop shortcuts: cannot create {}: {err}",
                desktop.display()
            )),
        }
    }
    if live_desktops.is_empty() {
        return 0;
    }

    let mut files: Vec<(String, String)> = Vec::new();
    let mut used = BTreeSet::new();
    for (name, command) in DESKTOP_UTILITY_LAUNCHERS {
        used.insert(name.trim_end_matches(".bat").to_ascii_lowercase());
        files.push((
            name.to_string(),
            format!("@echo off\r\nstart \"\" {command}\r\n"),
        ));
    }
    let games = match crate::config::load_games(&paths.games_dir()) {
        Ok(games) => games,
        Err(err) => {
            log(&format!("desktop shortcuts: could not load games: {err}"));
            Vec::new()
        }
    };
    for game in &games {
        let file_name = launcher_file_name(game, &mut used);
        files.push((file_name, game_launcher_content(game, &container.path)));
    }

    for desktop in &live_desktops {
        for (name, content) in &files {
            let target = desktop.join(name);
            if let Err(err) = std::fs::write(&target, content.as_bytes()) {
                log(&format!(
                    "desktop shortcuts: cannot write {}: {err}",
                    target.display()
                ));
            }
        }
    }

    log(&format!(
        "desktop shortcuts: {} game(s) + {} utilities -> drive_c/users/{user}/Desktop, Public/Desktop",
        games.len(),
        DESKTOP_UTILITY_LAUNCHERS.len()
    ));
    games.len()
}

fn populate_desktop_shortcuts(
    paths: &DeckPaths,
    container: &ContainerInfo,
    log: &mut dyn FnMut(&str),
) -> usize {
    let user = desktop_user_from_env();
    populate_desktop_shortcuts_with(paths, container, &user, log)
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

/// Resolve an ad-hoc executable path into a host path.
///
/// Relative Windows paths map into `drive_c`, absolute host paths are kept and
/// anything else is resolved against the current directory.
fn resolve_ad_hoc_exe(container_path: &Path, exe_path: &Path) -> PathBuf {
    let raw = exe_path.to_string_lossy();
    let normalised = raw.replace('\\', "/");
    if let Some(rest) = normalised
        .strip_prefix("C:/")
        .or_else(|| normalised.strip_prefix("c:/"))
    {
        return container_path.join("drive_c").join(rest);
    }
    let path = PathBuf::from(&normalised);
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn build_ad_hoc_plan_for(
    paths: &DeckPaths,
    container: &ContainerInfo,
    exe_path: &Path,
    session: &SessionInfo,
    explicit_display: Option<&str>,
    options: &ContainerLaunchOptions,
) -> Result<LaunchPlan> {
    let display = display_for(session, explicit_display);
    if session.mode == SessionMode::Terminal && display.is_none() {
        return Err(crate::launch::no_display_error());
    }
    ensure_unix_drive(&container.path)?;
    let runner_name = effective_runner_name(container, options);
    let driver_name = trimmed(options.driver.as_deref())
        .or_else(|| trimmed(container.default_driver.as_deref()))
        .unwrap_or("system");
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
            sync_dxvk(container, &profile, false)?;
            Some(profile)
        }
        None => None,
    };

    let mut effective_env = container.default_env.clone();
    for (key, value) in &options.extra_env {
        effective_env.insert(key.clone(), value.clone());
    }
    let injection =
        inject::inject_container_components(paths, container, &effective_env, &mut |_line: &str| {})?;

    let runtime = runners::resolve(paths, &runner_name)?;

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

    let executable = resolve_ad_hoc_exe(&container.path, exe_path);
    if !executable.is_file() {
        return Err(Error::Launch(format!(
            "executable not found: {}",
            executable.display()
        )));
    }
    let mut command_prefix = runtime.command_prefix();
    if command_prefix.is_empty() {
        return Err(Error::Launch("empty Wine command".into()));
    }
    let program = PathBuf::from(command_prefix.remove(0));
    let mut args = command_prefix;
    args.push(executable.to_string_lossy().to_string());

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
        game_env,
    });
    env::apply_runtime_environment(&mut child_env, &runtime.wine, runtime.wrapper.as_deref());
    env::normalize_library_path(&mut child_env, &prefix);
    for (key, value) in &options.extra_env {
        child_env.insert(key.clone(), value.clone());
    }
    if !injection.overrides.is_empty() {
        inject::merge_overrides(&mut child_env, &injection.overrides);
    }
    // Per-launch overrides must not drop the driver/runtime library dirs.
    env::normalize_library_path(&mut child_env, &prefix);
    env::add_library_path_if_exists(
        &mut child_env,
        &prefix,
        &crate::system_deps::runtime_lib_dir(paths),
    );
    env::add_library_path_if_exists(
        &mut child_env,
        &prefix,
        &container.path.join(".tdeck-translator"),
    );

    Ok(LaunchPlan {
        program,
        args,
        env: child_env,
        cwd: container.path.clone(),
        mode: session.mode,
        display,
        virtual_desktop: false,
        wineserver: runtime.wineserver.clone(),
        wineserver_wrapper: runtime.wineserver_wrapper.clone(),
    })
}

/// Build the command for an ad-hoc `.exe` inside a container.
pub fn plan_ad_hoc_exe(
    paths: &DeckPaths,
    container: &str,
    exe_path: &Path,
    session: &SessionInfo,
    options: &ContainerLaunchOptions,
) -> Result<LaunchPlan> {
    let container = ensure_container(paths, container, WineArch::Win64)?;
    build_ad_hoc_plan_for(paths, &container, exe_path, session, None, options)
}

/// Run an ad-hoc `.exe` with only driver/DXVK overrides.
pub fn run_ad_hoc_exe(
    paths: &DeckPaths,
    container: &str,
    exe_path: &Path,
    driver: Option<&str>,
    dxvk: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    let session = crate::session::detect();
    let options = ContainerLaunchOptions {
        driver: driver.map(str::to_string),
        dxvk: dxvk.map(str::to_string),
        ..ContainerLaunchOptions::default()
    };
    run_ad_hoc_exe_with(paths, container, exe_path, &session, &options, log)
}

/// Run an ad-hoc `.exe` with full launch options.
pub fn run_ad_hoc_exe_with(
    paths: &DeckPaths,
    container: &str,
    exe_path: &Path,
    session: &SessionInfo,
    options: &ContainerLaunchOptions,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    let container_info = ensure_container(paths, container, WineArch::Win64)?;
    // Reject a missing executable before starting any X11 bridge; otherwise a
    // terminal session would wait for a display it does not need.
    let resolved = resolve_ad_hoc_exe(&container_info.path, exe_path);
    if !resolved.is_file() {
        return Err(Error::Launch(format!(
            "executable not found: {}",
            resolved.display()
        )));
    }
    let runner_name = effective_runner_name(&container_info, options);
    let x11_backend = effective_x11_backend(
        options.x11_backend,
        container_info.default_x11_backend,
    );
    let native_requested = env::native_wayland_requested();
    let runner_supports_native = native_requested
        && launch::session_wayland_display(session).is_some()
        && runners::resolve(paths, &runner_name)
            .map(|runtime| env::runner_has_winewayland(&runtime.wine))
            .unwrap_or(false);
    let presentation =
        launch::select_presentation(session, x11_backend, runner_supports_native, log)?;
    let native_wayland = presentation.native_wayland;
    let wayland_display = presentation.wayland_display;
    let display = presentation.display;
    let mut x11 = presentation.x11;
    let planning_session = if native_wayland {
        SessionInfo {
            mode: SessionMode::Wayland,
            ..session.clone()
        }
    } else {
        session.clone()
    };

    let mut plan = match build_ad_hoc_plan_for(
        paths,
        &container_info,
        exe_path,
        &planning_session,
        display.as_deref(),
        options,
    ) {
        Ok(plan) => plan,
        Err(err) => {
            if launch::is_box64_missing(&err) {
                launch::log_box64_hint(log);
            }
            if let Some(guard) = x11.take() {
                log("stopping the X11 session");
                guard.stop(log);
            }
            return Err(err);
        }
    };
    if native_wayland {
        launch::apply_native_wayland(&mut plan, session.mode, wayland_display.as_deref());
    }

    record_last_runner(&container_info.path, &runner_name);
    log(&format!("container: {container}"));
    log(&format!("mode: {} (ad-hoc executable)", session.mode));
    log(&format!("exec: {}", plan.describe()));
    launch::log_session_env(&plan, log);

    launch::initialize_prefix(&plan, log);
    if let Ok(runtime) = runners::resolve(paths, &effective_runner_name(&container_info, options)) {
        let linked = runners::ensure_syswow64_builtins(&runtime, &container_info.path);
        if linked > 0 {
            log(&format!(
                "wow64: linked {linked} 32-bit Wine libraries into syswow64"
            ));
        }
    }
    let result = launch::execute(&plan, log);
    launch::wait_for_wineserver(&plan, log);
    launch::shutdown_wineserver(&plan, log);
    if let Some(guard) = x11.take() {
        log("stopping the X11 session");
        guard.stop(log);
    }
    result
}

/// Summary of a global `KILL ALL WINE` sweep.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WineKillSummary {
    pub prefixes: usize,
    pub processes: usize,
    pub failures: Vec<String>,
}

impl WineKillSummary {
    pub fn message(&self) -> String {
        let mut message = format!(
            "stopped {} prefix(es), killed {} process(es)",
            self.prefixes, self.processes
        );
        if !self.failures.is_empty() {
            message.push_str("; failed: ");
            message.push_str(&self.failures.join(", "));
        }
        message
    }
}

/// Best-effort SIGKILL of one process. Returns whether `kill` succeeded.
fn sigkill_pid(pid: u32) -> bool {
    Command::new("kill")
        .args(["-9", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Does a NUL-separated `/proc/<pid>/cmdline` contain `prefix`'s path bytes?
///
/// A trailing slash in `prefix` is ignored. The match must start and end on a
/// path boundary so sibling prefixes (`containers/live` vs
/// `containers/live-2`) are not confused.
fn cmdline_has_prefix_bytes(cmdline: &[u8], prefix: &Path) -> bool {
    let mut needle = prefix.as_os_str().as_encoded_bytes();
    while let Some(stripped) = needle.strip_suffix(b"/") {
        needle = stripped;
    }
    if needle.is_empty() {
        return false;
    }

    let is_path_byte =
        |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/');
    cmdline
        .windows(needle.len())
        .enumerate()
        .any(|(start, window)| {
            if window != needle {
                return false;
            }
            if start > 0 && is_path_byte(cmdline[start - 1]) {
                return false;
            }
            match cmdline.get(start + needle.len()) {
                None => true,
                Some(&next) => next == 0 || next == b'/' || !is_path_byte(next),
            }
        })
}

/// SIGKILL Wine-family processes whose command line names `prefix`.
///
/// A Wine process can lose or never expose its `WINEPREFIX` environment while
/// keeping the container path on its command line, so the environment scan is
/// not enough on its own.
fn kill_cmdline_prefix_processes(prefix: &Path) {
    for pid in crate::telemetry::wine_process_ids() {
        let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        if cmdline_has_prefix_bytes(&cmdline, prefix) {
            let _ = sigkill_pid(pid);
        }
    }
}

/// SIGKILL every process whose environment points at `prefix`, then the Wine
/// processes whose command line carries the prefix, then fall back to `pkill`.
fn kill_prefix_processes(prefix: &Path) {
    for pid in crate::telemetry::prefix_process_ids(prefix) {
        let _ = sigkill_pid(pid);
    }
    kill_cmdline_prefix_processes(prefix);
    let pattern = prefix.to_string_lossy().to_string();
    let _ = Command::new("pkill")
        .args(["-9", "-f", pattern.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Try the runner's own wrapped `wineserver -k`. Missing servers are not
/// failures; only a real spawn error becomes a human-readable message.
fn try_kill_wineserver(
    paths: &DeckPaths,
    runner_name: &str,
    prefix: &Path,
    label: &str,
) -> Option<String> {
    let runtime = runners::resolve(paths, runner_name).ok()?;
    let mut command = runtime.wineserver_command()?;
    let program = command.remove(0);
    match Command::new(&program)
        .args(&command)
        .env_clear()
        .env("WINEPREFIX", prefix)
        .env("WINEDEBUG", "-all")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(_) => None,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(format!("wineserver -k failed for '{label}'")),
    }
}

/// Best-effort stop of one container using its own runner, never `$PATH`.
///
/// A missing `wineserver` must not surface as `os error 2`: every prefix
/// process is SIGKILLed afterwards and the result is always `Ok`.
pub fn kill_container(paths: &DeckPaths, name: &str) -> Result<()> {
    let container = load_container(paths, name)?;
    let runner_name = kill_runner_name(&container);
    let _ = try_kill_wineserver(paths, &runner_name, &container.path, name);
    // Give the server a moment to tear its services down before SIGKILLing.
    std::thread::sleep(std::time::Duration::from_millis(200));
    kill_prefix_processes(&container.path);
    // Services spawned while shutting down can outlive the first sweep; one
    // bounded rescan catches them.
    std::thread::sleep(std::time::Duration::from_millis(200));
    kill_cmdline_prefix_processes(&container.path);
    Ok(())
}

/// Stop every Wine prefix in this deck, then sweep the whole Wine family.
///
/// Never panics and never returns an error; the summary says what happened.
pub fn kill_all_wine(paths: &DeckPaths) -> WineKillSummary {
    let mut summary = WineKillSummary::default();
    let mut killed = BTreeSet::new();

    match std::fs::read_dir(paths.containers_dir()) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                summary.prefixes += 1;
                let runner_name = load_container(paths, &name)
                    .ok()
                    .map(|container| kill_runner_name(&container))
                    .unwrap_or_else(|| "wine".to_string());
                if let Some(failure) = try_kill_wineserver(paths, &runner_name, &path, &name) {
                    summary.failures.push(failure);
                }
                for pid in crate::telemetry::prefix_process_ids(&path) {
                    if !killed.contains(&pid) && sigkill_pid(pid) {
                        killed.insert(pid);
                    }
                }
            }
        }
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            summary
                .failures
                .push("could not scan the containers directory".to_string());
        }
        Err(_) => {}
    }

    for pid in crate::telemetry::wine_process_ids() {
        if killed.contains(&pid) {
            continue;
        }
        if sigkill_pid(pid) {
            killed.insert(pid);
        }
    }

    summary.processes = killed.len();
    summary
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
    use std::time::{Duration, Instant};

    fn session(tmp: &std::path::Path, mode: SessionMode) -> SessionInfo {
        SessionInfo {
            mode,
            runtime_dir: tmp.to_path_buf(),
            wayland_socket: None,
            x11_socket: None,
            display: (mode == SessionMode::X11).then(|| ":0".to_string()),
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
            &session(tmp.path(), SessionMode::X11),
        )
        .unwrap();
        assert_eq!(plan.args[0], "explorer");
        assert_eq!(plan.args[1], "/desktop=TermuxDeck,1920x1080");
        assert_eq!(plan.args.len(), 2);
        assert!(!plan.args.iter().any(|arg| arg == "explorer.exe"));
        assert!(plan.virtual_desktop);
        assert_eq!(plan.cwd, paths.containers_dir().join("direct"));
        assert_eq!(plan.env["BOX64_DYNAREC_BIGBLOCK"], "3");
        assert_eq!(plan.env["DISPLAY"], ":0");
        assert_eq!(plan.env["TMPDIR"], format!("{}/tmp", crate::paths::prefix_dir().display()));
        assert!(plan.env["VK_ICD_FILENAMES"].ends_with("icd.json"));
    }

    #[test]
    fn plan_container_launch_repairs_a_missing_unix_drive() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        let info = create_container(&paths, "direct", WineArch::Win64).unwrap();
        let link = info.path.join("dosdevices/z:");
        fs::remove_file(&link).unwrap();
        assert!(link.symlink_metadata().is_err());

        plan_container_launch(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::X11),
        )
        .unwrap();

        assert_eq!(fs::read_link(&link).unwrap(), std::path::PathBuf::from("/"));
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
            &session(tmp.path(), SessionMode::X11),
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
        assert!(result.is_ok());
    }

    #[test]
    fn kill_container_reports_a_missing_container() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        assert!(kill_container(&paths, "ghost").is_err());
    }

    #[test]
    fn cmdline_prefix_bytes_matches_the_container_path_only() {
        let cmdline =
            b"box64\0wine\0/data/deck/containers/live/drive_c/windows/explorer.exe\0";
        let prefix = Path::new("/data/deck/containers/live");

        assert!(cmdline_has_prefix_bytes(cmdline, prefix));
        assert!(cmdline_has_prefix_bytes(
            cmdline,
            Path::new("/data/deck/containers/live/")
        ));
        assert!(!cmdline_has_prefix_bytes(
            cmdline,
            Path::new("/data/deck/containers/live-2")
        ));
        assert!(!cmdline_has_prefix_bytes(
            cmdline,
            Path::new("/data/deck/containers/sub")
        ));
    }

    #[test]
    fn cmdline_prefix_bytes_requires_a_path_boundary() {
        let prefix = Path::new("/x/deck/containers/live");

        assert!(cmdline_has_prefix_bytes(
            b"wine\0/x/deck/containers/live\0",
            prefix
        ));
        assert!(cmdline_has_prefix_bytes(
            b"wine\0/x/deck/containers/live/drive_c\0",
            prefix
        ));
        assert!(!cmdline_has_prefix_bytes(
            b"wine\0/x/deck/containers/live2\0",
            prefix
        ));
        assert!(!cmdline_has_prefix_bytes(
            b"wine\0/x/deck/containers/live/drive_c\0",
            Path::new("/deck/containers/live")
        ));
        assert!(!cmdline_has_prefix_bytes(b"wine\0--prefix=/other\0", prefix));
    }

    #[test]
    fn kill_all_wine_on_empty_deck_reports_success() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let summary = kill_all_wine(&paths);
        assert_eq!(summary.prefixes, 0);
        assert!(summary.failures.is_empty());
        assert!(summary
            .message()
            .starts_with("stopped 0 prefix(es), killed "));
        assert!(!summary.message().contains("os error 2"));
    }

    #[test]
    fn kill_all_wine_counts_every_container_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "one", WineArch::Win64).unwrap();
        create_container(&paths, "two", WineArch::Win64).unwrap();
        let summary = kill_all_wine(&paths);
        assert_eq!(summary.prefixes, 2);
        assert!(!summary.message().contains("os error 2"));
    }

    #[test]
    fn kill_summary_message_lists_failures() {
        let summary = WineKillSummary {
            prefixes: 2,
            processes: 3,
            failures: vec!["wineserver -k failed for 'one'".into()],
        };
        assert_eq!(
            summary.message(),
            "stopped 2 prefix(es), killed 3 process(es); failed: wineserver -k failed for 'one'"
        );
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
            &session(tmp.path(), SessionMode::X11),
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
            &session(tmp.path(), SessionMode::X11),
            &options,
        )
        .unwrap();
        assert_eq!(plan.args[0], "explorer");
        assert_eq!(plan.args[1], "/desktop=TermuxDeck,800x600");
        assert_eq!(plan.args.len(), 2);
        assert!(!plan.args.iter().any(|arg| arg == "explorer.exe"));

        let invalid = ContainerLaunchOptions {
            resolution: Some("nope".into()),
            ..ContainerLaunchOptions::default()
        };
        let err = plan_container_launch_with(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::X11),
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
    fn gui_tools_open_their_own_window() {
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
                &session(tmp.path(), SessionMode::X11),
            )
            .unwrap();
            assert_eq!(plan.args.last().map(String::as_str), Some(command));
            assert!(!plan.args.iter().any(|arg| arg.starts_with("/desktop=")));
            assert!(!plan.virtual_desktop);
        }
    }

    #[test]
    fn command_prompt_stays_direct() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let plan = plan_container_launch(
            &paths,
            "direct",
            Some(ContainerTool::Cmd),
            &session(tmp.path(), SessionMode::X11),
        )
        .unwrap();
        assert_eq!(plan.args.last().map(String::as_str), Some("cmd"));
        assert!(!plan.args.iter().any(|arg| arg == "explorer"));
        assert!(!plan.virtual_desktop);
    }

    #[test]
    fn file_manager_fallback_swaps_in_explorer() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let plan = plan_container_launch(
            &paths,
            "direct",
            Some(ContainerTool::FileManager),
            &session(tmp.path(), SessionMode::X11),
        )
        .unwrap();
        let fallback = file_manager_fallback(&plan);
        assert_eq!(
            fallback.args.last().map(String::as_str),
            Some("explorer.exe")
        );
        assert!(!fallback.args.iter().any(|arg| arg == "explorer"));
        assert!(!fallback.virtual_desktop);
    }

    #[test]
    fn terminal_plan_uses_an_explicit_display() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        let container = create_container(&paths, "direct", WineArch::Win64).unwrap();

        let plan = build_container_plan_for(
            &paths,
            &container,
            None,
            &session(tmp.path(), SessionMode::Terminal),
            Some(":0"),
            &ContainerLaunchOptions::default(),
        )
        .unwrap();
        assert_eq!(plan.mode, SessionMode::Terminal);
        assert_eq!(plan.display.as_deref(), Some(":0"));
        assert_eq!(plan.env["DISPLAY"], ":0");
    }

    #[test]
    fn terminal_plan_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let err = plan_container_launch(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::Terminal),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("start termux-x11 :0"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn ad_hoc_plan_runs_the_exe_without_explorer() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        let info = create_container(&paths, "direct", WineArch::Win64).unwrap();
        let exe = info.path.join("drive_c/game.exe");
        fs::write(&exe, b"MZ").unwrap();

        let options = ContainerLaunchOptions {
            runner: Some("proton-wine".into()),
            ..ContainerLaunchOptions::default()
        };
        let plan = plan_ad_hoc_exe(
            &paths,
            "direct",
            &exe,
            &session(tmp.path(), SessionMode::X11),
            &options,
        )
        .unwrap();
        assert!(plan.program.ends_with("runners/proton-wine/bin/wine"));
        assert_eq!(plan.args.last().map(String::as_str), Some(exe.to_str().unwrap()));
        assert!(!plan.args.iter().any(|arg| arg == "explorer"));
        assert!(!plan.args.iter().any(|arg| arg.starts_with("/desktop=")));
        assert!(!plan.virtual_desktop);
    }

    #[test]
    fn ad_hoc_windows_path_maps_into_drive_c() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        let info = create_container(&paths, "direct", WineArch::Win64).unwrap();
        let exe = info.path.join("drive_c/Games/test.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"MZ").unwrap();

        let plan = plan_ad_hoc_exe(
            &paths,
            "direct",
            std::path::Path::new("C:\\Games\\test.exe"),
            &session(tmp.path(), SessionMode::X11),
            &ContainerLaunchOptions::default(),
        )
        .unwrap();
        assert_eq!(
            plan.args.last().map(String::as_str),
            Some(exe.to_str().unwrap())
        );
    }

    #[test]
    fn ad_hoc_missing_exe_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let err = plan_ad_hoc_exe(
            &paths,
            "direct",
            std::path::Path::new("C:/missing.exe"),
            &session(tmp.path(), SessionMode::X11),
            &ContainerLaunchOptions::default(),
        )
        .unwrap_err();
        match err {
            Error::Launch(message) => assert!(message.contains("executable not found")),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn run_ad_hoc_exe_with_fails_fast_before_x11_for_missing_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let started = Instant::now();
        let err = run_ad_hoc_exe_with(
            &paths,
            "direct",
            std::path::Path::new("/nonexistent/game.exe"),
            &session(tmp.path(), SessionMode::Terminal),
            &ContainerLaunchOptions::default(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "missing executable must not wait for X11"
        );
        match err {
            Error::Launch(message) => assert!(message.contains("executable not found")),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn ad_hoc_extra_env_reaches_the_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        let info = create_container(&paths, "direct", WineArch::Win64).unwrap();
        let exe = info.path.join("drive_c/game.exe");
        fs::write(&exe, b"MZ").unwrap();

        let options = ContainerLaunchOptions {
            extra_env: BTreeMap::from([("HUD".to_string(), "1".to_string())]),
            ..ContainerLaunchOptions::default()
        };
        let plan = plan_ad_hoc_exe(
            &paths,
            "direct",
            &exe,
            &session(tmp.path(), SessionMode::X11),
            &options,
        )
        .unwrap();
        assert_eq!(plan.env["HUD"], "1");
    }

    #[test]
    fn last_runner_round_trips_and_wins_for_kill() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let info = create_container(&paths, "direct", WineArch::Win64).unwrap();
        assert_eq!(last_runner(&info.path), None);

        record_last_runner(&info.path, "fast");
        assert_eq!(last_runner(&info.path).as_deref(), Some("fast"));
        assert_eq!(kill_runner_name(&info), "fast");

        // Without a recorded launch the stored default is used.
        create_container(&paths, "other", WineArch::Win64).unwrap();
        set_container_runner(&paths, "other", Some("slow")).unwrap();
        let other = load_container(&paths, "other").unwrap();
        assert_eq!(last_runner(&other.path), None);
        assert_eq!(kill_runner_name(&other), "slow");

        // And an unconfigured container falls back to system wine.
        let plain = create_container(&paths, "plain", WineArch::Win64).unwrap();
        assert_eq!(kill_runner_name(&plain), "wine");
    }

    #[test]
    fn container_component_injection_reaches_the_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        fake_runner(&paths, "proton-wine");
        create_container(&paths, "direct", WineArch::Win64).unwrap();

        let dll = crate::archive::vkd3d_dir(&paths).join("vk1/system32/d3d12.dll");
        fs::create_dir_all(dll.parent().unwrap()).unwrap();
        fs::write(&dll, b"vkd3d").unwrap();
        let env = BTreeMap::from([("TDECK_VKD3D".to_string(), "vk1".to_string())]);
        set_container_env(&paths, "direct", &env).unwrap();

        let plan = plan_container_launch(
            &paths,
            "direct",
            None,
            &session(tmp.path(), SessionMode::X11),
        )
        .unwrap();
        assert!(paths
            .containers_dir()
            .join("direct/drive_c/windows/system32/d3d12.dll")
            .is_file());
        let overrides = plan
            .env
            .get("WINEDLLOVERRIDES")
            .expect("injected overrides");
        assert!(overrides.split(';').any(|part| part == "d3d12=n,b"));
        assert!(overrides.split(';').any(|part| part == "d3d12core=n,b"));
    }

    #[test]
    fn resolution_precedence_falls_back_to_the_detector() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let container = create_container(&paths, "direct", WineArch::Win64).unwrap();
        let detect = || "1600x720".to_string();

        let options = ContainerLaunchOptions::default();
        assert_eq!(
            effective_resolution_with(&options, &container, &detect),
            "1600x720"
        );

        let mut with_default = container.clone();
        with_default.default_resolution = Some("1920x1080".into());
        assert_eq!(
            effective_resolution_with(&options, &with_default, &detect),
            "1920x1080"
        );

        let options = ContainerLaunchOptions {
            resolution: Some("800x600".into()),
            ..ContainerLaunchOptions::default()
        };
        assert_eq!(
            effective_resolution_with(&options, &with_default, &detect),
            "800x600"
        );
    }

    fn fake_exec_runner(paths: &DeckPaths, name: &str, wineserver_script: &str) {
        let dir = paths.runners_dir().join(name);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/wine"), b"#!/bin/sh\n").unwrap();
        let wineserver = dir.join("bin/wineserver");
        fs::write(&wineserver, wineserver_script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&wineserver).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&wineserver, permissions).unwrap();
    }

    #[test]
    fn desktop_cleanup_runs_wrapped_wineserver_kill_then_wait() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let container = create_container(&paths, "direct", WineArch::Win64).unwrap();
        let log_path = tmp.path().join("wineserver.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$1\" \"$WINEPREFIX\" \"$WINEDEBUG\" >> '{}'\n",
            log_path.display()
        );
        fake_exec_runner(&paths, "proton-wine", &script);

        let mut logs = Vec::new();
        stop_previous_desktop_session(&paths, &container, "proton-wine", &mut |line| {
            logs.push(line.to_string())
        });

        let text = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            vec![
                format!("-k|{}|-all", container.path.display()),
                format!("-w|{}|-all", container.path.display()),
            ]
        );
    }

    #[test]
    fn desktop_cleanup_bounds_a_hung_wineserver_wait() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let container = create_container(&paths, "direct", WineArch::Win64).unwrap();
        let script = "#!/bin/sh\nif [ \"$1\" = \"-w\" ]; then sleep 5; fi\n";
        fake_exec_runner(&paths, "proton-wine", script);

        let started = Instant::now();
        let mut logs = Vec::new();
        stop_previous_desktop_session_with_timeouts(
            &paths,
            &container,
            "proton-wine",
            Duration::from_millis(500),
            Duration::from_millis(150),
            Duration::from_millis(100),
            &mut |line| logs.push(line.to_string()),
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "wineserver -w should be bounded"
        );
        assert!(logs
            .iter()
            .any(|line| line.contains("wineserver -w") && line.contains("timed out")));
    }

    #[test]
    fn desktop_cleanup_missing_runner_is_best_effort() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let container = create_container(&paths, "direct", WineArch::Win64).unwrap();
        let mut logs = Vec::new();
        stop_previous_desktop_session(&paths, &container, "no-such-runner", &mut |line| {
            logs.push(line.to_string())
        });
        assert!(logs
            .iter()
            .any(|line| line.contains("unavailable") && line.contains("killing prefix")));
    }

    #[test]
    fn windows_path_maps_drive_c_and_z() {
        let container = Path::new("/deck/containers/direct");
        assert_eq!(
            windows_path_for(container, &container.join("drive_c/Games/App/game.exe")),
            "C:\\Games\\App\\game.exe"
        );
        assert_eq!(
            windows_path_for(container, Path::new("/sdcard/Download/My App/setup.exe")),
            "Z:\\sdcard\\Download\\My App\\setup.exe"
        );
        assert_eq!(windows_path_for(container, &container.join("drive_c")), "C:\\");
    }

    #[test]
    fn launcher_stems_are_sanitized() {
        assert_eq!(sanitize_launcher_stem("My: Game?"), "My_ Game_");
        assert_eq!(sanitize_launcher_stem(" a/b\\c*d\"e<f>g|h "), "a_b_c_d_e_f_g_h");
        assert_eq!(sanitize_launcher_stem("trailing... "), "trailing");
        assert_eq!(sanitize_launcher_stem(":?*"), "___");
    }

    #[test]
    fn desktop_shortcuts_are_populated_idempotently() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let container = create_container(&paths, "direct", WineArch::Win64).unwrap();

        let mut internal = crate::models::GameConfig::sample("game-one");
        internal.title = "My: Game?".to_string();
        internal.executable = "C:/Games/My Game/game.exe".to_string();
        internal.args = vec!["-windowed".into(), "--foo bar".into()];
        internal.container = "direct".to_string();
        crate::config::save_game(&paths.games_dir(), &internal).unwrap();

        let mut external = crate::models::GameConfig::sample("external");
        external.title = "Same".to_string();
        external.executable = "/sdcard/Download/Setup Folder/setup.exe".to_string();
        external.args = vec!["/quiet".into()];
        external.container = "direct".to_string();
        crate::config::save_game(&paths.games_dir(), &external).unwrap();

        let mut duplicate = crate::models::GameConfig::sample("other");
        duplicate.title = "Same".to_string();
        duplicate.executable = "C:/Games/other.exe".to_string();
        duplicate.container = "direct".to_string();
        crate::config::save_game(&paths.games_dir(), &duplicate).unwrap();

        // Pre-existing user dirs and unrelated files must be kept.
        let users = container.path.join("drive_c/users");
        let existing_user_desktop = users.join("steamuser/Desktop");
        fs::create_dir_all(&existing_user_desktop).unwrap();
        let user_desktop = users.join("xuser/Desktop");
        fs::create_dir_all(&user_desktop).unwrap();
        fs::write(user_desktop.join("keep.txt"), b"mine").unwrap();

        let mut logs = Vec::new();
        let count =
            populate_desktop_shortcuts_with(&paths, &container, "xuser", &mut |line| {
                logs.push(line.to_string())
            });
        assert_eq!(count, 3);
        assert!(logs.iter().any(|line| line
            == "desktop shortcuts: 3 game(s) + 4 utilities -> drive_c/users/xuser/Desktop, Public/Desktop"));

        for desktop in [
            user_desktop.clone(),
            users.join("Public/Desktop"),
            existing_user_desktop.clone(),
        ] {
            for utility in ["Winecfg.bat", "Taskmgr.bat", "CMD.bat", "FileManager.bat"] {
                let path = desktop.join(utility);
                assert!(path.is_file(), "missing {}", path.display());
                let content = fs::read_to_string(&path).unwrap();
                assert!(content.starts_with("@echo off\r\n"));
                assert!(content.contains("start \"\" "));
                assert!(content.contains(".exe"));
            }
            assert!(desktop.join("My_ Game_.bat").is_file());
            assert!(desktop.join("Same.bat").is_file());
            assert!(desktop.join("Same_2.bat").is_file());
        }

        let internal_bat = fs::read_to_string(user_desktop.join("My_ Game_.bat")).unwrap();
        assert!(internal_bat.contains("@echo off\r\n"));
        assert!(internal_bat.contains("cd /d \"C:\\Games\\My Game\"\r\n"));
        assert!(internal_bat.contains(
            "start \"\" \"C:\\Games\\My Game\\game.exe\" \"-windowed\" \"--foo bar\"\r\n"
        ));
        let external_bat = fs::read_to_string(user_desktop.join("Same.bat")).unwrap();
        assert!(external_bat.contains("cd /d \"Z:\\sdcard\\Download\\Setup Folder\"\r\n"));
        assert!(external_bat.contains(
            "start \"\" \"Z:\\sdcard\\Download\\Setup Folder\\setup.exe\" \"/quiet\"\r\n"
        ));
        assert_eq!(fs::read(user_desktop.join("keep.txt")).unwrap(), b"mine");
        let utility_content = fs::read_to_string(user_desktop.join("Winecfg.bat")).unwrap();
        assert_eq!(utility_content, "@echo off\r\nstart \"\" winecfg.exe\r\n");

        // Second call: same files, same content, no duplicates.
        fs::write(user_desktop.join("unrelated.txt"), b"stay").unwrap();
        let mut entries_before: Vec<String> = fs::read_dir(&user_desktop)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        entries_before.sort();
        let second =
            populate_desktop_shortcuts_with(&paths, &container, "xuser", &mut |_| {});
        assert_eq!(second, 3);
        let mut entries_after: Vec<String> = fs::read_dir(&user_desktop)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        entries_after.sort();
        assert_eq!(entries_before, entries_after);
        assert_eq!(
            fs::read_to_string(user_desktop.join("My_ Game_.bat")).unwrap(),
            internal_bat
        );
        assert!(user_desktop.join("unrelated.txt").is_file());
    }

    #[test]
    fn container_desktop_cmdline_matching_is_exact_and_ordered() {
        let name = "Desktop";
        assert!(cmdline_is_container_desktop_for(
            &[
                b"/data/data/com.termux/files/usr/bin/tdeck",
                b"container",
                b"desktop",
                b"Desktop",
            ],
            name
        ));
        assert!(cmdline_is_container_desktop_for(
            &[
                b"tdeck",
                b"--root",
                b"/tmp/deck",
                b"container",
                b"desktop",
                b"Desktop",
                b"--runner",
                b"fast",
            ],
            name
        ));
        assert!(!cmdline_is_container_desktop_for(
            &[b"tdeck", b"container", b"desktop", b"Other"],
            name
        ));
        assert!(!cmdline_is_container_desktop_for(
            &[b"tdeck", b"container", b"desktop", b"desktop"],
            name
        ));
        assert!(!cmdline_is_container_desktop_for(
            &[b"tdeck", b"container", b"tool", b"Desktop", b"cmd"],
            name
        ));
        assert!(!cmdline_is_container_desktop_for(
            &[b"tdeck", b"tui"],
            name
        ));
        assert!(!cmdline_is_container_desktop_for(
            &[b"tdeck", b"--gui-worker"],
            name
        ));
        assert!(!cmdline_is_container_desktop_for(
            &[b"/usr/bin/bash", b"container", b"desktop", b"Desktop"],
            name
        ));
    }

    #[test]
    fn fake_proc_finds_other_desktop_tdeck_processes() {
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path().join("proc");
        let make = |pid: &str, cmdline: &[u8], stat: Option<&str>| {
            let dir = proc_root.join(pid);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("cmdline"), cmdline).unwrap();
            if let Some(stat) = stat {
                fs::write(dir.join("stat"), stat).unwrap();
            }
        };
        make("100", b"/usr/bin/tdeck\0container\0desktop\0Desktop\0", None);
        make("200", b"/usr/bin/tdeck\0container\0desktop\0Desktop\0", None);
        make("201", b"tdeck\0container\0desktop\0Desktop\0--gui-worker\0", None);
        make("300", b"/usr/bin/tdeck\0container\0desktop\0Other\0", None);
        make("400", b"/usr/bin/tdeck\0tui\0", None);
        make("500", b"/usr/bin/tdeck\0--gui-worker\0", None);
        make(
            "600",
            b"/usr/bin/tdeck\0container\0desktop\0Desktop\0",
            Some("600 (tdeck) Z 1 1"),
        );
        make("700", b"/usr/bin/wine\0container\0desktop\0Desktop\0", None);

        assert_eq!(
            other_desktop_tdeck_processes_in(&proc_root, "Desktop", 100),
            vec![200, 201]
        );
        assert!(other_desktop_tdeck_processes_in(&proc_root, "Other", 100).contains(&300));
        assert!(other_desktop_tdeck_processes_in(&proc_root, "Desktop", 100)
            .iter()
            .all(|pid| *pid != 100));
    }

    #[test]
    fn desktop_handoff_wait_is_bounded_and_logs() {
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path().join("proc");
        let pid_dir = proc_root.join("777");
        fs::create_dir_all(&pid_dir).unwrap();
        fs::write(
            pid_dir.join("cmdline"),
            b"/usr/bin/tdeck\0container\0desktop\0Desktop\0",
        )
        .unwrap();

        let started = Instant::now();
        let mut logs = Vec::new();
        wait_for_previous_desktop_processes_for(
            "Desktop",
            &proc_root,
            100,
            Duration::from_millis(150),
            &mut |line| logs.push(line.to_string()),
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(logs.iter().any(|line| {
            line == "waiting for previous Desktop tdeck process(es) 777 to exit"
        }));
        assert!(logs.iter().any(|line| {
            line.starts_with("warning: previous Desktop tdeck process(es) 777 still running")
                && line.ends_with("; continuing")
        }));

        // Different container or only current pid returns immediately.
        let mut quiet_logs = Vec::new();
        wait_for_previous_desktop_processes_for(
            "Other",
            &proc_root,
            100,
            Duration::from_millis(150),
            &mut |line| quiet_logs.push(line.to_string()),
        );
        assert!(quiet_logs.is_empty());
    }
}
