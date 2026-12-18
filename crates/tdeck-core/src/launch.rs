//! The launch pipeline: clean environment + Wine command, plus the X11
//! orchestration for Wayland sessions.
//!
//! * Games and tools: `wine <exe> <args>` (the compositor owns the window);
//!   Wayland bridges through Xwayland or termux-x11 because Wine needs X11.
//! * A terminal session starts with no live display; desktop, tool and game
//!   launches auto-start Termux:X11 when none is running.
//! * After the game exits: `wineserver -k` for that prefix.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::config::find_game;
use crate::container_runner::record_last_runner;
use crate::containers::{ensure_container, ensure_unix_drive};
use crate::drivers::{prepare_driver, PreparedDriver};
use crate::dxvk::{load_dxvk, sync_dxvk};
use crate::env::{self, EnvironmentSpec};
use crate::error::{Error, Result};
use crate::inject;
use crate::models::{ContainerInfo, DxvkProfile, GameConfig};
use crate::paths::{prefix_dir, DeckPaths};
use crate::runners::{self, WineRuntime};
use crate::session::{SessionInfo, SessionMode};
use crate::tweaks::ServicesMode;
use crate::x11::{self, X11Backend, X11Session};

/// All inputs needed to build one Wine command line.
pub struct LaunchSpec<'a> {
    pub game: &'a GameConfig,
    pub container: &'a ContainerInfo,
    pub driver: &'a PreparedDriver,
    pub dxvk: Option<&'a DxvkProfile>,
    pub runtime: &'a WineRuntime,
    pub session: SessionMode,
    pub prefix: &'a Path,
    pub display: Option<&'a str>,
    pub wayland_display: Option<&'a str>,
}

/// A fully resolved, testable launch description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub mode: SessionMode,
    pub display: Option<String>,
    pub virtual_desktop: bool,
    pub wineserver: Option<PathBuf>,
    /// Box64 wrapper for an x86/x86_64 `wineserver`, if needed.
    pub wineserver_wrapper: Option<PathBuf>,
}

impl LaunchPlan {
    /// Build a `std::process::Command` with an empty inherited environment.
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .current_dir(&self.cwd)
            .env_clear()
            .envs(&self.env)
            .stdin(Stdio::null());
        command
    }

    /// Human-readable command line for the log panel.
    pub fn describe(&self) -> String {
        let mut parts = vec![shell_quote(&self.program.to_string_lossy())];
        parts.extend(self.args.iter().map(|arg| shell_quote(arg)));
        parts.join(" ")
    }
}

fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        "''".to_string()
    } else if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-:=,+.@".contains(c))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn display_for(session: SessionMode, requested: Option<&str>) -> Option<String> {
    match session {
        SessionMode::Terminal => requested.map(str::to_string),
        SessionMode::X11 => requested.map(str::to_string),
        SessionMode::Wayland => requested.map(str::to_string),
    }
}

/// Wayland display name from the live environment or the session socket.
pub(crate) fn session_wayland_display(session: &SessionInfo) -> Option<String> {
    std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            session
                .wayland_socket
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().to_string())
        })
}

/// Result of choosing how Wine presents its window for a launch.
pub(crate) struct Presentation {
    pub display: Option<String>,
    pub x11: Option<X11Session>,
    pub native_wayland: bool,
    pub wayland_display: Option<String>,
}

/// Select the presentation route shared by games, containers and ad-hoc exes.
///
/// * Native Wayland (`winewayland.drv`) when explicitly requested and available.
/// * Otherwise Wine/DXVK/Turnip X11 launches are forced onto Termux:X11 (`:0`
///   when free or live and usable, else the next free display from `:1`) instead
///   of a Wayland session's Xwayland/no-DRI3 display.
pub(crate) fn select_presentation(
    session: &SessionInfo,
    x11_backend: X11Backend,
    runner_supports_winewayland: bool,
    log: &mut dyn FnMut(&str),
) -> Result<Presentation> {
    let wayland_display = session_wayland_display(session);
    let wayland_active = session.mode == SessionMode::Wayland || wayland_display.is_some();
    let native_requested = env::native_wayland_requested();
    if should_use_native_wayland(
        native_requested,
        wayland_display.as_deref(),
        runner_supports_winewayland,
    ) {
        log("native Wayland presentation (winewayland.drv)");
        return Ok(Presentation {
            display: None,
            x11: None,
            native_wayland: true,
            wayland_display,
        });
    }
    if native_requested {
        if wayland_display.is_none() {
            log("warning: native Wayland presentation requested but WAYLAND_DISPLAY is not set; using the default X11 route");
        } else {
            log("warning: native Wayland presentation requested but the runner has no winewayland.drv; using the default X11 route");
        }
    }

    let termux_x11_installed = x11_backend.installed();
    let fallback_disabled = x11::wayland_fallback_disabled();

    // Check the currently selected display before starting any server so a
    // doomed Xwayland/`DISPLAY=:2` route never gets launched first.
    let existing_display = match session.mode {
        SessionMode::Terminal => Some(x11::terminal_display(session).to_string()),
        SessionMode::X11 => Some(
            session
                .display
                .clone()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| ":0".to_string()),
        ),
        SessionMode::Wayland => x11::live_display(session),
    };

    let Some(display) = existing_display else {
        // Wayland session with no live X11 socket: skip Xwayland entirely when
        // a Termux:X11 client can serve Wine directly.
        if !fallback_disabled && termux_x11_installed {
            if let Some(preferred) = x11::preferred_termux_x11_display(&session.runtime_dir) {
                log(&format!(
                    "tdeck: Wayland session has no live X11 display — forcing Termux:X11 on {preferred}"
                ));
                let guard = X11Session::ensure_with(
                    &session.runtime_dir,
                    &preferred,
                    x11_backend,
                    log,
                )?;
                return Ok(Presentation {
                    display: Some(preferred),
                    x11: Some(guard),
                    native_wayland: false,
                    wayland_display,
                });
            }
        }
        let guard = X11Session::ensure_wayland_with(session, x11_backend, log)?;
        let display = guard.display().to_string();
        return Ok(Presentation {
            display: Some(display),
            x11: Some(guard),
            native_wayland: false,
            wayland_display,
        });
    };

    let xwayland = x11::display_is_xwayland(&display);
    let dri3 = x11::probe_display_dri3(&display);
    let needs_route = x11::needs_termux_x11_routing(
        &display,
        wayland_active,
        xwayland,
        dri3,
        termux_x11_installed,
    );
    let detail = routing_detail(xwayland, dri3, wayland_active);

    if needs_route {
        if fallback_disabled {
            log(&format!(
                "warning: DISPLAY {display} {detail}; {}=1 keeps it",
                x11::NO_WAYLAND_FALLBACK_ENV
            ));
        } else if !termux_x11_installed {
            log(&format!(
                "warning: DISPLAY {display} {detail}; no termux-x11 client found in \
                 $PREFIX/bin — keeping it"
            ));
        } else {
            let Some(preferred) = x11::preferred_termux_x11_display(&session.runtime_dir) else {
                return Err(Error::Launch(format!(
                    "cannot route DISPLAY {display} ({detail}) to Termux:X11: \
                     no free X11 display"
                )));
            };
            if preferred == ":0" {
                log(&format!(
                    "tdeck: DISPLAY {display} {detail} — forcing Termux:X11 on :0"
                ));
            } else {
                log(&format!(
                    "tdeck: DISPLAY {display} {detail} — display :0 cannot serve Wine; \
                     forcing Termux:X11 on free display {preferred}"
                ));
            }
            let guard =
                X11Session::ensure_with(&session.runtime_dir, &preferred, x11_backend, log)?;
            return Ok(Presentation {
                display: Some(preferred),
                x11: Some(guard),
                native_wayland: false,
                wayland_display,
            });
        }
    }

    match session.mode {
        SessionMode::Terminal => {
            let guard = X11Session::ensure_terminal_with(session, x11_backend, log)?;
            let display = guard.display().to_string();
            Ok(Presentation {
                display: Some(display),
                x11: Some(guard),
                native_wayland: false,
                wayland_display,
            })
        }
        SessionMode::X11 => Ok(Presentation {
            display: Some(display),
            x11: None,
            native_wayland: false,
            wayland_display,
        }),
        SessionMode::Wayland => {
            let guard = X11Session::ensure_wayland_with(session, x11_backend, log)?;
            let display = guard.display().to_string();
            Ok(Presentation {
                display: Some(display),
                x11: Some(guard),
                native_wayland: false,
                wayland_display,
            })
        }
    }
}

/// Native Wayland is only selected when requested, a Wayland display exists,
/// and the runner ships `winewayland.drv`.
pub(crate) fn should_use_native_wayland(
    native_requested: bool,
    wayland_display: Option<&str>,
    runner_supports_winewayland: bool,
) -> bool {
    native_requested && wayland_display.is_some() && runner_supports_winewayland
}

fn routing_detail(xwayland: bool, dri3: Option<bool>, wayland_active: bool) -> &'static str {
    if xwayland {
        "is Xwayland/no DRI3"
    } else if dri3 == Some(false) {
        "has no DRI3"
    } else if wayland_active {
        "is under a Wayland session"
    } else {
        "is not Termux:X11 :0"
    }
}

/// Apply native Wayland presentation to a plan built through the Wayland env
/// branch: no `DISPLAY`, keep `WAYLAND_DISPLAY`.
pub(crate) fn apply_native_wayland(
    plan: &mut LaunchPlan,
    mode: SessionMode,
    wayland_display: Option<&str>,
) {
    plan.mode = mode;
    plan.display = None;
    plan.env.remove("DISPLAY");
    if let Some(wayland) = wayland_display {
        let missing = plan
            .env
            .get("WAYLAND_DISPLAY")
            .map(|value| value.trim().is_empty())
            .unwrap_or(true);
        if missing {
            plan.env
                .insert("WAYLAND_DISPLAY".to_string(), wayland.to_string());
        }
    }
}

/// Error for launching a game or container without a live X11 display.
pub(crate) fn no_display_error() -> Error {
    Error::Launch(
        "no live X11 display: start termux-x11 :0 and export DISPLAY=:0 \
         (or run inside a Wayland session)"
            .to_string(),
    )
}

/// Build the Wine command for a resolved game.
pub fn build_plan(spec: &LaunchSpec<'_>) -> Result<LaunchPlan> {
    spec.game.validate()?;
    // Old prefixes may predate the `z:` drive; repair before Wine sees the cwd.
    ensure_unix_drive(&spec.container.path)?;
    let virtual_desktop = false;
    let executable = spec.game.executable_path(&spec.container.path);

    let mut wine_args: Vec<String> = Vec::new();
    wine_args.push(executable.to_string_lossy().to_string());
    wine_args.extend(spec.game.args.iter().cloned());

    let mut prefix_args = spec.runtime.command_prefix();
    if prefix_args.is_empty() {
        return Err(Error::Launch("empty Wine command".into()));
    }
    let program = PathBuf::from(prefix_args.remove(0));
    let mut args = prefix_args;
    args.extend(wine_args);

    let display = display_for(spec.session, spec.display);
    if spec.session != SessionMode::Wayland && display.is_none() {
        return Err(no_display_error());
    }
    let mut tweaks = spec.game.tweaks.clone();
    if let Some(mode) = &spec.container.services_mode {
        tweaks.services_mode = if mode.eq_ignore_ascii_case("essential") {
            ServicesMode::Essential
        } else {
            ServicesMode::Full
        };
    }
    let tweak_env = tweaks.environment();
    let mut game_env = spec.container.default_env.clone();
    for (key, value) in &spec.game.env {
        game_env.insert(key.clone(), value.clone());
    }
    let mut child_env = env::build(&EnvironmentSpec {
        prefix: spec.prefix,
        container: &spec.container.path,
        arch: spec.game.arch,
        mode: spec.session,
        display: display.as_deref(),
        wayland_display: spec.wayland_display,
        driver_env: &spec.driver.environment(spec.prefix),
        dxvk: spec.dxvk.is_some(),
        tweak_env: &tweak_env,
        game_env: &game_env,
    });
    env::apply_runtime_environment(
        &mut child_env,
        &spec.runtime.wine,
        spec.runtime.wrapper.as_deref(),
    );
    env::normalize_library_path(&mut child_env, spec.prefix);
    env::add_library_path_if_exists(
        &mut child_env,
        spec.prefix,
        &spec.container.path.join(".tdeck-translator"),
    );

    Ok(LaunchPlan {
        program,
        args,
        env: child_env,
        cwd: spec.game.resolved_working_dir(&spec.container.path),
        mode: spec.session,
        display,
        virtual_desktop,
        wineserver: spec.runtime.wineserver.clone(),
        wineserver_wrapper: spec.runtime.wineserver_wrapper.clone(),
    })
}

/// Bionic's linker prints this for every process it starts; it is not
/// actionable and floods the log panel.
fn is_linker_noise(line: &str) -> bool {
    line.contains("_r_debug not found in ld.so")
}

/// Whether an error is the runner's "Box64 required" failure.
pub(crate) fn is_box64_missing(err: &Error) -> bool {
    err.to_string().contains("requires Box64")
}

/// Log the Termux install command for Box64 as its own line.
pub(crate) fn log_box64_hint(log: &mut dyn FnMut(&str)) {
    log(&format!("Box64 missing: {}", runners::BOX64_INSTALL_HINT));
}

/// Run a plan, forwarding stdout/stderr lines to `log` as they arrive.
pub fn execute(plan: &LaunchPlan, log: &mut dyn FnMut(&str)) -> Result<ExitStatus> {
    let mut command = plan.command();
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| {
        Error::Launch(format!(
            "failed to start {}: {e}",
            plan.program.display()
        ))
    })?;

    let (tx, rx) = mpsc::channel::<(bool, String)>();
    if let Some(stdout) = child.stdout.take() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            for line in BufReader::new(stdout).lines().map_while(std::result::Result::ok) {
                let _ = tx.send((false, line));
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            for line in BufReader::new(stderr).lines().map_while(std::result::Result::ok) {
                let _ = tx.send((true, line));
            }
        });
    }

    for (is_stderr, line) in rx {
        if is_linker_noise(&line) {
            continue;
        }
        if is_stderr {
            log(&format!("[stderr] {line}"));
        } else {
            log(&line);
        }
    }

    let status = child
        .wait()
        .map_err(|e| Error::io("wait for Wine process", e))?;
    Ok(status)
}

/// Whether a plan's program is the glibc ELF interpreter (`ld-linux*`).
fn is_elf_loader(program: &Path) -> bool {
    program
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("ld-linux"))
}

/// Whether a plan's program is a Box64/FEX wrapper.
fn is_wrapper(program: &Path) -> bool {
    if is_elf_loader(program) {
        return false;
    }
    program
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            name.contains("box64") || name.contains("fex")
        })
}

/// Whether a file name is a Wine launcher (`wine`, `wine64`, `hangover-wine`,
/// `wine64-preloader`, ...) rather than a Windows executable.
fn is_wine_launcher_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".exe") {
        return false;
    }
    lower == "wine" || lower == "wine64" || lower.contains("wine")
}

/// Whether a plan argument points at a Wine launcher.
fn is_wine_binary(arg: &str) -> bool {
    Path::new(arg)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_wine_launcher_name)
}

/// Build the full `wineboot -u` command for a plan.
///
/// Keeps the exact invocation chain that launches Wine (Box64/FEX wrapper,
/// glibc loader flags, and the Wine launcher itself, including non-`wine`
/// names such as `hangover-wine`) and appends `wineboot -u`. Game arguments
/// after the Wine launcher are dropped.
fn wineboot_arguments(plan: &LaunchPlan) -> Vec<String> {
    let mut parts = vec![plan.program.to_string_lossy().to_string()];
    let program_is_wine = plan
        .program
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_wine_launcher_name);
    if let Some(index) = plan.args.iter().position(|arg| is_wine_binary(arg)) {
        // Loader/wrapper chain up to and including the Wine launcher.
        parts.extend(plan.args[..=index].iter().cloned());
    } else if is_elf_loader(&plan.program)
        || (!program_is_wine && !is_wrapper(&plan.program))
    {
        // Loader/custom launcher with an unrecognised Wine name: keep its own
        // arguments, which are its command rather than a game executable.
        parts.extend(plan.args.iter().cloned());
    }
    // Direct Wine launchers (wine, wine64, hangover-wine, ...) keep just the
    // program in front; game arguments after the launcher are dropped.
    parts.push("wineboot".to_string());
    parts.push("-u".to_string());
    parts
}

/// Environment for `wineboot`, with gstreamer/mscoree/mshtml disabled like
/// mobox.
///
/// A fresh prefix otherwise hangs waiting on those services.
fn wineboot_environment(plan: &LaunchPlan) -> BTreeMap<String, String> {
    const WINEBOOT_OVERRIDES: &str = "winegstreamer=disabled,mscoree=d;mshtml=d";
    let mut env = plan.env.clone();
    let merged = match env
        .get("WINEDLLOVERRIDES")
        .filter(|value| !value.is_empty())
    {
        Some(base) => format!("{base};{WINEBOOT_OVERRIDES}"),
        None => WINEBOOT_OVERRIDES.to_string(),
    };
    env.insert("WINEDLLOVERRIDES".into(), merged);
    env
}

/// Registry/metadata files stored in a cached prefix template.
const PREFIX_TEMPLATE_FILES: [&str; 4] = [
    "system.reg",
    "user.reg",
    "userdef.reg",
    ".update-timestamp",
];

/// Deck root for a container prefix (`<root>/containers/<name>`), if it has
/// that layout. Prefixes created by unit tests outside a deck are not cached.
fn cache_root_for_prefix(prefix: &Path) -> Option<PathBuf> {
    let containers = prefix.parent()?;
    if containers.file_name().and_then(|name| name.to_str()) != Some("containers") {
        return None;
    }
    containers.parent().map(Path::to_path_buf)
}

fn sanitize_template_component(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Runner directory name from a launcher path (`.../name/bin/wine`, Proton
/// `.../name/files/bin/wine`).
fn runner_name_from_path(path: &Path) -> Option<String> {
    let mut current = path.parent()?;
    for _ in 0..2 {
        let name = current.file_name().and_then(|name| name.to_str());
        if matches!(name, Some("bin" | "bin64" | "files" | "dist")) {
            current = current.parent()?;
        } else {
            break;
        }
    }
    current
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
}

/// Deterministic cache key: architecture + runner identity.
pub(crate) fn prefix_template_key(plan: &LaunchPlan) -> String {
    let arch = plan
        .env
        .get("WINEARCH")
        .map(String::as_str)
        .unwrap_or("win64");
    let runner = plan
        .wineserver
        .as_deref()
        .and_then(runner_name_from_path)
        .or_else(|| runner_name_from_path(&plan.program))
        .unwrap_or_else(|| "default".to_string());
    format!(
        "{}-{}",
        sanitize_template_component(arch),
        sanitize_template_component(&runner)
    )
}

pub(crate) fn prefix_template_dir(root: &Path, key: &str) -> PathBuf {
    root.join("cache/prefix-templates").join(key)
}

/// Collect regular files under `source`, skipping symlinks and `.tdeck-*`
/// markers. Paths are relative to `base`.
fn collect_template_files(
    source: &Path,
    base: &Path,
    out: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<()> {
    let entries = match std::fs::read_dir(source) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(Error::io(format!("read {}", source.display()), err)),
    };
    for entry in entries {
        let entry = entry.map_err(|err| Error::io(format!("read {}", source.display()), err))?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(".tdeck-")
        {
            continue;
        }
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|err| Error::io(format!("stat {}", path.display()), err))?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            collect_template_files(&path, base, out)?;
        } else if metadata.is_file() {
            let relative = path.strip_prefix(base).unwrap_or(&path).to_path_buf();
            out.push((path, relative));
        }
    }
    Ok(())
}

fn remove_path_if_exists(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path)
            .map_err(|err| Error::io(format!("remove {}", path.display()), err)),
        Ok(_) => std::fs::remove_file(path)
            .map_err(|err| Error::io(format!("remove {}", path.display()), err)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::io(format!("stat {}", path.display()), err)),
    }
}

/// Snapshot a bootstrapped prefix into a reusable template.
///
/// Registry files are copied normally (Wine rewrites them); `drive_c/windows`
/// files are hard-linked when possible with a copy fallback. The snapshot is
/// built in a sibling temp directory and renamed into place.
pub(crate) fn save_prefix_template(prefix: &Path, template_dir: &Path) -> Result<()> {
    if !prefix.join("system.reg").is_file() {
        return Err(Error::Launch(format!(
            "prefix has no system.reg: {}",
            prefix.display()
        )));
    }
    let parent = template_dir
        .parent()
        .ok_or_else(|| Error::Launch(format!("invalid template path {}", template_dir.display())))?;
    std::fs::create_dir_all(parent)
        .map_err(|err| Error::io(format!("create {}", parent.display()), err))?;
    let name = template_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("template");
    let tmp_dir = parent.join(format!(".{name}.tmp.{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let build = (|| -> Result<()> {
        std::fs::create_dir_all(&tmp_dir)
            .map_err(|err| Error::io(format!("create {}", tmp_dir.display()), err))?;
        for file in PREFIX_TEMPLATE_FILES {
            let source = prefix.join(file);
            if source.is_file() {
                std::fs::copy(&source, tmp_dir.join(file))
                    .map_err(|err| Error::io(format!("copy {}", source.display()), err))?;
            }
        }
        let windows = prefix.join("drive_c/windows");
        let mut files = Vec::new();
        collect_template_files(&windows, &windows, &mut files)?;
        for (source, relative) in files {
            let target = tmp_dir.join("drive_c/windows").join(&relative);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| Error::io(format!("create {}", parent.display()), err))?;
            }
            if std::fs::hard_link(&source, &target).is_err() {
                std::fs::copy(&source, &target)
                    .map_err(|err| Error::io(format!("copy {}", source.display()), err))?;
            }
        }
        Ok(())
    })();
    if let Err(err) = build {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(err);
    }
    remove_path_if_exists(template_dir)?;
    std::fs::rename(&tmp_dir, template_dir).map_err(|err| {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        Error::io(format!("rename {}", template_dir.display()), err)
    })?;
    Ok(())
}

/// Restore a cached prefix template into an unbootstrapped prefix.
///
/// Registry files are always copied (never hard-linked) because Wine rewrites
/// them. `drive_c/windows` files are hard-linked only when the destination
/// does not exist, preserving DXVK/injected DLLs placed before initialization.
/// Returns `true` when `system.reg` now exists.
pub(crate) fn restore_prefix_template(prefix: &Path, template_dir: &Path) -> Result<bool> {
    if !template_dir.join("system.reg").is_file() {
        return Ok(false);
    }
    std::fs::create_dir_all(prefix)
        .map_err(|err| Error::io(format!("create {}", prefix.display()), err))?;
    for file in PREFIX_TEMPLATE_FILES {
        let source = template_dir.join(file);
        if source.is_file() {
            let target = prefix.join(file);
            crate::util::copy_file_replacing(&source, &target)?;
        }
    }
    let template_windows = template_dir.join("drive_c/windows");
    let mut files = Vec::new();
    collect_template_files(&template_windows, &template_windows, &mut files)?;
    for (source, relative) in files {
        let target = prefix.join("drive_c/windows").join(&relative);
        if target.symlink_metadata().is_ok() {
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| Error::io(format!("create {}", parent.display()), err))?;
        }
        if std::fs::hard_link(&source, &target).is_err() {
            std::fs::copy(&source, &target)
                .map_err(|err| Error::io(format!("copy {}", source.display()), err))?;
        }
    }
    Ok(prefix.join("system.reg").is_file())
}

/// How long [`initialize_prefix`] waits for `wineboot -u` before continuing.
pub const WINEBOOT_TIMEOUT: Duration = Duration::from_secs(300);

/// Initialize a fresh Wine prefix with `wineboot -u` before the real launch.
///
/// Runs once when `system.reg` is missing. Best effort: failures are logged and
/// the normal launch proceeds. Bounded by [`WINEBOOT_TIMEOUT`] so a fresh prefix
/// that never finishes provisioning cannot hang the launch.
pub fn initialize_prefix(plan: &LaunchPlan, log: &mut dyn FnMut(&str)) {
    initialize_prefix_with_timeout(plan, log, WINEBOOT_TIMEOUT);
}

/// [`initialize_prefix`] with an explicit wineboot timeout.
///
/// The `wineboot -u` child is polled instead of waited on, so the launcher can
/// kill it and continue to the real process when the prefix never settles.
pub fn initialize_prefix_with_timeout(
    plan: &LaunchPlan,
    log: &mut dyn FnMut(&str),
    timeout: Duration,
) {
    let Some(prefix) = plan.env.get("WINEPREFIX") else {
        return;
    };
    let prefix_path = Path::new(prefix);
    if prefix_path.join("system.reg").exists() {
        return;
    }

    let template = cache_root_for_prefix(prefix_path).map(|root| {
        let key = prefix_template_key(plan);
        let dir = prefix_template_dir(&root, &key);
        (key, dir)
    });
    if let Some((key, dir)) = &template {
        if dir.join("system.reg").is_file() {
            match restore_prefix_template(prefix_path, dir) {
                Ok(true) => {
                    log(&format!("prefix template: restored from cache ({key})"));
                    return;
                }
                Ok(false) => {}
                Err(err) => log(&format!("prefix template: restore failed: {err}")),
            }
        }
    }

    log("initializing Wine prefix (wineboot -u)");
    let env = wineboot_environment(plan);
    let mut parts = wineboot_arguments(plan);
    let program = parts.remove(0);
    let mut child = match Command::new(&program)
        .args(&parts)
        .current_dir(&plan.cwd)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            log(&format!("wineboot -u failed: {err}"));
            return;
        }
    };

    let started = Instant::now();
    let mut bootstrapped = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                log(&format!("wineboot -u exited with {status}"));
                bootstrapped = status.success();
                break;
            }
            Ok(None) => {}
            Err(err) => {
                log(&format!("wineboot -u failed: {err}"));
                break;
            }
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            log(&format!(
                "wineboot -u timed out after {}s; continuing",
                timeout.as_secs()
            ));
            // wineboot may leave services/explorer children holding the
            // prefix's wineserver. Stop them so the real launch can connect.
            if let Some(prefix) = plan.env.get("WINEPREFIX") {
                let pids = crate::telemetry::prefix_process_ids(Path::new(prefix));
                for pid in &pids {
                    let _ = Command::new("kill")
                        .args(["-9", &pid.to_string()])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
                if !pids.is_empty() {
                    log(&format!(
                        "stopped {} leftover Wine process(es) after wineboot timeout",
                        pids.len()
                    ));
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    if bootstrapped && prefix_path.join("system.reg").is_file() {
        if let Some((key, dir)) = &template {
            match save_prefix_template(prefix_path, dir) {
                Ok(()) => log(&format!("prefix template: cached ({key})")),
                Err(err) => log(&format!("prefix template: cache failed: {err}")),
            }
        }
    }
}

/// How long [`wait_for_wineserver`] waits before killing `wineserver -w`.
pub const WINESERVER_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Marker set on the `wineserver -w` waiter so it is not mistaken for a real
/// Wine process when polling the prefix.
const WINESERVER_WAIT_MARKER: &str = "TERMUXDECK_WINESERVER_WAIT";

/// Full command for a plan's `wineserver` with the given flag, including any
/// Box64/FEX wrapper and Termux glibc loader chain.
fn wineserver_command_arguments(plan: &LaunchPlan, flag: &str) -> Vec<String> {
    let wineserver = plan
        .wineserver
        .clone()
        .or_else(|| runners::which("wineserver"))
        .unwrap_or_else(|| PathBuf::from("wineserver"));
    let mut parts = runners::wrapped_command(plan.wineserver_wrapper.as_deref(), &wineserver);
    parts.push(flag.to_string());
    parts
}

/// Build the `wineserver -w` argument list for a plan.
///
/// Mirrors [`shutdown_wineserver`]: a Box64/FEX wrapper and the glibc loader
/// stay in front (`wrapper loader wineserver -w`); a direct wineserver yields
/// `wineserver -w`.
fn wineserver_wait_arguments(plan: &LaunchPlan) -> Vec<String> {
    wineserver_command_arguments(plan, "-w")
}

/// Wait for the prefix's Wine session to close before killing the wineserver.
///
/// Only virtual-desktop sessions keep a session alive after the launched Wine
/// process exits; a plain tool or windowed game must not block on a server the
/// user still owns. Bounded by [`WINESERVER_WAIT_TIMEOUT`] so a stuck session
/// can never hang the launcher.
pub fn wait_for_wineserver(plan: &LaunchPlan, log: &mut dyn FnMut(&str)) {
    if !plan.virtual_desktop {
        return;
    }
    let mut parts = wineserver_wait_arguments(plan);
    log(&format!(
        "waiting for Wine session to close ({})",
        parts.join(" ")
    ));
    let program = parts.remove(0);
    let mut command = Command::new(&program);
    command
        .args(&parts)
        .current_dir(&plan.cwd)
        .env_clear()
        .envs(&plan.env)
        .env(WINESERVER_WAIT_MARKER, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            log(&format!("wineserver -w failed: {err}"));
            return;
        }
    };

    let prefix = plan.env.get("WINEPREFIX").map(PathBuf::from);
    let start = Instant::now();
    let mut empty_polls = 0u32;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                log(&format!("wineserver -w exited with {status}"));
                return;
            }
            Ok(None) => {}
            Err(err) => {
                log(&format!("wineserver -w failed: {err}"));
                return;
            }
        }

        // After a Kill Prefix the wineserver can keep waiting even though no
        // Wine process is left. Two empty polls are enough to stop instead of
        // blocking the launcher for the full timeout. The waiter itself holds
        // WINEPREFIX, so exclude the marker-carrying processes we spawned.
        if let Some(prefix) = &prefix {
            let live = crate::telemetry::prefix_process_ids(prefix)
                .into_iter()
                .filter(|pid| {
                    !crate::telemetry::process_environ_has(*pid, WINESERVER_WAIT_MARKER)
                })
                .count();
            if live == 0 {
                empty_polls += 1;
            } else {
                empty_polls = 0;
            }
            if empty_polls >= 2 {
                let _ = child.kill();
                let _ = child.wait();
                log("no Wine processes left; stopping the wineserver wait");
                return;
            }
        }

        if start.elapsed() >= WINESERVER_WAIT_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            log(&format!(
                "wineserver -w still running after {}s; killing it",
                WINESERVER_WAIT_TIMEOUT.as_secs()
            ));
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Log the display/runtime wiring of a built plan without leaking secrets.
pub(crate) fn log_session_env(plan: &LaunchPlan, log: &mut dyn FnMut(&str)) {
    let value = |key: &str| plan.env.get(key).map(String::as_str).unwrap_or("unset");
    let preload = if plan.env.contains_key("LD_PRELOAD") {
        "set"
    } else {
        "unset"
    };
    log(&format!(
        "session env: DISPLAY={} XDG_RUNTIME_DIR={} TMPDIR={} LD_PRELOAD={}",
        value("DISPLAY"),
        value("XDG_RUNTIME_DIR"),
        value("TMPDIR"),
        preload
    ));
}

/// Kill the wineserver of this prefix after the game exits. Best effort.
pub fn shutdown_wineserver(plan: &LaunchPlan, log: &mut dyn FnMut(&str)) {
    let mut parts = wineserver_command_arguments(plan, "-k");

    log(&format!("wineserver -k ({})", parts.join(" ")));
    let program = parts.remove(0);
    let status = Command::new(&program)
        .args(&parts)
        .env_clear()
        .envs(&plan.env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => log(&format!("wineserver -k exited with {status}")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            log("wineserver binary not found; killing Wine processes directly");
        }
        Err(err) => log(&format!("wineserver -k failed: {err}")),
    }

    // Never leave Wine holding the prefix/X11 server just because `wineserver`
    // was missing from this build.
    if let Some(prefix) = plan.env.get("WINEPREFIX") {
        let pids = crate::telemetry::prefix_process_ids(Path::new(prefix));
        for pid in &pids {
            let _ = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if !pids.is_empty() {
            log(&format!("killed {} remaining Wine process(es)", pids.len()));
        }
    }
}

/// Load a game, prepare every component, run it and clean up.
///
/// This is the shared entry point of the TUI, GUI and `tdeck run`.
pub fn launch_game(
    paths: &DeckPaths,
    game_id: &str,
    session: &SessionInfo,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    launch_game_with_x11_backend(paths, game_id, session, None, log)
}

/// Load a game and launch it with an explicit X11 backend override.
///
/// The effective backend is `backend`, then the profile's `x11_backend`, then
/// [`X11Backend::Auto`].
pub fn launch_game_with_x11_backend(
    paths: &DeckPaths,
    game_id: &str,
    session: &SessionInfo,
    backend: Option<X11Backend>,
    log: &mut dyn FnMut(&str),
) -> Result<ExitStatus> {
    paths.ensure_layout()?;
    let mut game = find_game(&paths.games_dir(), game_id)?;
    log(&format!("game: {} ({})", game.title, game.id));

    let container = ensure_container(paths, &game.container, game.arch)?;
    record_last_runner(&container.path, &game.runner);
    let driver = prepare_driver(paths, &game.driver)?;
    log(&format!(
        "driver: {} [{}] -> {}",
        driver.profile.name,
        driver.profile.kind.as_str(),
        driver.icd_path.display()
    ));

    let dxvk_profile = match &game.dxvk {
        Some(name) => Some(load_dxvk(&paths.dxvk_dir(), name)?),
        None => None,
    };
    if let Some(dxvk) = &dxvk_profile {
        let report = sync_dxvk(&container, dxvk, false)?;
        if report.changed {
            log(&format!(
                "dxvk {} installed: {}",
                report.profile,
                report.installed.join(", ")
            ));
        } else {
            log(&format!("dxvk {} already current", report.profile));
        }
    }

    let mut effective_env = container.default_env.clone();
    for (key, value) in &game.env {
        effective_env.insert(key.clone(), value.clone());
    }
    let injection = inject::inject_container_components(paths, &container, &effective_env, log)?;
    if !injection.overrides.is_empty() {
        inject::merge_overrides(&mut game.env, &injection.overrides);
    }

    let runtime = match runners::resolve(paths, &game.runner) {
        Ok(runtime) => runtime,
        Err(err) => {
            if is_box64_missing(&err) {
                log_box64_hint(log);
            }
            return Err(err);
        }
    };
    log(&format!("runner: {}", runtime.label));

    let executable = game.executable_path(&container.path);
    let prefix_bootstrapped = container.path.join("system.reg").is_file();
    if prefix_bootstrapped && !executable.is_file() {
        return Err(Error::Launch(format!(
            "game executable not found: {}",
            executable.display()
        )));
    }

    // Wayland needs an X11 display for Wine; keep its bridge guard alive for the
    // whole game so a server we started is stopped again afterwards. Xwayland
    // without DRI3 auto-falls back to a free Termux:X11 display unless disabled.
    let x11_backend = backend.or(game.x11_backend).unwrap_or_default();
    let presentation = select_presentation(
        session,
        x11_backend,
        env::runner_has_winewayland(&runtime.wine),
        log,
    )?;
    let native_wayland = presentation.native_wayland;
    let wayland_display = presentation.wayland_display;
    let display = presentation.display;
    let mut x11 = presentation.x11;

    let host_prefix = prefix_dir();
    let spec_session = if native_wayland {
        SessionMode::Wayland
    } else {
        session.mode
    };
    let mut plan = match build_plan(&LaunchSpec {
        game: &game,
        container: &container,
        driver: &driver,
        dxvk: dxvk_profile.as_ref(),
        runtime: &runtime,
        session: spec_session,
        prefix: &host_prefix,
        display: display.as_deref(),
        wayland_display: wayland_display.as_deref(),
    }) {
        Ok(plan) => plan,
        Err(err) => {
            if let Some(guard) = x11.take() {
                log("stopping the X11 session");
                guard.stop(log);
            }
            return Err(err);
        }
    };
    if native_wayland {
        apply_native_wayland(&mut plan, session.mode, wayland_display.as_deref());
    }
    let _ = crate::system_deps::ensure_runtime_shims(paths);
    env::add_library_path_if_exists(
        &mut plan.env,
        &host_prefix,
        &crate::system_deps::runtime_lib_dir(paths),
    );
    env::add_library_path_if_exists(
        &mut plan.env,
        &host_prefix,
        &container.path.join(".tdeck-translator"),
    );

    log(&format!(
        "mode: {} ({})",
        session.mode,
        if plan.virtual_desktop {
            "virtual Wine desktop"
        } else {
            "compositor-managed window"
        }
    ));
    log(&format!("exec: {}", plan.describe()));
    log_session_env(&plan, log);

    initialize_prefix(&plan, log);
    let linked = runners::ensure_syswow64_builtins(&runtime, &container.path);
    if linked > 0 {
        log(&format!(
            "wow64: linked {linked} 32-bit Wine libraries into syswow64"
        ));
    }
    if !executable.is_file() {
        log(&format!(
            "game executable not found after prefix initialization: {}",
            executable.display()
        ));
        shutdown_wineserver(&plan, log);
        if let Some(guard) = x11.take() {
            log("stopping the X11 session");
            guard.stop(log);
        }
        return Err(Error::Launch(format!(
            "game executable not found: {}",
            executable.display()
        )));
    }
    let result = execute(&plan, log);
    wait_for_wineserver(&plan, log);
    shutdown_wineserver(&plan, log);
    if let Some(x11) = x11 {
        x11.stop(log);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::containers::{create_container, load_container, set_services_mode};
    use crate::models::{DriverProfile, GameConfig, WineArch};

    fn fixture(tmp: &Path) -> (GameConfig, ContainerInfo, PreparedDriver, WineRuntime) {
        let paths = DeckPaths::new(tmp);
        paths.ensure_layout().unwrap();
        let container = create_container(&paths, "witcher", WineArch::Win64).unwrap();
        let mut game = GameConfig::sample("witcher3");
        game.title = "The Witcher 3".into();
        game.executable = "C:/Games/Witcher3/bin/x64/witcher3.exe".into();
        game.resolution = "1280x720".into();
        game.args = vec!["-skipIntro".into(), "two words".into()];
        let mut profile = DriverProfile::new("turnip-25", tmp.join("drivers/turnip-25"));
        profile.vulkan_lib = Some("libvulkan_freedreno.so".into());
        let driver = PreparedDriver {
            profile,
            icd_path: tmp.join("drivers/turnip-25/icd.json"),
            lib_dir: tmp.join("drivers/turnip-25/lib"),
        };
        let runtime = WineRuntime {
            wine: PathBuf::from("/usr/bin/wine"),
            wineserver: Some(PathBuf::from("/usr/bin/wineserver")),
            wrapper: None,
            arch: Some(crate::runners::BinaryArch::Aarch64),
            wineserver_wrapper: None,
            label: "test wine".into(),
        };
        (game, container, driver, runtime)
    }

    fn spec<'a>(
        game: &'a GameConfig,
        container: &'a ContainerInfo,
        driver: &'a PreparedDriver,
        runtime: &'a WineRuntime,
        session: SessionMode,
        display: Option<&'a str>,
    ) -> LaunchSpec<'a> {
        LaunchSpec {
            game,
            container,
            driver,
            dxvk: None,
            runtime,
            session,
            prefix: Path::new("/data/data/com.termux/files/usr"),
            display,
            wayland_display: None,
        }
    }

    #[test]
    fn x11_runs_without_explorer() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::X11,
            Some(":5"),
        ))
        .unwrap();

        assert_eq!(plan.program, PathBuf::from("/usr/bin/wine"));
        assert!(plan.args[0].ends_with("witcher3.exe"));
        assert_eq!(plan.args[1], "-skipIntro");
        assert_eq!(plan.args[2], "two words");
        assert!(!plan.args.iter().any(|arg| arg.starts_with("/desktop=")));
        assert!(!plan.virtual_desktop);
        assert_eq!(plan.env["DISPLAY"], ":5");
        assert_eq!(plan.env["WINEPREFIX"], container.path.to_string_lossy());
        assert_eq!(
            plan.env["VK_ICD_FILENAMES"],
            driver.icd_path.to_string_lossy()
        );
        assert!(plan.env["LD_LIBRARY_PATH"].contains("turnip-25/lib"));
        assert_eq!(
            plan.cwd,
            container.path.join("drive_c/Games/Witcher3/bin/x64")
        );
    }

    #[test]
    fn build_plan_restores_the_unix_drive() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let link = container.path.join("dosdevices/z:");
        std::fs::remove_file(&link).unwrap();
        assert!(link.symlink_metadata().is_err());

        build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::X11,
            Some(":5"),
        ))
        .unwrap();

        assert_eq!(std::fs::read_link(&link).unwrap(), PathBuf::from("/"));
    }

    #[test]
    fn terminal_launch_is_refused_without_display() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let err = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Terminal,
            None,
        ))
        .unwrap_err();
        assert!(
            err.to_string().contains("start termux-x11 :0"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn graphical_session_runs_without_explorer() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            None,
        ))
        .unwrap();
        assert!(!plan.virtual_desktop);
        assert!(!plan.args.is_empty());
        assert!(!plan.args.iter().any(|arg| arg.starts_with("/desktop=")));
        assert!(plan.args[0].ends_with("witcher3.exe"));
        assert!(!plan.env.contains_key("DISPLAY"));
    }

    #[test]
    fn x11_inherits_the_display() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::X11,
            Some(":5"),
        ))
        .unwrap();
        assert_eq!(plan.env["DISPLAY"], ":5");
        assert!(!plan.virtual_desktop);
    }

    #[test]
    fn dxvk_sets_wine_dll_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let dxvk = DxvkProfile {
            name: "2.5.3".into(),
            path: tmp.path().join("dxvk/2.5.3"),
            x64_dir: Some(tmp.path().join("dxvk/2.5.3/x64")),
            x32_dir: Some(tmp.path().join("dxvk/2.5.3/x32")),
        };
        let mut s = spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        );
        s.dxvk = Some(&dxvk);
        let plan = build_plan(&s).unwrap();
        assert_eq!(plan.env["WINEDLLOVERRIDES"], crate::env::DXVK_DLL_OVERRIDES);
    }

    #[test]
    fn container_services_mode_overrides_game_tweaks() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        let (game, _container, driver, runtime) = fixture(tmp.path());
        let services = ["plugplay=d", "spooler=d", "wuauserv=d"];

        set_services_mode(&paths, "witcher", "essential").unwrap();
        let container = load_container(&paths, "witcher").unwrap();
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        let overrides = plan.env.get("WINEDLLOVERRIDES").expect("service overrides");
        for entry in services {
            assert!(
                overrides.split(';').any(|part| part == entry),
                "missing {entry} in {overrides}"
            );
        }

        set_services_mode(&paths, "witcher", "full").unwrap();
        let container = load_container(&paths, "witcher").unwrap();
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        let overrides = plan.env.get("WINEDLLOVERRIDES").map(String::as_str).unwrap_or("");
        for entry in services {
            assert!(
                !overrides.split(';').any(|part| part == entry),
                "unexpected {entry} in {overrides}"
            );
        }
    }

    #[test]
    fn wrapper_prepends_box64() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, mut runtime) = fixture(tmp.path());
        runtime.wrapper = Some(PathBuf::from("/usr/bin/box64"));
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        assert_eq!(plan.program, PathBuf::from("/usr/bin/box64"));
        assert_eq!(plan.args[0], "/usr/bin/wine");
        assert!(plan.args[1].ends_with("witcher3.exe"));
    }

    #[test]
    fn plan_carries_the_wineserver_wrapper() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, mut runtime) = fixture(tmp.path());
        runtime.wineserver_wrapper = Some(PathBuf::from("/usr/bin/box64"));
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        assert_eq!(
            plan.wineserver_wrapper,
            Some(PathBuf::from("/usr/bin/box64"))
        );
    }

    #[test]
    fn shutdown_logs_the_wrapped_wineserver_command() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        plan.wineserver = Some(PathBuf::from("/nonexistent/wineserver"));
        plan.wineserver_wrapper = Some(PathBuf::from("/usr/bin/box64"));
        let mut lines = Vec::new();
        shutdown_wineserver(&plan, &mut |line| lines.push(line.to_string()));
        assert_eq!(
            lines.first().map(String::as_str),
            Some("wineserver -k (/usr/bin/box64 /nonexistent/wineserver -k)")
        );
    }

    #[test]
    fn wineserver_wait_arguments_are_wrapper_aware() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        plan.wineserver = Some(PathBuf::from("/nonexistent/wineserver"));
        plan.wineserver_wrapper = None;
        assert_eq!(
            wineserver_wait_arguments(&plan),
            vec!["/nonexistent/wineserver", "-w"]
        );

        plan.wineserver_wrapper = Some(PathBuf::from("/usr/bin/box64"));
        assert_eq!(
            wineserver_wait_arguments(&plan),
            vec!["/usr/bin/box64", "/nonexistent/wineserver", "-w"]
        );
    }

    #[test]
    fn wait_for_wineserver_skips_non_virtual_desktop_plans() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        plan.wineserver = Some(PathBuf::from("/nonexistent/wineserver"));
        let mut lines = Vec::new();
        wait_for_wineserver(&plan, &mut |line| lines.push(line.to_string()));
        assert!(lines.is_empty());
    }

    #[test]
    fn wait_for_wineserver_logs_a_virtual_desktop_wait() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::X11,
            Some(":0"),
        ))
        .unwrap();
        plan.virtual_desktop = true;
        plan.wineserver = Some(PathBuf::from("/nonexistent/wineserver"));
        plan.wineserver_wrapper = None;
        let mut lines = Vec::new();
        wait_for_wineserver(&plan, &mut |line| lines.push(line.to_string()));
        assert!(lines
            .iter()
            .any(|line| line.contains("waiting for Wine session to close")));
        assert!(lines
            .iter()
            .any(|line| line.contains("wineserver -w failed")));
    }

    #[test]
    fn wineserver_wait_timeout_is_bounded() {
        assert_eq!(WINESERVER_WAIT_TIMEOUT.as_secs(), 60);
    }

    #[test]
    fn wait_for_wineserver_stops_when_only_the_waiter_holds_the_prefix() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("prefix");
        std::fs::create_dir_all(&prefix).unwrap();
        let script = tmp.path().join("wineserver");
        std::fs::write(&script, "#!/bin/sh\nsleep 5\n").unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();

        let mut env = BTreeMap::new();
        env.insert(
            "WINEPREFIX".to_string(),
            prefix.to_string_lossy().to_string(),
        );
        let plan = LaunchPlan {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
            env,
            cwd: tmp.path().to_path_buf(),
            mode: SessionMode::X11,
            display: Some(":0".to_string()),
            virtual_desktop: true,
            wineserver: Some(script),
            wineserver_wrapper: None,
        };

        let mut lines = Vec::new();
        let start = Instant::now();
        wait_for_wineserver(&plan, &mut |line| lines.push(line.to_string()));
        let elapsed = start.elapsed();
        println!("wait_for_wineserver returned after {elapsed:?}");

        assert!(
            elapsed < Duration::from_secs(2),
            "waiter held the prefix for {elapsed:?}"
        );
        assert!(lines
            .iter()
            .any(|line| line.contains("no Wine processes left; stopping the wineserver wait")));
    }

    #[test]
    fn game_env_is_applied() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut game, container, driver, runtime) = fixture(tmp.path());
        game.env
            .insert("BOX64_DYNAREC_BIGBLOCK".into(), "1".into());
        game.env
            .insert("MESA_VK_WSI_PRESENT_MODE".into(), "mailbox".into());
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        assert_eq!(plan.env["BOX64_DYNAREC_BIGBLOCK"], "1");
        assert_eq!(plan.env["MESA_VK_WSI_PRESENT_MODE"], "mailbox");
    }

    #[test]
    fn tweaks_are_applied_but_game_env_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut game, container, driver, runtime) = fixture(tmp.path());
        game.tweaks.graphics.mesa_no_error = true;
        game.tweaks.box64.bigblock = 0;
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        assert_eq!(plan.env["MESA_NO_ERROR"], "1");
        assert_eq!(plan.env["BOX64_DYNAREC_BIGBLOCK"], "0");

        game.env.insert("MESA_NO_ERROR".into(), "0".into());
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        assert_eq!(plan.env["MESA_NO_ERROR"], "0");
    }

    #[test]
    fn container_default_env_reaches_game_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut game, mut container, driver, runtime) = fixture(tmp.path());
        container
            .default_env
            .insert("CUSTOM_VAR".into(), "from-container".into());
        container
            .default_env
            .insert("SHARED".into(), "container".into());
        game.env.insert("SHARED".into(), "game".into());
        game.env.insert("GAME_ONLY".into(), "game".into());
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        assert_eq!(plan.env["CUSTOM_VAR"], "from-container");
        assert_eq!(plan.env["SHARED"], "game");
        assert_eq!(plan.env["GAME_ONLY"], "game");
    }

    #[test]
    fn wineboot_arguments_load_wine_through_the_glibc_loader() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        plan.program = PathBuf::from("/prefix/glibc/lib/ld-linux-aarch64.so.1");
        plan.args = vec![
            "--inhibit-cache".into(),
            "--library-path".into(),
            "/prefix/glibc/lib".into(),
            "/usr/bin/wine".into(),
            "C:/game.exe".into(),
            "-flag".into(),
        ];
        assert_eq!(
            wineboot_arguments(&plan),
            vec![
                "/prefix/glibc/lib/ld-linux-aarch64.so.1",
                "--inhibit-cache",
                "--library-path",
                "/prefix/glibc/lib",
                "/usr/bin/wine",
                "wineboot",
                "-u",
            ]
        );
    }

    #[test]
    fn wayland_display_is_forwarded() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut s = spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        );
        s.wayland_display = Some("wayland-1");
        let plan = build_plan(&s).unwrap();
        assert_eq!(plan.env["WAYLAND_DISPLAY"], "wayland-1");
        assert!(plan.describe().contains("witcher3.exe"));
        assert!(plan.describe().contains("'two words'"));
    }

    #[test]
    fn invalid_game_never_reaches_wine() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut game, container, driver, runtime) = fixture(tmp.path());
        game.resolution = "nope".into();
        let spec = spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        );
        assert!(build_plan(&spec).is_err());
    }

    #[test]
    fn linker_noise_only_matches_the_bionic_message() {
        assert!(is_linker_noise(
            "warning: _r_debug not found in ld.so (bionic)"
        ));
        assert!(!is_linker_noise("wine: created the configuration directory"));
        assert!(!is_linker_noise("[stderr] some other warning"));
    }

    #[test]
    fn box64_missing_is_recognised_from_the_display_string() {
        let err = Error::Launch(
            "x86_64 Wine runner requires Box64. Install 'box64' from Remote Hub first".into(),
        );
        assert!(is_box64_missing(&err));
        assert!(!is_box64_missing(&Error::Launch(
            "no Wine runner found".into()
        )));
        assert!(!is_box64_missing(&Error::NotFound {
            kind: "runner",
            name: "ghost".into(),
        }));
    }

    #[test]
    fn box64_hint_is_its_own_install_line() {
        let mut lines = Vec::new();
        log_box64_hint(&mut |line| lines.push(line.to_string()));
        assert_eq!(
            lines,
            vec!["Box64 missing: pkg install tur-repo && pkg install box64"]
        );
    }

    #[test]
    fn wineboot_arguments_follow_the_wrapper() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let direct = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        assert_eq!(
            wineboot_arguments(&direct),
            vec!["/usr/bin/wine", "wineboot", "-u"]
        );

        let mut wrapped_runtime = runtime.clone();
        wrapped_runtime.wrapper = Some(PathBuf::from("/usr/bin/box64"));
        let wrapped = build_plan(&spec(
            &game,
            &container,
            &driver,
            &wrapped_runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        assert_eq!(
            wineboot_arguments(&wrapped),
            vec!["/usr/bin/box64", "/usr/bin/wine", "wineboot", "-u"]
        );
    }

    #[test]
    fn wineboot_environment_disables_gstreamer_mscoree_and_mshtml() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        let overrides = wineboot_environment(&plan)["WINEDLLOVERRIDES"].clone();
        assert!(overrides.contains("winegstreamer=disabled"), "{overrides}");
        assert!(overrides.contains("mscoree=d"), "{overrides}");
        assert!(overrides.contains("mshtml=d"), "{overrides}");
        assert_eq!(overrides, "winegstreamer=disabled,mscoree=d;mshtml=d");

        plan.env.insert(
            "WINEDLLOVERRIDES".into(),
            crate::env::DXVK_DLL_OVERRIDES.into(),
        );
        assert_eq!(
            wineboot_environment(&plan)["WINEDLLOVERRIDES"],
            format!(
                "{};winegstreamer=disabled,mscoree=d;mshtml=d",
                crate::env::DXVK_DLL_OVERRIDES
            )
        );
        // The plan itself keeps its own overrides for the real launch.
        assert_eq!(plan.env["WINEDLLOVERRIDES"], crate::env::DXVK_DLL_OVERRIDES);
    }

    #[test]
    fn initialize_prefix_skips_an_existing_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        let prefix = tmp.path().join("prefix");
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(prefix.join("system.reg"), b"registry").unwrap();
        plan.env.insert(
            "WINEPREFIX".into(),
            prefix.to_string_lossy().to_string(),
        );

        let mut lines = Vec::new();
        initialize_prefix(&plan, &mut |line| lines.push(line.to_string()));
        assert!(lines.is_empty());
    }

    #[test]
    fn initialize_prefix_times_out_instead_of_hanging() {
        assert_eq!(WINEBOOT_TIMEOUT.as_secs(), 300);
        let shell = Path::new("/system/bin/sh");
        if !shell.is_file() {
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let mut env = BTreeMap::new();
        env.insert(
            "WINEPREFIX".to_string(),
            tmp.path()
                .join("prefix")
                .to_string_lossy()
                .to_string(),
        );
        let plan = LaunchPlan {
            program: shell.to_path_buf(),
            args: vec!["-c".to_string(), "sleep 5".to_string()],
            env,
            cwd: tmp.path().to_path_buf(),
            mode: SessionMode::X11,
            display: Some(":0".to_string()),
            virtual_desktop: false,
            wineserver: None,
            wineserver_wrapper: None,
        };

        let mut lines = Vec::new();
        let start = Instant::now();
        initialize_prefix_with_timeout(
            &plan,
            &mut |line| lines.push(line.to_string()),
            Duration::from_millis(200),
        );
        let elapsed = start.elapsed();
        println!("initialize_prefix_with_timeout returned after {elapsed:?}");

        assert!(
            elapsed < Duration::from_secs(2),
            "wineboot blocked the launch for {elapsed:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("timed out")),
            "missing timeout log: {lines:?}"
        );
    }

    #[test]
    fn wineboot_arguments_keep_wrapper_and_glibc_loader_chain() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        // box64 -> ld-linux -> wine (non-glibc wrapper around glibc Wine).
        plan.program = PathBuf::from("/runners/box64/bin/box64");
        plan.args = vec![
            "/prefix/glibc/lib/ld-linux-aarch64.so.1".into(),
            "--inhibit-cache".into(),
            "--library-path".into(),
            "/runners/proton/lib".into(),
            "/runners/proton/bin/wine".into(),
            "C:/game.exe".into(),
            "-flag".into(),
        ];
        assert_eq!(
            wineboot_arguments(&plan),
            vec![
                "/runners/box64/bin/box64",
                "/prefix/glibc/lib/ld-linux-aarch64.so.1",
                "--inhibit-cache",
                "--library-path",
                "/runners/proton/lib",
                "/runners/proton/bin/wine",
                "wineboot",
                "-u",
            ]
        );
    }

    #[test]
    fn wineboot_arguments_accept_non_wine_launcher_names() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        plan.program = PathBuf::from("/prefix/opt/hangover-wine/bin/hangover-wine");
        plan.args = vec!["C:/game.exe".into(), "-flag".into()];
        assert_eq!(
            wineboot_arguments(&plan),
            vec![
                "/prefix/opt/hangover-wine/bin/hangover-wine",
                "wineboot",
                "-u",
            ]
        );
    }

    #[test]
    fn wineserver_commands_include_the_glibc_loader_for_glibc_binaries() {
        let loader = prefix_dir().join("glibc/lib/ld-linux-aarch64.so.1");
        if !loader.is_file() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        let wineserver = tmp.path().join("runner/bin/wineserver");
        std::fs::create_dir_all(wineserver.parent().unwrap()).unwrap();
        let interp = b"/lib/ld-linux-aarch64.so.1";
        let mut bytes = vec![0u8; 64 + 56];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
        bytes[18..20].copy_from_slice(&0xB7u16.to_le_bytes());
        bytes[32..40].copy_from_slice(&64u64.to_le_bytes());
        bytes[52..54].copy_from_slice(&64u16.to_le_bytes());
        bytes[54..56].copy_from_slice(&56u16.to_le_bytes());
        bytes[56..58].copy_from_slice(&1u16.to_le_bytes());
        let p = 64;
        bytes[p..p + 4].copy_from_slice(&3u32.to_le_bytes());
        bytes[p + 4..p + 8].copy_from_slice(&4u32.to_le_bytes());
        let data_offset = 64 + 56;
        bytes[p + 8..p + 16].copy_from_slice(&(data_offset as u64).to_le_bytes());
        let filesz = (interp.len() + 1) as u64;
        bytes[p + 32..p + 40].copy_from_slice(&filesz.to_le_bytes());
        bytes[p + 40..p + 48].copy_from_slice(&filesz.to_le_bytes());
        bytes[p + 48..p + 56].copy_from_slice(&1u64.to_le_bytes());
        bytes.extend_from_slice(interp);
        bytes.push(0);
        std::fs::write(&wineserver, bytes).unwrap();

        plan.wineserver = Some(wineserver.clone());
        plan.wineserver_wrapper = None;
        let parts = wineserver_wait_arguments(&plan);
        assert_eq!(parts[0], loader.to_string_lossy());
        assert!(parts.iter().any(|arg| arg == "--inhibit-cache"));
        assert!(parts.iter().any(|arg| arg == "--library-path"));
        assert_eq!(parts[parts.len() - 2], wineserver.to_string_lossy());
        assert_eq!(parts.last().map(String::as_str), Some("-w"));
    }

    #[test]
    fn fresh_prefix_bootstraps_before_checking_system32_executable() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let runner_dir = paths.runners_dir().join("wine-fake");
        std::fs::create_dir_all(runner_dir.join("bin")).unwrap();
        let wine = runner_dir.join("bin/wine");
        std::fs::write(
            &wine,
            "#!/bin/sh\nif [ \"$1\" = \"wineboot\" ]; then\n  mkdir -p \"$WINEPREFIX/drive_c/windows/system32\"\n  : > \"$WINEPREFIX/system.reg\"\n  : > \"$WINEPREFIX/drive_c/windows/system32/cmd.exe\"\n  exit 0\nfi\necho \"fake wine $*\"\nexit 0\n",
        )
        .unwrap();
        let wineserver = runner_dir.join("bin/wineserver");
        std::fs::write(&wineserver, "#!/bin/sh\nexit 0\n").unwrap();
        for file in [&wine, &wineserver] {
            let mut permissions = std::fs::metadata(file).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(file, permissions).unwrap();
        }

        let container = create_container(&paths, "fresh", WineArch::Win64).unwrap();
        assert!(!container.path.join("system.reg").exists());
        let executable = container.path.join("drive_c/windows/system32/cmd.exe");
        assert!(!executable.exists());

        let mut game = GameConfig::sample("fresh-cmd");
        game.executable = "C:/windows/system32/cmd.exe".into();
        game.args = vec!["/c".into(), "ver".into()];
        game.container = "fresh".into();
        game.runner = "wine-fake".into();
        crate::config::save_game(&paths.games_dir(), &game).unwrap();

        let session = SessionInfo {
            mode: SessionMode::X11,
            runtime_dir: tmp.path().join("run"),
            wayland_socket: None,
            x11_socket: None,
            display: Some(":0".into()),
        };
        let mut lines = Vec::new();
        let status = launch_game_with_x11_backend(&paths, "fresh-cmd", &session, None, &mut |line| {
            lines.push(line.to_string())
        })
        .unwrap();
        assert!(status.success(), "status: {status}, log: {lines:?}");
        assert!(container.path.join("system.reg").is_file());
        assert!(executable.is_file());
        assert!(lines
            .iter()
            .any(|line| line.contains("initializing Wine prefix")));
    }

    #[test]
    fn bootstrapped_prefix_rejects_a_missing_executable_before_x11() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let runner_dir = paths.runners_dir().join("wine-fake");
        std::fs::create_dir_all(runner_dir.join("bin")).unwrap();
        std::fs::write(runner_dir.join("bin/wine"), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(runner_dir.join("bin/wineserver"), "#!/bin/sh\nexit 0\n").unwrap();
        let container = create_container(&paths, "ready", WineArch::Win64).unwrap();
        std::fs::write(container.path.join("system.reg"), b"registry").unwrap();

        let mut game = GameConfig::sample("missing-exe");
        game.executable = "C:/windows/system32/cmd.exe".into();
        game.container = "ready".into();
        game.runner = "wine-fake".into();
        crate::config::save_game(&paths.games_dir(), &game).unwrap();

        let session = SessionInfo {
            mode: SessionMode::X11,
            runtime_dir: tmp.path().join("run"),
            wayland_socket: None,
            x11_socket: None,
            display: Some(":0".into()),
        };
        let mut lines = Vec::new();
        let err = launch_game_with_x11_backend(&paths, "missing-exe", &session, None, &mut |line| {
            lines.push(line.to_string())
        })
        .unwrap_err();
        assert!(err.to_string().contains("game executable not found"));
        assert!(!lines
            .iter()
            .any(|line| line.contains("initializing Wine prefix")));
    }

    #[test]
    fn prefix_template_capture_and_restore_keep_registry_copied_and_windows_linked() {
        use std::os::unix::fs::MetadataExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("deck");
        let prefix_a = root.join("containers/a");
        let windows_a = prefix_a.join("drive_c/windows/system32");
        std::fs::create_dir_all(&windows_a).unwrap();
        std::fs::write(prefix_a.join("system.reg"), b"SYSTEM-REG").unwrap();
        std::fs::write(prefix_a.join("user.reg"), b"USER-REG").unwrap();
        std::fs::write(prefix_a.join("userdef.reg"), b"USERDEF-REG").unwrap();
        std::fs::write(prefix_a.join(".update-timestamp"), b"123").unwrap();
        std::fs::write(windows_a.join("foo.dll"), b"foo-dll").unwrap();
        std::fs::write(prefix_a.join("drive_c/windows/.tdeck-marker"), b"skip").unwrap();
        std::fs::create_dir_all(prefix_a.join("drive_c/users")).unwrap();
        std::fs::write(prefix_a.join("drive_c/users/skip.txt"), b"skip").unwrap();

        let template = prefix_template_dir(&root, "win64-test-runner");
        save_prefix_template(&prefix_a, &template).unwrap();
        assert!(template.join("system.reg").is_file());
        assert!(template.join("user.reg").is_file());
        assert!(template.join("userdef.reg").is_file());
        assert!(template.join(".update-timestamp").is_file());
        assert!(template
            .join("drive_c/windows/system32/foo.dll")
            .is_file());
        assert!(!template.join("drive_c/windows/.tdeck-marker").exists());
        assert!(!template.join("drive_c/users").exists());

        // Registry files must be copies, not hard links.
        assert_ne!(
            std::fs::metadata(prefix_a.join("system.reg")).unwrap().ino(),
            std::fs::metadata(template.join("system.reg")).unwrap().ino()
        );
        // Windows files are captured (hard-linked when the filesystem allows).
        assert_eq!(
            std::fs::read(template.join("drive_c/windows/system32/foo.dll")).unwrap(),
            b"foo-dll".to_vec()
        );

        // Container B already has an injected foo.dll: restore must preserve it
        // and add only the missing files.
        let prefix_b = root.join("containers/b");
        let windows_b = prefix_b.join("drive_c/windows/system32");
        std::fs::create_dir_all(&windows_b).unwrap();
        std::fs::write(windows_b.join("foo.dll"), b"injected").unwrap();
        assert!(restore_prefix_template(&prefix_b, &template).unwrap());
        assert_eq!(
            std::fs::read(prefix_b.join("system.reg")).unwrap(),
            b"SYSTEM-REG".to_vec()
        );
        assert_eq!(std::fs::read(windows_b.join("foo.dll")).unwrap(), b"injected".to_vec());
        assert!(!prefix_b.join("drive_c/users").exists());

        // Container C gets foo.dll hard-linked from the template. Replacing it
        // with unlink+copy must not corrupt the template or container A.
        let prefix_c = root.join("containers/c");
        std::fs::create_dir_all(&prefix_c).unwrap();
        assert!(restore_prefix_template(&prefix_c, &template).unwrap());
        let foo_c = prefix_c.join("drive_c/windows/system32/foo.dll");
        let replacement = tmp.path().join("replacement.dll");
        std::fs::write(&replacement, b"dxvk-dll").unwrap();
        crate::util::copy_file_replacing(&replacement, &foo_c).unwrap();
        assert_eq!(std::fs::read(&foo_c).unwrap(), b"dxvk-dll".to_vec());
        assert_eq!(
            std::fs::read(template.join("drive_c/windows/system32/foo.dll")).unwrap(),
            b"foo-dll".to_vec()
        );
        assert_eq!(
            std::fs::read(windows_a.join("foo.dll")).unwrap(),
            b"foo-dll".to_vec()
        );
    }

    #[test]
    fn initialize_prefix_restores_a_cached_template_without_wineboot() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();

        let source = create_container(&paths, "source", WineArch::Win64).unwrap();
        std::fs::create_dir_all(source.path.join("drive_c/windows/system32")).unwrap();
        std::fs::write(source.path.join("system.reg"), b"cached-reg").unwrap();
        std::fs::write(
            source.path.join("drive_c/windows/system32/foo.dll"),
            b"foo",
        )
        .unwrap();

        let plan = LaunchPlan {
            program: PathBuf::from("/nonexistent/wine"),
            args: vec![
                "C:/game.exe".to_string(),
                "arg".to_string(),
            ],
            env: BTreeMap::from([
                (
                    "WINEPREFIX".to_string(),
                    paths
                        .containers_dir()
                        .join("target")
                        .to_string_lossy()
                        .to_string(),
                ),
                ("WINEARCH".to_string(), "win64".to_string()),
            ]),
            cwd: tmp.path().to_path_buf(),
            mode: SessionMode::X11,
            display: Some(":0".to_string()),
            virtual_desktop: false,
            wineserver: Some(PathBuf::from("/usr/bin/wineserver")),
            wineserver_wrapper: None,
        };
        let key = prefix_template_key(&plan);
        let template = prefix_template_dir(paths.root(), &key);
        save_prefix_template(&source.path, &template).unwrap();

        let target = paths.containers_dir().join("target");
        let mut lines = Vec::new();
        initialize_prefix_with_timeout(&plan, &mut |line| lines.push(line.to_string()), Duration::from_millis(100));
        assert!(target.join("system.reg").is_file());
        assert!(target.join("drive_c/windows/system32/foo.dll").is_file());
        assert!(lines
            .iter()
            .any(|line| line.contains(&format!("prefix template: restored from cache ({key})"))));
        assert!(!lines
            .iter()
            .any(|line| line.contains("initializing Wine prefix")));
    }

    #[test]
    fn apply_native_wayland_drops_display_and_keeps_wayland_display() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let mut plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::Wayland,
            Some(":0"),
        ))
        .unwrap();
        assert_eq!(plan.env["DISPLAY"], ":0");
        apply_native_wayland(&mut plan, SessionMode::Wayland, Some("wayland-1"));
        assert!(!plan.env.contains_key("DISPLAY"));
        assert_eq!(plan.env["WAYLAND_DISPLAY"], "wayland-1");
        assert!(plan.display.is_none());
        assert_eq!(plan.mode, SessionMode::Wayland);
    }

    #[test]
    fn routing_decision_selects_termux_x11_display_zero() {
        let target = |display: &str,
                      wayland_active: bool,
                      xwayland: bool,
                      dri3: Option<bool>,
                      installed: bool,
                      fallback_disabled: bool| {
            if x11::should_route_to_termux_x11(
                display,
                wayland_active,
                xwayland,
                dri3,
                installed,
                fallback_disabled,
            ) {
                x11::preferred_termux_x11_display_from(false, false, || {
                    Some(":1".to_string())
                })
            } else {
                Some(display.to_string())
            }
        };

        // Wayland env/session active -> forced onto Termux:X11 `:0`.
        assert_eq!(
            target(":2", true, false, Some(false), true, false).as_deref(),
            Some(":0")
        );
        // DISPLAY=:2 Xwayland (or non-`:0`) with termux-x11 installed -> `:0`.
        assert_eq!(
            target(":2", false, true, Some(false), true, false).as_deref(),
            Some(":0")
        );
        assert_eq!(
            target(":2", false, false, Some(true), true, false).as_deref(),
            Some(":0")
        );
        // Healthy Termux:X11 `:0` stays `:0`.
        assert_eq!(
            target(":0", false, false, Some(true), true, false).as_deref(),
            Some(":0")
        );
        // Explicit debug opt-out keeps the original display.
        assert_eq!(
            target(":2", false, true, Some(false), true, true).as_deref(),
            Some(":2")
        );
    }

    #[test]
    fn native_wayland_opt_in_needs_wayland_display_and_runner_driver() {
        let requested = env::native_wayland_requested_from(&|key| {
            (key == env::WINE_WAYLAND_ENV).then(|| "native".to_string())
        });
        assert!(requested);
        assert!(should_use_native_wayland(
            requested,
            Some("wayland-1"),
            true
        ));
        assert!(!should_use_native_wayland(requested, None, true));
        assert!(!should_use_native_wayland(
            requested,
            Some("wayland-1"),
            false
        ));
        assert!(!should_use_native_wayland(
            false,
            Some("wayland-1"),
            true
        ));
    }

    #[test]
    fn routed_display_plan_keeps_shmem_preload_and_dri3_disable() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, container, driver, runtime) = fixture(tmp.path());
        let plan = build_plan(&spec(
            &game,
            &container,
            &driver,
            &runtime,
            SessionMode::X11,
            Some(":0"),
        ))
        .unwrap();
        assert_eq!(plan.env["DISPLAY"], ":0");
        assert!(plan.env["LD_PRELOAD"].contains("libandroid-shmem.so"));
        assert_eq!(plan.env["LIBGL_DRI3_DISABLE"], "1");
    }
}
