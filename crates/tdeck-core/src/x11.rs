//! X11 lifecycle for the Wayland bridge and for terminal launches.
//!
//! Wine needs an X11 display. A Wayland session has none, so
//! [`X11Session::ensure_wayland`] adopts a live X11 server when possible and
//! otherwise bridges through `Xwayland` (with `termux-x11` as a fallback).
//! When the user already runs termux-x11, its live socket is adopted as an X11
//! session. A desktop/tool/game launch from a plain terminal auto-starts
//! termux-x11 through [`X11Session::ensure_terminal_with`] and keeps its guard
//! alive for the whole launch.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::str::FromStr;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::paths::prefix_dir;
use crate::runners::which;
use crate::session::{
    parse_display_number, socket_is_alive, x11_socket_path, SessionInfo,
};

/// How long to wait for a freshly spawned X11 server socket.
pub const START_TIMEOUT: Duration = Duration::from_secs(15);

/// How long to wait for an already-running termux-x11 process to publish its
/// socket before treating it as stale.
const EXISTING_SERVER_WAIT: Duration = Duration::from_secs(3);

/// Upper bound for an Android `am start` / `cmd package` call.
const ANDROID_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// Upper bound for probing a display with `xdpyinfo`.
pub const DRI3_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Environment variable that disables the automatic Xwayland -> Termux:X11
/// fallback when set to `1`.
pub const NO_WAYLAND_FALLBACK_ENV: &str = "TDECK_NO_WAYLAND_FALLBACK";

/// Android activity that shows the X11 canvas.
pub const X11_ACTIVITY: &str = "com.termux.x11/.MainActivity";

/// Android package of the `termux-x11-extra` client.
pub const X11_EXTRA_PACKAGE: &str = "com.termux.x11.extra";
/// Android activity of the `termux-x11-extra` client.
pub const X11_EXTRA_ACTIVITY: &str = "com.termux.x11.extra/com.termux.x11.MainActivity";

/// External Android X11 client used for Wayland launches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum X11Backend {
    /// Prefer `termux-x11-extra`, then `termux-x11`.
    #[default]
    Auto,
    /// The `termux-x11-extra` client (`com.termux.x11.extra`).
    TermuxX11Extra,
    /// The standard `termux-x11` client.
    TermuxX11,
}

impl X11Backend {
    /// Every selectable backend, with `Auto` first.
    pub const ALL: [Self; 3] = [Self::Auto, Self::TermuxX11Extra, Self::TermuxX11];

    /// Stable configuration / CLI spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::TermuxX11Extra => "termux-x11-extra",
            Self::TermuxX11 => "termux-x11",
        }
    }

    /// Human-readable label for the UIs.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::TermuxX11Extra => "Termux:X11 Extra",
            Self::TermuxX11 => "Termux:X11",
        }
    }

    /// Binary name, or `None` for `Auto`.
    pub fn command(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::TermuxX11Extra => Some("termux-x11-extra"),
            Self::TermuxX11 => Some("termux-x11"),
        }
    }

    /// Absolute binary path under `$PREFIX/bin`, when it exists.
    ///
    /// `Auto` prefers `termux-x11-extra`, then `termux-x11`. A concrete backend
    /// only inspects its own binary.
    pub fn binary_path(self) -> Option<PathBuf> {
        match self {
            Self::Auto => Self::TermuxX11Extra
                .binary_path()
                .or_else(|| Self::TermuxX11.binary_path()),
            concrete => {
                let path = prefix_dir().join("bin").join(concrete.command()?);
                path.is_file().then_some(path)
            }
        }
    }

    /// Is this backend's binary present in `$PREFIX/bin`?
    ///
    /// For `Auto`, true when either concrete client is installed.
    pub fn installed(self) -> bool {
        self.binary_path().is_some()
    }
}

impl FromStr for X11Backend {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "termux-x11-extra" => Ok(Self::TermuxX11Extra),
            "termux-x11" => Ok(Self::TermuxX11),
            _ => Err(format!(
                "unknown X11 backend '{value}' (expected auto, termux-x11-extra or termux-x11)"
            )),
        }
    }
}

/// Concrete X11 clients installed in `$PREFIX/bin`, Extra first.
pub fn installed_backends() -> Vec<X11Backend> {
    [X11Backend::TermuxX11Extra, X11Backend::TermuxX11]
        .into_iter()
        .filter(|backend| backend.installed())
        .collect()
}

/// Resolve `backend` to an installed client and its absolute binary path.
///
/// `Auto` deterministically prefers `termux-x11-extra`. Returns
/// [`Error::Launch`] with installation guidance when the requested binary (or,
/// for `Auto`, both binaries) is absent.
pub fn resolve_binary(backend: X11Backend) -> Result<(X11Backend, PathBuf)> {
    match backend {
        X11Backend::Auto => {
            for candidate in [X11Backend::TermuxX11Extra, X11Backend::TermuxX11] {
                if let Some(path) = candidate.binary_path() {
                    return Ok((candidate, path));
                }
            }
            Err(missing_binary_error(X11Backend::Auto))
        }
        concrete => concrete
            .binary_path()
            .map(|path| (concrete, path))
            .ok_or_else(|| missing_binary_error(concrete)),
    }
}

fn missing_binary_error(backend: X11Backend) -> Error {
    let bin = prefix_dir().join("bin");
    match backend.command() {
        None => Error::Launch(format!(
            "no Termux:X11 client found in $PREFIX/bin ({}); install termux-x11-extra \
             or termux-x11 so its binary is available in $PREFIX/bin \
             (termux-x11: pkg install termux-x11-nightly; for termux-x11-extra \
             follow the companion package in its release notes)",
            bin.display()
        )),
        Some("termux-x11") => Error::Launch(format!(
            "termux-x11 is not installed in $PREFIX/bin ({}); install termux-x11 \
             (for example: pkg install termux-x11-nightly) so its binary is available \
             in $PREFIX/bin",
            bin.display()
        )),
        Some("termux-x11-extra") => Error::Launch(format!(
            "termux-x11-extra is not installed in $PREFIX/bin ({}); install its \
             companion package from the termux-x11-extra release notes so \
             $PREFIX/bin/termux-x11-extra is available",
            bin.display()
        )),
        Some(command) => Error::Launch(format!(
            "{command} is not installed in $PREFIX/bin ({}); install {command} \
             so its binary is available in $PREFIX/bin",
            bin.display()
        )),
    }
}

fn selected_backend(backend: X11Backend) -> X11Backend {
    match backend {
        X11Backend::Auto => installed_backends()
            .first()
            .copied()
            .unwrap_or(X11Backend::TermuxX11),
        concrete => concrete,
    }
}

/// Temp variables forced on the X11 server process.
///
/// The socket wait checks `$PREFIX/tmp/.X11-unix`, so the server must use the
/// same `$PREFIX/tmp` as Wine. Inherited host temp values are overridden, not
/// kept as a fallback.
fn x11_temp_env(tmp: &Path) -> [(&'static str, String); 3] {
    let value = tmp.to_string_lossy().to_string();
    [
        ("TMPDIR", value.clone()),
        ("TEMP", value.clone()),
        ("TMP", value),
    ]
}

/// Guard that owns the X11 server process if TermuxDeck started it.
#[derive(Debug)]
pub struct X11Session {
    child: Option<Child>,
    display: String,
    label: &'static str,
}

impl X11Session {
    /// Ensure an X11 server is alive for `display`, using `backend`.
    ///
    /// Shared by the Wayland fallback and terminal launches. If a server is
    /// already running it is adopted (never stopped on drop); otherwise it is
    /// started, focused and owned by the returned guard.
    pub fn ensure_with(
        runtime_dir: &Path,
        display: &str,
        backend: X11Backend,
        log: &mut dyn FnMut(&str),
    ) -> Result<Self> {
        let selected = selected_backend(backend);
        let command = selected.command().unwrap_or("termux-x11");
        let socket = x11_socket_path(runtime_dir, display)
            .ok_or_else(|| Error::Launch(format!("invalid X11 display '{display}'")))?;
        let prefix_tmp = prefix_dir().join("tmp");
        let roots = x11_roots(runtime_dir, &prefix_tmp);

        match display_availability(
            x11_display_alive(runtime_dir, display),
            termux_x11_process_for_display(display),
        ) {
            DisplayAvailability::Live => {
                log(&format!("{command} {display} already running"));
                // Make sure the canvas is in front even when we adopted it.
                focus_android_activity_for(selected, log);
                return Ok(Self {
                    child: None,
                    display: display.to_string(),
                    label: command,
                });
            }
            DisplayAvailability::Starting => {
                // A termux-x11 process for this display exists but its socket
                // has not appeared yet. Give it a short grace period instead
                // of spawning a duplicate that exits with status 1.
                if wait_for_x11_display_for_roots(&roots, display, EXISTING_SERVER_WAIT)
                    .is_some()
                {
                    log(&format!("{command} {display} already running"));
                    focus_android_activity_for(selected, log);
                    return Ok(Self {
                        child: None,
                        display: display.to_string(),
                        label: command,
                    });
                }
                let pids = termux_x11_process_ids(display);
                if !pids.is_empty() {
                    log(&format!(
                        "{command} process for {display} has no live socket; stopping stale process"
                    ));
                    let stopped = kill_stale_x11_processes(&pids);
                    if stopped > 0 {
                        log(&format!(
                            "stopped {stopped} stale termux-x11 process(es) for {display}"
                        ));
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    if termux_x11_process_for_display(display) {
                        return Err(Error::Launch(format!(
                            "{command} process for {display} has no live socket and could not be \
                             stopped; stop it manually (pkill -9 -f termux-x11) and retry"
                        )));
                    }
                }
            }
            DisplayAvailability::Absent => {}
        }

        // A killed server can leave its socket and lock files behind. Remove
        // every stale candidate so the fresh client is not blocked by a path
        // nobody is listening on. Live sockets are never touched.
        let _ = std::fs::create_dir_all(&prefix_tmp);
        remove_stale_x11_artifacts_for_roots(&roots, display, log);

        let (resolved, binary) = resolve_binary(backend)?;
        let command = resolved.command().unwrap_or("termux-x11");
        // The activity must be in front before the server draws its first
        // frame; otherwise the user can miss the startup window.
        focus_android_activity_for(resolved, log);
        log(&format!("starting {command} {display} -ac"));

        let mut child_command = Command::new(&binary);
        child_command
            .arg(display)
            .arg("-ac")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // termux-x11 needs the Termux prefix and runtime dir; inherit the host
        // environment here (the clean environment is only for Wine), but force
        // the temp variables so server and Wine share `$PREFIX/tmp`.
        for (key, value) in x11_temp_env(&prefix_tmp) {
            child_command.env(key, value);
        }
        let mut child = child_command.spawn().map_err(|e| {
            if resolved == X11Backend::TermuxX11Extra {
                Error::Launch(format!(
                    "cannot start termux-x11-extra: {e} (check its companion package \
                     and $PREFIX/bin/termux-x11-extra)"
                ))
            } else {
                Error::Launch(format!(
                    "cannot start termux-x11: {e} (install with: pkg install termux-x11-nightly)"
                ))
            }
        })?;

        // A wrapper exiting early is not proof of failure: keep waiting across
        // every socket candidate until the timeout, then report the status.
        let live_socket = match wait_for_x11_display_for_roots(&roots, display, START_TIMEOUT) {
            Some(socket) => socket,
            None => {
                let status = child.try_wait().ok().flatten();
                let _ = child.kill();
                let _ = child.wait();
                let hint = match status {
                    Some(status) => format!(", process exited with {status}"),
                    None => String::new(),
                };
                return Err(Error::Launch(format!(
                    "{command} did not create {} within {}s{hint}",
                    socket.display(),
                    START_TIMEOUT.as_secs()
                )));
            }
        };

        log(&format!(
            "{command} socket ready: {}",
            live_socket.display()
        ));

        Ok(Self {
            child: Some(child),
            display: display.to_string(),
            label: command,
        })
    }

    /// Ensure an X11 display for a terminal launch.
    ///
    /// Uses the session's display when it has one, otherwise `:0`. A live
    /// server is adopted; otherwise termux-x11 is started and focused so the
    /// Android activity is visible before Wine draws. The caller keeps the
    /// guard alive for the whole launch and stops only an owned server.
    pub fn ensure_terminal_with(
        session: &SessionInfo,
        backend: X11Backend,
        log: &mut dyn FnMut(&str),
    ) -> Result<Self> {
        let display = terminal_display(session);
        Self::ensure_with(&session.runtime_dir, display, backend, log)
    }

    /// Ensure an X11 display for a Wayland session with the automatic client.
    ///
    /// A live X11 socket is adopted. Otherwise `Xwayland` is started on the
    /// first free display, falling back to the termux-x11 lifecycle when it is
    /// unavailable or fails.
    pub fn ensure_wayland(session: &SessionInfo, log: &mut dyn FnMut(&str)) -> Result<Self> {
        Self::ensure_wayland_with(session, X11Backend::Auto, log)
    }

    /// Ensure an X11 display for a Wayland session using `backend` as the
    /// termux-x11 fallback.
    pub fn ensure_wayland_with(
        session: &SessionInfo,
        backend: X11Backend,
        log: &mut dyn FnMut(&str),
    ) -> Result<Self> {
        if let Some(display) = live_display(session) {
            log(&format!(
                "using live X11 display {display} for the Wayland session"
            ));
            return Ok(Self {
                child: None,
                display,
                label: "Xwayland",
            });
        }

        if which("Xwayland").is_some() {
            match start_xwayland(&session.runtime_dir, log) {
                Ok(guard) => return Ok(guard),
                Err(error) => log(&format!(
                    "Xwayland unavailable: {error}; falling back to {}",
                    selected_backend(backend).as_str()
                )),
            }
        } else {
            log(&format!(
                "Xwayland is not on PATH; falling back to {}",
                selected_backend(backend).as_str()
            ));
        }

        let fallback_available = backend != X11Backend::Auto || !installed_backends().is_empty();
        if fallback_available {
            return Self::ensure_with(&session.runtime_dir, ":0", backend, log);
        }

        Err(Error::Launch(
            "the Wayland session has no usable X11 display, and Wine requires X11. \
             Install Xwayland or termux-x11 (for example: pkg install xwayland \
             termux-x11-nightly), and/or install a Remote Hub runner \
             (tdeck hub install hangover-termux)."
                .to_string(),
        ))
    }

    pub fn display(&self) -> &str {
        &self.display
    }

    /// Was this server started by TermuxDeck?
    pub fn owned(&self) -> bool {
        self.child.is_some()
    }

    /// Stop the server if we own it.
    pub fn stop(mut self, log: &mut dyn FnMut(&str)) {
        self.terminate(log);
    }

    fn terminate(&mut self, log: &mut dyn FnMut(&str)) {
        self.terminate_in(Path::new("/proc"), log);
    }

    fn terminate_in(&mut self, proc_root: &Path, log: &mut dyn FnMut(&str)) {
        if let Some(mut child) = self.child.take() {
            // Another overlapping launch (or any other client) may still use
            // this display. Never tear the server down underneath it: drop
            // the handle without killing and leave the child detached.
            if !should_stop_owned_server(&self.display, proc_root, std::process::id()) {
                log(&format!(
                    "keeping {} on {} alive: other clients are still using it",
                    self.label, self.display
                ));
                return;
            }
            log(&format!("stopping {} on {}", self.label, self.display));
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for X11Session {
    fn drop(&mut self) {
        if self.child.is_some() {
            self.terminate_in(Path::new("/proc"), &mut |_| {});
        }
    }
}

/// Display to use for a terminal launch: the session's own display or `:0`.
///
/// A blank value is treated as absent so a stale but empty `$DISPLAY` still
/// falls back to the conventional Termux:X11 display.
pub(crate) fn terminal_display(session: &SessionInfo) -> &str {
    session
        .display
        .as_deref()
        .map(str::trim)
        .filter(|display| !display.is_empty())
        .unwrap_or(":0")
}

/// Adopt a live X11 socket named by the session or the live environment.
pub(crate) fn live_display(session: &SessionInfo) -> Option<String> {
    let candidates = [session.display.clone(), std::env::var("DISPLAY").ok()];
    for display in candidates.into_iter().flatten() {
        if display.trim().is_empty() {
            continue;
        }
        if x11_display_alive(&session.runtime_dir, &display) {
            return Some(display);
        }
    }
    None
}

/// Start Xwayland on the first free display and return an owned guard.
fn start_xwayland(runtime_dir: &Path, log: &mut dyn FnMut(&str)) -> Result<X11Session> {
    let display = find_free_x11_display(runtime_dir, 1)
        .ok_or_else(|| Error::Launch("no free X11 display for Xwayland".to_string()))?;

    log(&format!(
        "starting Xwayland {display} -rootless -ac -nolisten tcp"
    ));
    let mut child = Command::new("Xwayland")
        .arg(&display)
        .args(["-rootless", "-ac", "-nolisten", "tcp"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::Launch(format!("cannot start Xwayland: {e}")))?;

    // Wait for the socket even if the child exits immediately; Xwayland can
    // fork or trap the parent before the display is ready.
    if wait_for_x11_display(runtime_dir, &display, START_TIMEOUT) {
        log(&format!("Xwayland socket ready for {display}"));
        return Ok(X11Session {
            child: Some(child),
            display,
            label: "Xwayland",
        });
    }

    let status = child.try_wait().ok().flatten();
    let _ = child.kill();
    let _ = child.wait();
    let hint = match status {
        Some(status) => format!(", process exited with {status}"),
        None => String::new(),
    };
    Err(Error::Launch(format!(
        "Xwayland did not create a socket for {display} within {}s{hint}",
        START_TIMEOUT.as_secs()
    )))
}

/// Availability of an X11 display before deciding whether to spawn a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisplayAvailability {
    Live,
    Starting,
    Absent,
}

fn display_availability(any_live_socket: bool, termux_process: bool) -> DisplayAvailability {
    if any_live_socket {
        DisplayAvailability::Live
    } else if termux_process {
        DisplayAvailability::Starting
    } else {
        DisplayAvailability::Absent
    }
}

/// Every root that can hold `.X11-unix/XN` and `.XN-lock` files.
fn x11_roots(runtime_dir: &Path, prefix_tmp: &Path) -> Vec<PathBuf> {
    vec![
        runtime_dir.to_path_buf(),
        prefix_tmp.to_path_buf(),
        PathBuf::from("/tmp"),
    ]
}

fn x11_socket_candidates_for_roots(roots: &[PathBuf], display: &str) -> Vec<PathBuf> {
    let Some(number) = parse_display_number(display.trim()) else {
        return Vec::new();
    };
    let name = format!("X{number}");
    roots
        .iter()
        .map(|root| root.join(".X11-unix").join(&name))
        .collect()
}

fn x11_lock_candidates_for_roots(roots: &[PathBuf], display: &str) -> Vec<PathBuf> {
    let Some(number) = parse_display_number(display.trim()) else {
        return Vec::new();
    };
    let name = format!(".X{number}-lock");
    roots.iter().map(|root| root.join(&name)).collect()
}

/// Is any conventional X11 socket for `display` alive under `roots`?
fn x11_display_alive_for_roots(roots: &[PathBuf], display: &str) -> bool {
    x11_socket_candidates_for_roots(roots, display)
        .iter()
        .any(|socket| socket_is_alive(socket))
}

fn live_x11_socket_for_roots(roots: &[PathBuf], display: &str) -> Option<PathBuf> {
    x11_socket_candidates_for_roots(roots, display)
        .into_iter()
        .find(|socket| socket_is_alive(socket))
}

/// Is any conventional X11 socket for `display` alive?
fn x11_display_alive(runtime_dir: &Path, display: &str) -> bool {
    let prefix_tmp = prefix_dir().join("tmp");
    x11_display_alive_for_roots(&x11_roots(runtime_dir, &prefix_tmp), display)
}

/// Poll every socket candidate for `display` until one accepts connections.
fn wait_for_x11_display_for_roots(
    roots: &[PathBuf],
    display: &str,
    timeout: Duration,
) -> Option<PathBuf> {
    let start = Instant::now();
    loop {
        if let Some(socket) = live_x11_socket_for_roots(roots, display) {
            return Some(socket);
        }
        if start.elapsed() >= timeout {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Poll the conventional X11 socket locations with the shared 200ms cadence.
fn wait_for_x11_display(runtime_dir: &Path, display: &str, timeout: Duration) -> bool {
    let prefix_tmp = prefix_dir().join("tmp");
    wait_for_x11_display_for_roots(&x11_roots(runtime_dir, &prefix_tmp), display, timeout)
        .is_some()
}

/// Remove every stale X11 socket and lock artifact for `display` under `roots`.
///
/// Nothing is removed while any socket candidate is alive, so an adopted
/// server is never disturbed. Returns `true` when at least one stale file was
/// removed. Each removal is logged as `removing stale X11 socket <path>` or
/// `removing stale X11 lock <path>`.
pub(crate) fn remove_stale_x11_artifacts_for_roots(
    roots: &[PathBuf],
    display: &str,
    log: &mut dyn FnMut(&str),
) -> bool {
    let sockets = x11_socket_candidates_for_roots(roots, display);
    if sockets.iter().any(|socket| socket_is_alive(socket)) {
        return false;
    }
    let mut removed = false;
    for socket in &sockets {
        if remove_stale_socket(socket) {
            log(&format!("removing stale X11 socket {}", socket.display()));
            removed = true;
        }
    }
    for lock in x11_lock_candidates_for_roots(roots, display) {
        if lock.symlink_metadata().is_ok() && std::fs::remove_file(&lock).is_ok() {
            log(&format!("removing stale X11 lock {}", lock.display()));
            removed = true;
        }
    }
    removed
}

/// Remove a socket file that exists but has no listener behind it.
///
/// Returns `true` when a stale socket was removed. A live socket (or a missing
/// one) is left untouched so an adopted server is never disturbed.
fn remove_stale_socket(path: &Path) -> bool {
    if !path.exists() || socket_is_alive(path) {
        return false;
    }
    std::fs::remove_file(path).is_ok()
}

/// Parse the extension names out of `xdpyinfo` output.
///
/// Header/screen lines carry a `:` (`name of display: :0`, `dimensions: ...`)
/// and are skipped; extension names are the indented, colon-free tokens.
pub fn parse_xdpyinfo_extensions(stdout: &str) -> Vec<String> {
    let mut extensions = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.contains(':') {
            continue;
        }
        let Some(name) = trimmed.split_whitespace().next() else {
            continue;
        };
        if !extensions.iter().any(|seen| seen == name) {
            extensions.push(name.to_string());
        }
    }
    extensions
}

/// Does `xdpyinfo` output list the `DRI3` extension?
pub fn xdpyinfo_has_dri3(stdout: &str) -> bool {
    parse_xdpyinfo_extensions(stdout)
        .iter()
        .any(|extension| extension == "DRI3")
}

fn is_xwayland_executable(arg: &[u8]) -> bool {
    let text = String::from_utf8_lossy(arg);
    Path::new(text.trim())
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("Xwayland"))
}

/// Does a NUL-separated `/proc/<pid>/cmdline` describe Xwayland on `display`?
pub fn cmdline_is_xwayland(cmdline: &[u8], display: &str) -> bool {
    let Some(number) = parse_display_number(display.trim()) else {
        return false;
    };
    let args: Vec<&[u8]> = cmdline
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .collect();
    let mentions_xwayland = args.iter().any(|arg| is_xwayland_executable(arg));
    if !mentions_xwayland {
        return false;
    }
    let wanted = format!(":{number}");
    let screen = format!("{wanted}.");
    args.iter()
        .filter(|arg| !is_xwayland_executable(arg))
        .any(|arg| {
            let value = String::from_utf8_lossy(arg);
            let value = value.trim();
            value == wanted || value.starts_with(&screen)
        })
}

/// Is an `Xwayland` process on `display` visible under `proc_root`?
pub fn display_is_xwayland_in(proc_root: &Path, display: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let cmdline = match std::fs::read(entry.path().join("cmdline")) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        if cmdline_is_xwayland(&cmdline, display) {
            return true;
        }
    }
    false
}

/// Is `display` served by rootless Xwayland on this host?
pub fn display_is_xwayland(display: &str) -> bool {
    display_is_xwayland_in(Path::new("/proc"), display)
}

fn is_termux_x11_executable(arg: &[u8]) -> bool {
    let text = String::from_utf8_lossy(arg);
    let trimmed = text.trim();
    Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "termux-x11" || name == "termux-x11-extra")
}

/// Does a NUL-separated `/proc/<pid>/cmdline` describe `termux-x11` or
/// `termux-x11-extra` serving `display`?
pub fn cmdline_is_termux_x11(cmdline: &[u8], display: &str) -> bool {
    let Some(number) = parse_display_number(display.trim()) else {
        return false;
    };
    let args: Vec<&[u8]> = cmdline
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .collect();
    let Some(executable) = args.iter().position(|arg| is_termux_x11_executable(arg)) else {
        return false;
    };
    let wanted = format!(":{number}");
    let screen = format!("{wanted}.");
    args.iter()
        .enumerate()
        .filter(|(index, _)| *index != executable)
        .any(|(_, arg)| {
            let value = String::from_utf8_lossy(arg);
            let value = value.trim();
            value == wanted || value.starts_with(&screen)
        })
}

/// PIDs under `proc_root` whose command line is termux-x11 on `display`.
pub(crate) fn termux_x11_process_ids_in(proc_root: &Path, display: &str) -> Vec<u32> {
    let mut ids = Vec::new();
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return ids;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        if cmdline_is_termux_x11(&cmdline, display) {
            ids.push(pid);
        }
    }
    ids
}

/// Is a termux-x11 / termux-x11-extra process on `display` visible under
/// `proc_root`?
pub(crate) fn termux_x11_process_for_display_in(proc_root: &Path, display: &str) -> bool {
    !termux_x11_process_ids_in(proc_root, display).is_empty()
}

/// Is a termux-x11 / termux-x11-extra process on `display` running?
pub(crate) fn termux_x11_process_for_display(display: &str) -> bool {
    termux_x11_process_for_display_in(Path::new("/proc"), display)
}

fn termux_x11_process_ids(display: &str) -> Vec<u32> {
    termux_x11_process_ids_in(Path::new("/proc"), display)
}

fn kill_stale_x11_processes(pids: &[u32]) -> usize {
    let mut stopped = 0;
    for pid in pids {
        let ok = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if ok {
            stopped += 1;
        }
    }
    stopped
}

/// Does a NUL-separated `/proc/<pid>/environ` set `DISPLAY` to `display`?
///
/// Matches exact `:N` and screen-suffixed `:N.S` values; unrelated variables
/// such as `FOO_DISPLAY` are ignored.
pub fn environ_uses_display(environ: &[u8], display: &str) -> bool {
    let Some(number) = parse_display_number(display.trim()) else {
        return false;
    };
    let wanted = format!(":{number}");
    let screen = format!("{wanted}.");
    environ.split(|byte| *byte == 0).any(|entry| {
        let Ok(entry) = std::str::from_utf8(entry) else {
            return false;
        };
        let Some(value) = entry.strip_prefix("DISPLAY=") else {
            return false;
        };
        let value = value.trim();
        value == wanted || value.starts_with(&screen)
    })
}

/// Is `/proc/<pid>` a zombie (or dead) process?
fn process_is_zombie(proc_pid_dir: &Path) -> bool {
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

/// Does a NUL-separated `/proc/<pid>/cmdline` describe TermuxDeck's
/// launcher/CLI or TUI (`tdeck` / `tdeck-tui`)?
pub fn cmdline_is_tdeck(cmdline: &[u8]) -> bool {
    let Some(first) = cmdline.split(|byte| *byte == 0).find(|arg| !arg.is_empty()) else {
        return false;
    };
    let text = String::from_utf8_lossy(first);
    Path::new(text.trim())
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "tdeck" || name == "tdeck-tui")
}

/// Is another live TermuxDeck process (`tdeck` / `tdeck-tui`) running under
/// `proc_root`, excluding `exclude_pid` and zombies?
pub(crate) fn other_tdeck_processes_in(proc_root: &Path, exclude_pid: u32) -> bool {
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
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
        if process_is_zombie(&dir) {
            continue;
        }
        let Ok(cmdline) = std::fs::read(dir.join("cmdline")) else {
            continue;
        };
        if cmdline_is_tdeck(&cmdline) {
            return true;
        }
    }
    false
}

/// Is `display` still in use by any live process under `proc_root` other than
/// `exclude_pid`?
///
/// Counts processes with `DISPLAY=<display>` in their environment and any
/// other live `tdeck` / `tdeck-tui` process (an overlapping launch waiting to
/// take over the desktop may not have exported `DISPLAY` yet). Unreadable
/// environments (other users, races) are ignored, and zombies are skipped.
pub(crate) fn display_in_use_by_other_processes_in(
    proc_root: &Path,
    display: &str,
    exclude_pid: u32,
) -> bool {
    if parse_display_number(display.trim()).is_none() {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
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
        if process_is_zombie(&dir) {
            continue;
        }
        let Ok(environ) = std::fs::read(dir.join("environ")) else {
            continue;
        };
        if environ_uses_display(&environ, display) {
            return true;
        }
    }
    other_tdeck_processes_in(proc_root, exclude_pid)
}

/// [`display_in_use_by_other_processes_in`] using the live `/proc` and the
/// current process as the excluded pid.
pub fn display_in_use_by_other_processes(display: &str) -> bool {
    display_in_use_by_other_processes_in(Path::new("/proc"), display, std::process::id())
}

/// Should an owned server for `display` be stopped? False while another live
/// process still uses the display.
pub(crate) fn should_stop_owned_server(display: &str, proc_root: &Path, pid: u32) -> bool {
    !display_in_use_by_other_processes_in(proc_root, display, pid)
}

/// Probe whether `display` reports the DRI3 extension.
///
/// Preference order:
/// 1. `xdpyinfo -display <display>` when the binary is installed (`DRI3` line).
/// 2. `/proc` scan for an `Xwayland` process bound to the display -> `Some(false)`.
/// 3. `None` when the answer is unknown (callers assume usable).
pub fn probe_display_dri3_with(
    display: &str,
    xdpyinfo: Option<&Path>,
    proc_root: &Path,
    timeout: Duration,
) -> Option<bool> {
    if let Some(xdpyinfo) = xdpyinfo {
        let mut command = Command::new(xdpyinfo);
        command.args(["-display", display]);
        if let Some(output) = command_output_with_timeout(command, timeout) {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                return Some(xdpyinfo_has_dri3(&stdout));
            }
        }
    }
    if display_is_xwayland_in(proc_root, display) {
        return Some(false);
    }
    None
}

/// Probe whether the live `display` has DRI3; `None` means unknown.
pub fn probe_display_dri3(display: &str) -> Option<bool> {
    let xdpyinfo = which("xdpyinfo");
    probe_display_dri3_with(
        display,
        xdpyinfo.as_deref(),
        Path::new("/proc"),
        DRI3_PROBE_TIMEOUT,
    )
}

fn dri3_warning_for(display: &str, xwayland: bool) -> String {
    let reason = if xwayland {
        "is Xwayland without DRI3"
    } else {
        "has no DRI3"
    };
    format!(
        "display {display} {reason}; Vulkan/DXVK presentation may fail — launches auto-fallback \
         to Termux:X11 on a free display (set {NO_WAYLAND_FALLBACK_ENV}=1 to disable)"
    )
}

/// Human-readable warning when `display` is Xwayland or lacks DRI3.
pub fn display_dri3_warning(display: &str) -> Option<String> {
    let xwayland = display_is_xwayland(display);
    let missing = display_needs_termux_fallback(display, xwayland, probe_display_dri3(display));
    missing.then(|| dri3_warning_for(display, xwayland))
}

/// Should `display` be replaced by a dedicated Termux:X11 display?
///
/// Pure helper: true when the display is known Xwayland or the probe reported
/// DRI3 missing, regardless of the opt-out variable.
pub fn display_needs_termux_fallback(display: &str, xwayland: bool, dri3: Option<bool>) -> bool {
    parse_display_number(display.trim()).is_some() && (xwayland || dri3 == Some(false))
}

/// Does `display` name Termux:X11's conventional local display `:0`?
fn is_termux_x11_default_display(display: &str) -> bool {
    parse_display_number(display.trim()) == Some(0)
}

/// Should Wine bypass `display` and use Termux:X11 instead?
///
/// Pure routing predicate shared by game, container and ad-hoc launches:
/// * a Wayland compositor/session is active (Wine's X11 route goes to
///   Termux:X11, not rootless Xwayland),
/// * `display` is served by Xwayland,
/// * the DRI3 probe reported DRI3 missing,
/// * or `display` is not Termux:X11's `:0` and a Termux:X11 client is
///   installed.
pub fn needs_termux_x11_routing(
    display: &str,
    wayland_active: bool,
    xwayland: bool,
    dri3: Option<bool>,
    termux_x11_installed: bool,
) -> bool {
    wayland_active
        || xwayland
        || dri3 == Some(false)
        || (termux_x11_installed && !is_termux_x11_default_display(display))
}

/// [`needs_termux_x11_routing`] honoring the explicit
/// `TDECK_NO_WAYLAND_FALLBACK=1` debug opt-out.
pub fn should_route_to_termux_x11(
    display: &str,
    wayland_active: bool,
    xwayland: bool,
    dri3: Option<bool>,
    termux_x11_installed: bool,
    fallback_disabled: bool,
) -> bool {
    !fallback_disabled
        && needs_termux_x11_routing(
            display,
            wayland_active,
            xwayland,
            dri3,
            termux_x11_installed,
        )
}

/// Is the automatic Xwayland -> Termux:X11 fallback disabled by environment?
pub fn fallback_disabled_from(lookup: &dyn Fn(&str) -> Option<String>) -> bool {
    lookup(NO_WAYLAND_FALLBACK_ENV).is_some_and(|value| value.trim() == "1")
}

/// [`fallback_disabled_from`] using the live process environment.
pub fn wayland_fallback_disabled() -> bool {
    fallback_disabled_from(&|key| std::env::var(key).ok())
}

/// Pure routing decision for a selected display.
pub fn should_fallback_to_termux_x11(
    display: &str,
    xwayland: bool,
    dri3: Option<bool>,
    fallback_disabled: bool,
) -> bool {
    !fallback_disabled && display_needs_termux_fallback(display, xwayland, dri3)
}

/// Conventional X11 socket paths for `display`.
fn x11_socket_candidates(runtime_dir: &Path, display: &str) -> Vec<PathBuf> {
    let prefix_tmp = prefix_dir().join("tmp");
    x11_socket_candidates_for_roots(&x11_roots(runtime_dir, &prefix_tmp), display)
}

/// Is a socket file present (live or stale) for `display`?
pub fn x11_display_occupied(runtime_dir: &Path, display: &str) -> bool {
    x11_socket_candidates(runtime_dir, display)
        .iter()
        .any(|socket| socket.symlink_metadata().is_ok() || socket_is_alive(socket))
}

/// First display (`:start`, `:start+1`, ...) with no socket file or listener.
pub fn find_free_x11_display(runtime_dir: &Path, start: u32) -> Option<String> {
    for number in start..=99 {
        let display = format!(":{number}");
        if !x11_display_occupied(runtime_dir, &display) {
            return Some(display);
        }
    }
    None
}

/// Pure preferred-display choice for a Termux:X11 launch.
///
/// `:0` wins when it is free or occupied by a usable non-Xwayland DRI3
/// display. When `:0` exists but cannot serve Wine (Xwayland / no DRI3), use the
/// caller-supplied next free display (starting at `:1`).
pub fn preferred_termux_x11_display_from(
    display_zero_occupied: bool,
    display_zero_usable: bool,
    next_free: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if !display_zero_occupied || display_zero_usable {
        Some(":0".to_string())
    } else {
        next_free()
    }
}

/// [`preferred_termux_x11_display`] with injectable display probes.
pub fn preferred_termux_x11_display_with(
    runtime_dir: &Path,
    xwayland: &dyn Fn(&str) -> bool,
    probe_dri3: &dyn Fn(&str) -> Option<bool>,
) -> Option<String> {
    let occupied = x11_display_occupied(runtime_dir, ":0");
    let usable = occupied && !xwayland(":0") && probe_dri3(":0") != Some(false);
    preferred_termux_x11_display_from(occupied, usable, || {
        find_free_x11_display(runtime_dir, 1)
    })
}

/// Choose the Termux:X11 display (`:0`, or the next free `:1+` when `:0` is
/// Xwayland / lacks DRI3).
pub fn preferred_termux_x11_display(runtime_dir: &Path) -> Option<String> {
    preferred_termux_x11_display_with(runtime_dir, &display_is_xwayland, &probe_display_dri3)
}

/// Bring the Termux:X11 activity to the foreground. Best effort: a desktop
/// session has no Android `am`, and that is fine.
pub fn focus_android_activity(log: &mut dyn FnMut(&str)) {
    focus_android_activity_for(X11Backend::TermuxX11, log);
}

/// Bring the selected client's Android activity to the foreground.
fn focus_android_activity_for(backend: X11Backend, log: &mut dyn FnMut(&str)) {
    let prefix = prefix_dir();
    let am = prefix.join("bin/am");
    if !am.is_file() {
        return;
    }

    if backend == X11Backend::TermuxX11Extra {
        if let Some(component) = extra_activity_component(&prefix) {
            log(&format!("focusing Termux:X11 Extra activity ({component})"));
            if start_android_activity(&am, &component, log) {
                return;
            }
            log("Termux:X11 Extra activity failed; falling back to Termux:X11");
        } else {
            log("Termux:X11 Extra package not found; focusing Termux:X11 activity");
        }
    }

    log("focusing Termux:X11 activity");
    let _ = start_android_activity(&am, X11_ACTIVITY, log);
}

/// Exact `am` arguments used to bring an Android activity forward.
fn android_activity_start_args(component: &str) -> [&str; 5] {
    ["start", "--user", "0", "-n", component]
}

fn start_android_activity(am: &Path, component: &str, log: &mut dyn FnMut(&str)) -> bool {
    let mut child = match Command::new(am)
        .args(android_activity_start_args(component))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            log(&format!("am start failed: {err}"));
            return false;
        }
    };

    // `am` can block indefinitely when the Android package is missing or the
    // activity manager is wedged. Bound the wait so a launch cannot hang.
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return true,
            Ok(Some(status)) => {
                log(&format!("am start returned {status}"));
                return false;
            }
            Ok(None) => {
                if start.elapsed() >= ANDROID_COMMAND_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    log(&format!(
                        "am start timed out after {}s",
                        ANDROID_COMMAND_TIMEOUT.as_secs()
                    ));
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                log(&format!("am start failed: {err}"));
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Run `command` bounded by `timeout`, returning its output only when it exits
/// in time.
///
/// stdout/stderr are piped and read after the child has exited. The Android
/// helper commands produce tiny output, so a full pipe cannot stall them before
/// the poll observes the exit; a timeout kills the child instead.
fn command_output_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_end(&mut stdout);
    }
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_end(&mut stderr);
    }
    Some(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// Exact `package/Activity` component for `termux-x11-extra`, when Android can
/// resolve it.
fn extra_activity_component(prefix: &Path) -> Option<String> {
    if let Some(component) = resolve_extra_activity(prefix) {
        return Some(component);
    }
    if extra_package_installed(prefix) {
        return Some(X11_EXTRA_ACTIVITY.to_string());
    }
    None
}

fn resolve_extra_activity(prefix: &Path) -> Option<String> {
    let cmd = prefix.join("bin/cmd");
    if !cmd.is_file() {
        return None;
    }
    let mut command = Command::new(cmd);
    command.args(["package", "resolve-activity", "--brief", X11_EXTRA_PACKAGE]);
    let output = command_output_with_timeout(command, ANDROID_COMMAND_TIMEOUT)?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.lines().rev().find_map(|line| {
        line.split_whitespace()
            .find(|token| {
                token
                    .strip_prefix(X11_EXTRA_PACKAGE)
                    .is_some_and(|rest| rest.starts_with('/'))
            })
            .map(str::to_string)
    })
}

fn extra_package_installed(prefix: &Path) -> bool {
    let pm = prefix.join("bin/pm");
    if !pm.is_file() {
        return false;
    }
    let mut command = Command::new(pm);
    command.args(["list", "packages", X11_EXTRA_PACKAGE]);
    let Some(output) = command_output_with_timeout(command, ANDROID_COMMAND_TIMEOUT) else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let expected = format!("package:{X11_EXTRA_PACKAGE}");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.trim() == expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionMode;
    use std::os::unix::net::UnixListener;

    #[test]
    fn activity_name_is_the_documented_one() {
        assert_eq!(X11_ACTIVITY, "com.termux.x11/.MainActivity");
        assert_eq!(X11_EXTRA_PACKAGE, "com.termux.x11.extra");
        assert_eq!(
            X11_EXTRA_ACTIVITY,
            "com.termux.x11.extra/com.termux.x11.MainActivity"
        );
    }

    #[test]
    fn android_activity_start_uses_user_zero_and_component() {
        assert_eq!(
            android_activity_start_args(X11_ACTIVITY),
            ["start", "--user", "0", "-n", "com.termux.x11/.MainActivity"]
        );
        assert_eq!(
            android_activity_start_args(X11_EXTRA_ACTIVITY),
            [
                "start",
                "--user",
                "0",
                "-n",
                "com.termux.x11.extra/com.termux.x11.MainActivity"
            ]
        );
    }

    #[test]
    fn backend_names_and_parsing_are_stable() {
        assert_eq!(
            X11Backend::ALL.map(X11Backend::as_str),
            ["auto", "termux-x11-extra", "termux-x11"]
        );
        assert_eq!("AUTO".parse(), Ok(X11Backend::Auto));
        assert_eq!("termux-x11-extra".parse(), Ok(X11Backend::TermuxX11Extra));
        assert_eq!("Termux-X11".parse(), Ok(X11Backend::TermuxX11));
        assert!("system".parse::<X11Backend>().is_err());
        assert_eq!(X11Backend::default(), X11Backend::Auto);
        assert_eq!(X11Backend::Auto.command(), None);
        assert_eq!(
            X11Backend::TermuxX11Extra.command(),
            Some("termux-x11-extra")
        );
        assert_eq!(X11Backend::TermuxX11.command(), Some("termux-x11"));
    }

    #[test]
    fn wait_timeout_is_bounded() {
        assert!(START_TIMEOUT.as_secs() >= 5);
        assert!(START_TIMEOUT.as_secs() <= 60);
    }

    #[test]
    fn x11_spawn_env_forces_prefix_tmp() {
        let tmp = Path::new("/data/data/com.termux/files/usr/tmp");
        let expected = tmp.to_string_lossy().to_string();
        for (key, value) in x11_temp_env(tmp) {
            assert!(matches!(key, "TMPDIR" | "TEMP" | "TMP"));
            assert_eq!(value, expected);
        }
    }

    #[test]
    fn terminal_display_defaults_to_zero_and_honors_the_session() {
        let tmp = tempfile::tempdir().unwrap();
        let mut session = SessionInfo {
            mode: SessionMode::Terminal,
            runtime_dir: tmp.path().to_path_buf(),
            wayland_socket: None,
            x11_socket: None,
            display: None,
        };
        assert_eq!(terminal_display(&session), ":0");
        session.display = Some(":4".to_string());
        assert_eq!(terminal_display(&session), ":4");
        session.display = Some("   ".to_string());
        assert_eq!(terminal_display(&session), ":0");
    }

    #[test]
    fn wayland_adopts_a_live_x11_display() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join(".X11-unix/X3");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let _listener = UnixListener::bind(&socket).unwrap();
        let session = SessionInfo {
            mode: SessionMode::Wayland,
            runtime_dir: tmp.path().to_path_buf(),
            wayland_socket: None,
            x11_socket: None,
            display: Some(":3".to_string()),
        };

        let guard = X11Session::ensure_wayland(&session, &mut |_| {}).unwrap();
        assert_eq!(guard.display(), ":3");
        assert!(!guard.owned());
    }

    #[test]
    fn stale_socket_file_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join(".X11-unix/X7");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        drop(listener);
        assert!(!socket_is_alive(&socket));
        assert!(remove_stale_socket(&socket));
        assert!(!socket.exists());
    }

    #[test]
    fn live_socket_is_never_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join(".X11-unix/X8");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let _listener = UnixListener::bind(&socket).unwrap();
        assert!(socket_is_alive(&socket));
        assert!(!remove_stale_socket(&socket));
        assert!(socket.exists());
    }

    #[test]
    fn command_output_is_bounded_by_timeout() {
        let sh = Path::new("/system/bin/sh");
        if !sh.is_file() {
            return;
        }
        let mut command = Command::new(sh);
        command.args(["-c", "sleep 5"]);
        let started = Instant::now();
        let output = command_output_with_timeout(command, Duration::from_millis(200));
        assert!(output.is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn command_output_returns_small_output() {
        let sh = Path::new("/system/bin/sh");
        if !sh.is_file() {
            return;
        }
        let mut command = Command::new(sh);
        command.args(["-c", "printf hello"]);
        let output = command_output_with_timeout(command, ANDROID_COMMAND_TIMEOUT).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"hello");
    }

    #[test]
    fn xdpyinfo_extensions_detect_dri3() {
        let with_dri3 = "\
name of display:    :0
number of extensions:    3
    BIG-REQUESTS
    DRI3
    MIT-SHM
default screen number:    0
";
        assert!(xdpyinfo_has_dri3(with_dri3));
        let extensions = parse_xdpyinfo_extensions(with_dri3);
        assert!(extensions.contains(&"DRI3".to_string()));
        assert!(extensions.contains(&"MIT-SHM".to_string()));

        let without = "\
number of extensions:    2
    BIG-REQUESTS
    XInputExtension
";
        assert!(!xdpyinfo_has_dri3(without));
        assert!(parse_xdpyinfo_extensions(without).contains(&"XInputExtension".to_string()));
    }

    #[test]
    fn cmdline_parsing_finds_xwayland_for_the_right_display() {
        let cmdline = b"/data/data/com.termux/files/usr/bin/Xwayland\0:0\0-rootless\0-ac\0";
        assert!(cmdline_is_xwayland(cmdline, ":0"));
        assert!(cmdline_is_xwayland(cmdline, ":0.0"));
        assert!(!cmdline_is_xwayland(cmdline, ":1"));
        assert!(!cmdline_is_xwayland(
            b"/usr/bin/Xwayland\0-listener\0",
            ":0"
        ));
        assert!(!cmdline_is_xwayland(b"/usr/bin/bash\0:0\0", ":0"));
    }

    #[test]
    fn fake_proc_tree_reports_xwayland_for_its_display() {
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path().join("proc");
        let pid_dir = proc_root.join("1234");
        std::fs::create_dir_all(&pid_dir).unwrap();
        std::fs::write(
            pid_dir.join("cmdline"),
            b"/usr/bin/Xwayland\0:0\0-rootless\0",
        )
        .unwrap();
        let other = proc_root.join("77");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("cmdline"), b"/usr/bin/termux-x11\0:1\0-ac\0").unwrap();

        assert!(display_is_xwayland_in(&proc_root, ":0"));
        assert!(!display_is_xwayland_in(&proc_root, ":1"));
        assert!(!display_is_xwayland_in(&proc_root, ":2"));
    }

    #[test]
    fn cmdline_termux_x11_matches_display_and_ignores_others() {
        let extra = b"/data/data/com.termux/files/usr/bin/termux-x11-extra\0:0\0-ac\0";
        assert!(cmdline_is_termux_x11(extra, ":0"));
        assert!(cmdline_is_termux_x11(extra, ":0.0"));
        assert!(!cmdline_is_termux_x11(extra, ":1"));
        let plain = b"/usr/bin/termux-x11\0:3\0-ac\0";
        assert!(cmdline_is_termux_x11(plain, ":3"));
        assert!(!cmdline_is_termux_x11(plain, ":0"));
        assert!(!cmdline_is_termux_x11(b"/usr/bin/wine\0:0\0", ":0"));
        assert!(!cmdline_is_termux_x11(
            b"/usr/bin/termux-x11\0-listener\0",
            ":0"
        ));
    }

    #[test]
    fn fake_proc_tree_reports_termux_x11_for_its_display() {
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path().join("proc");
        let pid_dir = proc_root.join("2210");
        std::fs::create_dir_all(&pid_dir).unwrap();
        std::fs::write(
            pid_dir.join("cmdline"),
            b"/usr/bin/termux-x11-extra\0:0\0-ac\0",
        )
        .unwrap();
        let other = proc_root.join("99");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("cmdline"), b"/usr/bin/termux-x11\0:1\0-ac\0").unwrap();
        let wine = proc_root.join("100");
        std::fs::create_dir_all(&wine).unwrap();
        std::fs::write(wine.join("cmdline"), b"/usr/bin/wine\0:0\0").unwrap();

        assert!(termux_x11_process_for_display_in(&proc_root, ":0"));
        assert!(termux_x11_process_for_display_in(&proc_root, ":1"));
        assert!(!termux_x11_process_for_display_in(&proc_root, ":2"));
        assert_eq!(termux_x11_process_ids_in(&proc_root, ":0"), vec![2210]);
    }

    #[test]
    fn display_alive_sees_live_socket_behind_stale_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run");
        let prefix_tmp = tmp.path().join("prefix-tmp");
        let roots = vec![runtime.clone(), prefix_tmp.clone()];

        let runtime_socket = runtime.join(".X11-unix/X0");
        std::fs::create_dir_all(runtime_socket.parent().unwrap()).unwrap();
        let stale = UnixListener::bind(&runtime_socket).unwrap();
        drop(stale);
        let live_socket = prefix_tmp.join(".X11-unix/X0");
        std::fs::create_dir_all(live_socket.parent().unwrap()).unwrap();
        let _live = UnixListener::bind(&live_socket).unwrap();

        assert!(x11_display_alive_for_roots(&roots, ":0"));
        assert_eq!(
            live_x11_socket_for_roots(&roots, ":0"),
            Some(live_socket.clone())
        );

        // A live display keeps every socket and lock untouched.
        let runtime_lock = runtime.join(".X0-lock");
        let prefix_lock = prefix_tmp.join(".X0-lock");
        std::fs::write(&runtime_lock, b"1234").unwrap();
        std::fs::write(&prefix_lock, b"1234").unwrap();
        let mut logs = Vec::new();
        assert!(!remove_stale_x11_artifacts_for_roots(
            &roots,
            ":0",
            &mut |line| logs.push(line.to_string())
        ));
        assert!(runtime_socket.exists());
        assert!(live_socket.exists());
        assert!(runtime_lock.exists());
        assert!(prefix_lock.exists());
        assert!(logs.is_empty());
    }

    #[test]
    fn stale_sockets_and_locks_are_removed_when_display_is_dead() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run");
        let prefix_tmp = tmp.path().join("prefix-tmp");
        let roots = vec![runtime.clone(), prefix_tmp.clone()];

        let runtime_socket = runtime.join(".X11-unix/X2");
        let prefix_socket = prefix_tmp.join(".X11-unix/X2");
        for socket in [&runtime_socket, &prefix_socket] {
            std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
            let listener = UnixListener::bind(socket).unwrap();
            drop(listener);
        }
        let runtime_lock = runtime.join(".X2-lock");
        let prefix_lock = prefix_tmp.join(".X2-lock");
        std::fs::write(&runtime_lock, b"4321").unwrap();
        std::fs::write(&prefix_lock, b"4321").unwrap();

        assert!(!x11_display_alive_for_roots(&roots, ":2"));
        let mut logs = Vec::new();
        assert!(remove_stale_x11_artifacts_for_roots(
            &roots,
            ":2",
            &mut |line| logs.push(line.to_string())
        ));
        assert!(!runtime_socket.exists());
        assert!(!prefix_socket.exists());
        assert!(!runtime_lock.exists());
        assert!(!prefix_lock.exists());
        assert!(logs
            .iter()
            .any(|line| line.starts_with("removing stale X11 socket")));
        assert!(logs
            .iter()
            .any(|line| line.starts_with("removing stale X11 lock")));
    }

    #[test]
    fn display_availability_prefers_live_socket_over_spawn() {
        assert_eq!(display_availability(true, false), DisplayAvailability::Live);
        assert_eq!(display_availability(true, true), DisplayAvailability::Live);
        assert_eq!(
            display_availability(false, true),
            DisplayAvailability::Starting
        );
        assert_eq!(
            display_availability(false, false),
            DisplayAvailability::Absent
        );
    }

    #[test]
    fn environ_display_matching_handles_exact_and_screen_values() {
        assert!(environ_uses_display(b"PATH=/bin\0DISPLAY=:0\0", ":0"));
        assert!(environ_uses_display(b"DISPLAY=:0.0\0", ":0"));
        assert!(environ_uses_display(b"DISPLAY=:0.0\0", ":0.0"));
        assert!(!environ_uses_display(b"DISPLAY=:1\0", ":0"));
        assert!(!environ_uses_display(b"DISPLAY=:10\0", ":0"));
        assert!(!environ_uses_display(b"FOO_DISPLAY=:0\0", ":0"));
        assert!(!environ_uses_display(b"PATH=/bin\0", ":0"));
        assert!(!environ_uses_display(b"DISPLAY=\xff\xfe\0", ":0"));
    }

    #[test]
    fn fake_proc_environ_detects_display_use_and_skips_zombies() {
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path().join("proc");

        let make = |pid: &str, environ: Option<&[u8]>, stat: Option<&str>| {
            let dir = proc_root.join(pid);
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(environ) = environ {
                std::fs::write(dir.join("environ"), environ).unwrap();
            }
            if let Some(stat) = stat {
                std::fs::write(dir.join("stat"), stat).unwrap();
            }
        };

        // Excluded pid alone does not count.
        make("100", Some(b"DISPLAY=:0\0"), Some("100 (tdeck) S 1"));
        assert!(!display_in_use_by_other_processes_in(&proc_root, ":0", 100));
        assert!(should_stop_owned_server(":0", &proc_root, 100));

        // A screen-qualified display on another pid counts.
        make("200", Some(b"DISPLAY=:0.0\0"), Some("200 (explorer.exe) S 1"));
        assert!(display_in_use_by_other_processes_in(&proc_root, ":0", 100));
        assert!(!should_stop_owned_server(":0", &proc_root, 100));

        // Wrong display and unreadable environ are ignored.
        make("300", Some(b"DISPLAY=:1\0"), Some("300 (wine) S 1"));
        make("400", None, Some("400 (wine) S 1"));
        assert!(!display_in_use_by_other_processes_in(&proc_root, ":5", 100));

        // Zombies hold stale environ values but do not count.
        let zombie_root = tmp.path().join("zombie-proc");
        let zombie = zombie_root.join("500");
        std::fs::create_dir_all(&zombie).unwrap();
        std::fs::write(zombie.join("environ"), b"DISPLAY=:0\0").unwrap();
        std::fs::write(zombie.join("stat"), b"500 (explorer.exe) Z 1 1").unwrap();
        assert!(!display_in_use_by_other_processes_in(
            &zombie_root,
            ":0",
            100
        ));
        assert!(should_stop_owned_server(":0", &zombie_root, 100));
    }

    #[test]
    fn cmdline_is_tdeck_recognizes_launcher_and_tui() {
        assert!(cmdline_is_tdeck(b"/data/bin/tdeck\0--gui-worker\0"));
        assert!(cmdline_is_tdeck(b"/usr/bin/tdeck-tui\0"));
        assert!(!cmdline_is_tdeck(b"/usr/bin/tdeck_core-abc\0"));
        assert!(!cmdline_is_tdeck(b"/usr/bin/cargo\0tdeck\0"));
        assert!(!cmdline_is_tdeck(b""));
    }

    #[test]
    fn fake_proc_tdeck_process_keeps_display_alive_without_display_env() {
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path().join("proc");
        let make = |root: &Path, pid: &str, cmdline: Option<&[u8]>, stat: Option<&str>| {
            let dir = root.join(pid);
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(cmdline) = cmdline {
                std::fs::write(dir.join("cmdline"), cmdline).unwrap();
            }
            if let Some(stat) = stat {
                std::fs::write(dir.join("stat"), stat).unwrap();
            }
        };

        // Only the current pid: the owned server may be stopped.
        make(&proc_root, "100", Some(b"/usr/bin/tdeck\0"), None);
        assert!(!other_tdeck_processes_in(&proc_root, 100));
        assert!(!display_in_use_by_other_processes_in(&proc_root, ":0", 100));
        assert!(should_stop_owned_server(":0", &proc_root, 100));

        // Another tdeck process waiting to take over keeps the server alive
        // even though it has no DISPLAY in its environment yet.
        make(&proc_root, "200", Some(b"/usr/bin/tdeck\0"), Some("200 (tdeck) S 1"));
        assert!(other_tdeck_processes_in(&proc_root, 100));
        assert!(display_in_use_by_other_processes_in(&proc_root, ":0", 100));
        assert!(!should_stop_owned_server(":0", &proc_root, 100));

        // TUI process also counts; a zombie does not.
        let tui_root = tmp.path().join("tui-proc");
        make(&tui_root, "300", Some(b"/usr/bin/tdeck-tui\0"), None);
        assert!(other_tdeck_processes_in(&tui_root, 100));
        let zombie_root = tmp.path().join("zombie-tdeck-proc");
        make(
            &zombie_root,
            "400",
            Some(b"/usr/bin/tdeck\0"),
            Some("400 (tdeck) Z 1 1"),
        );
        assert!(!other_tdeck_processes_in(&zombie_root, 100));
        assert!(should_stop_owned_server(":0", &zombie_root, 100));
    }

    #[test]
    fn stop_keeps_owned_server_alive_while_other_clients_use_display() {
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path().join("proc");
        let other = proc_root.join("4242");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("environ"), b"FOO=1\0DISPLAY=:0\0").unwrap();

        let sh = Path::new("/system/bin/sh");
        if !sh.is_file() {
            return;
        }
        let child = Command::new(sh)
            .args(["-c", "exec sleep 5"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let mut session = X11Session {
            child: Some(child),
            display: ":0".to_string(),
            label: "termux-x11-extra",
        };
        let mut logs = Vec::new();
        session.terminate_in(&proc_root, &mut |line| logs.push(line.to_string()));
        assert_eq!(
            logs,
            vec!["keeping termux-x11-extra on :0 alive: other clients are still using it"]
        );
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        assert!(alive, "owned server child must not be killed");
        let _ = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        drop(session);
    }

    #[test]
    fn probe_uses_xdpyinfo_when_available_and_proc_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let proc_root = tmp.path().join("proc");
        std::fs::create_dir_all(&proc_root).unwrap();
        let shell = Path::new("/system/bin/sh");
        if !shell.is_file() {
            return;
        }

        // Fake xdpyinfo reporting a DRI3-less display.
        let script = tmp.path().join("xdpyinfo");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf 'number of extensions: 1\\n    BIG-REQUESTS\\n'\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();

        assert_eq!(
            probe_display_dri3_with(":5", Some(&script), &proc_root, DRI3_PROBE_TIMEOUT),
            Some(false)
        );

        // Without xdpyinfo, an Xwayland cmdline marks the display DRI3-less.
        let pid = proc_root.join("4321");
        std::fs::create_dir_all(&pid).unwrap();
        std::fs::write(pid.join("cmdline"), b"Xwayland\0:7\0-rootless\0").unwrap();
        assert_eq!(
            probe_display_dri3_with(":7", None, &proc_root, DRI3_PROBE_TIMEOUT),
            Some(false)
        );
        assert_eq!(
            probe_display_dri3_with(":8", None, &proc_root, DRI3_PROBE_TIMEOUT),
            None
        );
    }

    #[test]
    fn fallback_decision_honors_opt_out_and_unknown_probe() {
        assert!(!fallback_disabled_from(&|_| None));
        assert!(!fallback_disabled_from(&|key| {
            (key == NO_WAYLAND_FALLBACK_ENV).then(|| "0".to_string())
        }));
        assert!(fallback_disabled_from(&|key| {
            (key == NO_WAYLAND_FALLBACK_ENV).then(|| "1".to_string())
        }));

        assert!(should_fallback_to_termux_x11(":0", true, Some(false), false));
        assert!(!should_fallback_to_termux_x11(":0", true, Some(false), true));
        assert!(should_fallback_to_termux_x11(":0", false, Some(false), false));
        assert!(!should_fallback_to_termux_x11(":0", false, Some(true), false));
        assert!(!should_fallback_to_termux_x11(":0", false, None, false));
        assert!(!should_fallback_to_termux_x11(":0", false, None, true));
    }

    #[test]
    fn routing_predicate_covers_wayland_xwayland_dri3_and_nonzero_display() {
        // Wayland session/env: always route to Termux:X11.
        assert!(needs_termux_x11_routing(":2", true, false, Some(true), true));
        assert!(needs_termux_x11_routing(":0", true, false, None, true));
        // Xwayland or missing DRI3: route even on `:0`.
        assert!(needs_termux_x11_routing(":2", false, true, Some(false), true));
        assert!(needs_termux_x11_routing(":0", false, false, Some(false), true));
        // Non-`:0` display with a Termux:X11 client installed routes to `:0`.
        assert!(needs_termux_x11_routing(":2", false, false, Some(true), true));
        // `:0` that is not Xwayland and has no bad probe stays put.
        assert!(!needs_termux_x11_routing(":0", false, false, Some(true), true));
        assert!(!needs_termux_x11_routing(":0", false, false, None, true));
        // Without a client, a healthy-looking non-`:0` display is not forced.
        assert!(!needs_termux_x11_routing(":2", false, false, Some(true), false));

        // Opt-out is only honored when fallback is disabled.
        assert!(should_route_to_termux_x11(
            ":2",
            false,
            true,
            Some(false),
            true,
            false
        ));
        assert!(!should_route_to_termux_x11(
            ":2",
            false,
            true,
            Some(false),
            true,
            true
        ));
        assert!(!should_route_to_termux_x11(
            ":0",
            false,
            false,
            Some(true),
            true,
            false
        ));
    }

    #[test]
    fn preferred_termux_x11_display_prefers_zero_then_free_alternate() {
        // `:0` free -> start there.
        assert_eq!(
            preferred_termux_x11_display_from(false, false, || Some(":1".to_string())),
            Some(":0".to_string())
        );
        // `:0` live and usable (non-Xwayland, DRI3) -> adopt it.
        assert_eq!(
            preferred_termux_x11_display_from(true, true, || Some(":1".to_string())),
            Some(":0".to_string())
        );
        // `:0` Xwayland/no-DRI3 -> next free display starting at `:1`.
        assert_eq!(
            preferred_termux_x11_display_from(true, false, || Some(":1".to_string())),
            Some(":1".to_string())
        );
        assert_eq!(
            preferred_termux_x11_display_from(true, false, || None),
            None
        );
    }

    #[test]
    fn preferred_display_with_probes_handles_xwayland_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let socket_dir = tmp.path().join(".X11-unix");
        std::fs::create_dir_all(&socket_dir).unwrap();
        let _zero = UnixListener::bind(socket_dir.join("X0")).unwrap();

        // Live non-Xwayland `:0` is adopted.
        assert_eq!(
            preferred_termux_x11_display_with(tmp.path(), &|_| false, &|_| Some(true)),
            Some(":0".to_string())
        );
        // `:0` is Xwayland -> next free `:1`.
        assert_eq!(
            preferred_termux_x11_display_with(tmp.path(), &|_| true, &|_| Some(false)),
            Some(":1".to_string())
        );
        // `:0` lacks DRI3 -> next free `:1`.
        assert_eq!(
            preferred_termux_x11_display_with(tmp.path(), &|_| false, &|_| Some(false)),
            Some(":1".to_string())
        );

        // With `:1` also occupied, the next free display is `:2`.
        let _one = UnixListener::bind(socket_dir.join("X1")).unwrap();
        assert_eq!(
            preferred_termux_x11_display_with(tmp.path(), &|_| true, &|_| None),
            Some(":2".to_string())
        );
    }

    #[test]
    fn dri3_warning_names_the_problem_and_the_opt_out() {
        let warning = dri3_warning_for(":0", true);
        assert!(warning.contains("display :0 is Xwayland without DRI3"));
        assert!(warning.contains("Vulkan/DXVK presentation may fail"));
        assert!(warning.contains("Termux:X11"));
        assert!(warning.contains("TDECK_NO_WAYLAND_FALLBACK=1"));

        let other = dri3_warning_for(":2", false);
        assert!(other.contains("display :2 has no DRI3"));
        assert!(!other.contains("Xwayland"));
    }

    #[test]
    fn free_display_skips_live_and_stale_sockets() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(find_free_x11_display(tmp.path(), 1).as_deref(), Some(":1"));

        let socket_dir = tmp.path().join(".X11-unix");
        std::fs::create_dir_all(&socket_dir).unwrap();
        let _live = UnixListener::bind(socket_dir.join("X1")).unwrap();
        // A stale socket file also reserves the display number.
        std::fs::write(socket_dir.join("X2"), b"").unwrap();
        assert_eq!(find_free_x11_display(tmp.path(), 1).as_deref(), Some(":3"));
    }
}
