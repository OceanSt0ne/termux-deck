//! Detection of the graphical session TermuxDeck was started from.
//!
//! Termux has no login session and often no `$XDG_RUNTIME_DIR`, so we look for
//! live UNIX sockets instead of trusting environment variables alone:
//!
//! * Wayland: `$WAYLAND_DISPLAY` (absolute or relative to the runtime dir).
//! * X11: `$DISPLAY=:N` -> `$XDG_RUNTIME_DIR/.X11-unix/XN`, `$PREFIX/tmp/...`,
//!   `/tmp/.X11-unix/XN`; without `$DISPLAY` any live socket in
//!   `$XDG_RUNTIME_DIR/.X11-unix` is adopted.
//!
//! A stale socket file that nobody listens on does not count. If nothing is
//! alive the launcher is in [`SessionMode::Terminal`]: no live display, TUI
//! only on startup. Desktop, tool and game launches auto-start Termux:X11 when
//! none is running.

use std::fmt;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::paths::{prefix_dir, runtime_dir};

/// Frontend / launch strategy selected from the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMode {
    /// No live display; the TUI starts here. Desktop, tool and game launches
    /// auto-start Termux:X11.
    Terminal,
    /// A live Wayland compositor (mangowm, sway, ...): native GUI, game as a
    /// normal compositor-managed window.
    Wayland,
    /// A live X11 server (termux-x11 or Xwayland): native GUI, game as a
    /// normal window.
    X11,
}

impl SessionMode {
    pub fn is_graphical(self) -> bool {
        !matches!(self, Self::Terminal)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Wayland => "wayland",
            Self::X11 => "x11",
        }
    }
}

impl fmt::Display for SessionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Full result of detection, including the socket that proved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub mode: SessionMode,
    pub runtime_dir: PathBuf,
    pub wayland_socket: Option<PathBuf>,
    pub x11_socket: Option<PathBuf>,
    pub display: Option<String>,
}

/// Detect the current session. `$TERMUX_DECK_SESSION` can override the result
/// with `wayland`, `x11`, `terminal` or `tui` (handy for troubleshooting).
pub fn detect() -> SessionInfo {
    let overridden = std::env::var("TERMUX_DECK_SESSION").ok();
    detect_with(
        &runtime_dir(),
        &|key| std::env::var(key).ok(),
        overridden.as_deref(),
    )
}

/// Testable detection core.
pub fn detect_with(
    runtime: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    force: Option<&str>,
) -> SessionInfo {
    let mut info = SessionInfo {
        mode: SessionMode::Terminal,
        runtime_dir: runtime.to_path_buf(),
        wayland_socket: None,
        x11_socket: None,
        display: env("DISPLAY").filter(|v| !v.is_empty()),
    };

    if let Some(force) = force {
        match force.to_ascii_lowercase().as_str() {
            "wayland" => {
                info.mode = SessionMode::Wayland;
                if let Some(name) = env("WAYLAND_DISPLAY").filter(|v| !v.is_empty()) {
                    info.wayland_socket = Some(wayland_socket_path(runtime, &name));
                }
                return info;
            }
            "x11" => {
                info.mode = SessionMode::X11;
                if let Some(display) = &info.display {
                    info.x11_socket = x11_socket_path(runtime, display);
                }
                return info;
            }
            "terminal" | "tui" => {
                info.mode = SessionMode::Terminal;
                return info;
            }
            _ => {}
        }
    }

    if let Some(name) = env("WAYLAND_DISPLAY").filter(|v| !v.is_empty()) {
        let socket = wayland_socket_path(runtime, &name);
        if socket_is_alive(&socket) {
            info.mode = SessionMode::Wayland;
            info.wayland_socket = Some(socket);
            return info;
        }
    }

    if let Some(display) = &info.display {
        if let Some(socket) = x11_socket_path(runtime, display) {
            if socket_is_alive(&socket) {
                info.mode = SessionMode::X11;
                info.x11_socket = Some(socket);
                return info;
            }
        }
    }

    // An already-running termux-x11 is usable even when `$DISPLAY` is unset.
    // Adopt the lowest-numbered live socket in the runtime directory.
    if let Ok(entries) = std::fs::read_dir(runtime.join(".X11-unix")) {
        let mut sockets: Vec<(u32, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let name = path.file_name()?.to_str()?;
                let number = name.strip_prefix('X')?.parse().ok()?;
                Some((number, path))
            })
            .collect();
        sockets.sort_by_key(|(number, _)| *number);
        for (number, socket) in sockets {
            if socket_is_alive(&socket) {
                info.mode = SessionMode::X11;
                info.display = Some(format!(":{number}"));
                info.x11_socket = Some(socket);
                return info;
            }
        }
    }

    info
}

/// Resolve `$WAYLAND_DISPLAY` to a filesystem path.
pub fn wayland_socket_path(runtime: &Path, name: &str) -> PathBuf {
    let path = PathBuf::from(name);
    if path.is_absolute() {
        path
    } else {
        runtime.join(name)
    }
}

/// Parse the local display number from `:N` or `:N.S`.
pub fn parse_display_number(display: &str) -> Option<u32> {
    let local = display.strip_prefix(':')?;
    let number = local.split('.').next()?;
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

/// Find the X11 socket for a display, preferring the runtime directory.
///
/// A live candidate wins over a stale file left in an earlier location, so a
/// stale runtime socket cannot hide a live server in `$PREFIX/tmp`.
pub fn x11_socket_path(runtime: &Path, display: &str) -> Option<PathBuf> {
    let number = parse_display_number(display.trim())?;
    let name = format!("X{number}");
    let candidates = [
        runtime.join(".X11-unix").join(&name),
        prefix_dir().join("tmp/.X11-unix").join(&name),
        PathBuf::from("/tmp/.X11-unix").join(&name),
    ];
    if let Some(live) = candidates.iter().find(|candidate| socket_is_alive(candidate)) {
        return Some(live.clone());
    }
    for candidate in candidates {
        if candidate.exists() {
            return Some(candidate);
        }
    }
    // The socket may not exist yet (termux-x11 still starting); return the
    // conventional runtime location so callers can wait for it.
    Some(runtime.join(".X11-unix").join(&name))
}

/// Is something actually listening on this UNIX socket?
pub fn socket_is_alive(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    match UnixStream::connect(path) {
        Ok(stream) => {
            let _ = stream.shutdown(Shutdown::Both);
            true
        }
        Err(_) => false,
    }
}

/// Block until a socket is connectable or the timeout expires.
pub fn wait_for_socket(path: &Path, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if socket_is_alive(path) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    socket_is_alive(path)
}

/// Is a termux-x11 server for `display` already running?
///
/// Every conventional socket location is checked so a stale first candidate
/// cannot hide a live server in `$PREFIX/tmp/.X11-unix` or `/tmp`.
pub fn termux_x11_alive(runtime: &Path, display: &str) -> bool {
    let Some(number) = parse_display_number(display.trim()) else {
        return false;
    };
    let name = format!("X{number}");
    [
        runtime.join(".X11-unix").join(&name),
        prefix_dir().join("tmp/.X11-unix").join(&name),
        PathBuf::from("/tmp/.X11-unix").join(&name),
    ]
    .iter()
    .any(|socket| socket_is_alive(socket))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    fn listener_at(path: &Path) -> UnixListener {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        UnixListener::bind(path).unwrap()
    }

    #[test]
    fn no_display_is_terminal() {
        let tmp = tempfile::tempdir().unwrap();
        let info = detect_with(tmp.path(), &env_map(&[]), None);
        assert_eq!(info.mode, SessionMode::Terminal);
        assert!(!info.mode.is_graphical());
        assert!(info.display.is_none());
        assert!(info.x11_socket.is_none());
    }

    #[test]
    fn live_wayland_socket_is_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = listener_at(&tmp.path().join("wayland-1"));
        let info = detect_with(
            tmp.path(),
            &env_map(&[("WAYLAND_DISPLAY", "wayland-1")]),
            None,
        );
        assert_eq!(info.mode, SessionMode::Wayland);
        assert_eq!(info.wayland_socket, Some(tmp.path().join("wayland-1")));
        assert!(info.mode.is_graphical());
        drop(listener);
    }

    #[test]
    fn absolute_wayland_display_is_supported() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("custom-sock");
        let listener = listener_at(&socket);
        let display = socket.to_string_lossy().to_string();
        let info = detect_with(tmp.path(), &env_map(&[("WAYLAND_DISPLAY", &display)]), None);
        assert_eq!(info.mode, SessionMode::Wayland);
        assert_eq!(info.wayland_socket, Some(socket));
        drop(listener);
    }

    #[test]
    fn stale_wayland_socket_is_not_enough() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("wayland-9");
        let listener = listener_at(&socket);
        drop(listener); // socket file remains, nobody listens
        assert!(socket.exists());
        let info = detect_with(
            tmp.path(),
            &env_map(&[("WAYLAND_DISPLAY", "wayland-9")]),
            None,
        );
        assert_eq!(info.mode, SessionMode::Terminal);
    }

    #[test]
    fn live_x11_socket_is_adopted_without_display() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = listener_at(&tmp.path().join(".X11-unix/X3"));
        let info = detect_with(tmp.path(), &env_map(&[]), None);
        assert_eq!(info.mode, SessionMode::X11);
        assert_eq!(info.display.as_deref(), Some(":3"));
        assert_eq!(info.x11_socket, Some(tmp.path().join(".X11-unix/X3")));
        drop(listener);
    }

    #[test]
    fn stale_x11_socket_without_display_is_terminal() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join(".X11-unix/X3");
        let listener = listener_at(&socket);
        drop(listener); // socket file remains, nobody listens
        let info = detect_with(tmp.path(), &env_map(&[]), None);
        assert_eq!(info.mode, SessionMode::Terminal);
        assert!(info.x11_socket.is_none());
    }

    #[test]
    fn live_x11_socket_is_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = listener_at(&tmp.path().join(".X11-unix/X7"));
        let info = detect_with(
            tmp.path(),
            &env_map(&[("DISPLAY", ":7"), ("WAYLAND_DISPLAY", "missing")]),
            None,
        );
        assert_eq!(info.mode, SessionMode::X11);
        assert_eq!(info.x11_socket, Some(tmp.path().join(".X11-unix/X7")));
        drop(listener);
    }

    #[test]
    fn a_display_with_screen_suffix_uses_the_display_number() {
        assert_eq!(parse_display_number(":0"), Some(0));
        assert_eq!(parse_display_number(":0.0"), Some(0));
        assert_eq!(parse_display_number(":12.1"), Some(12));
        assert_eq!(parse_display_number("localhost:10.0"), None);
        assert_eq!(parse_display_number(""), None);
    }

    #[test]
    fn wayland_wins_over_x11() {
        let tmp = tempfile::tempdir().unwrap();
        let wl = listener_at(&tmp.path().join("wayland-0"));
        let x11 = listener_at(&tmp.path().join(".X11-unix/X0"));
        let info = detect_with(
            tmp.path(),
            &env_map(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")]),
            None,
        );
        assert_eq!(info.mode, SessionMode::Wayland);
        drop((wl, x11));
    }

    #[test]
    fn force_override_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let info = detect_with(tmp.path(), &env_map(&[]), Some("x11"));
        assert_eq!(info.mode, SessionMode::X11);
        let info = detect_with(tmp.path(), &env_map(&[]), Some("terminal"));
        assert_eq!(info.mode, SessionMode::Terminal);
    }

    #[test]
    fn wait_for_socket_sees_a_late_listener() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("late");
        assert!(!wait_for_socket(&path, Duration::from_millis(150)));
        let _listener = listener_at(&path);
        assert!(wait_for_socket(&path, Duration::from_millis(100)));
    }
}
