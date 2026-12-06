//! termux-x11 lifecycle for the headless (`HeadlessTermux`) launch mode.
//!
//! In a plain Termux session there is no display server. Before launching a
//! game TermuxDeck starts `termux-x11 :0 -ac`, waits for its UNIX socket,
//! focuses the Android activity, and after the game exits it stops only the
//! server it started itself.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::paths::prefix_dir;
use crate::session::{termux_x11_alive, wait_for_socket, x11_socket_path};

/// How long to wait for a freshly spawned termux-x11 socket.
pub const START_TIMEOUT: Duration = Duration::from_secs(15);

/// Android activity that shows the X11 canvas.
pub const X11_ACTIVITY: &str = "com.termux.x11/com.termux.x11.MainActivity";

/// Guard that owns the termux-x11 process if TermuxDeck started it.
#[derive(Debug)]
pub struct X11Session {
    child: Option<Child>,
    display: String,
}

impl X11Session {
    /// Ensure a termux-x11 server is alive for `display`.
    ///
    /// If one is already running it is adopted (never stopped on drop).
    pub fn ensure(
        runtime_dir: &std::path::Path,
        display: &str,
        log: &mut dyn FnMut(&str),
    ) -> Result<Self> {
        if termux_x11_alive(runtime_dir, display) {
            log(&format!("termux-x11 {display} already running"));
            return Ok(Self {
                child: None,
                display: display.to_string(),
            });
        }

        let socket = x11_socket_path(runtime_dir, display)
            .ok_or_else(|| Error::Launch(format!("invalid X11 display '{display}'")))?;
        log(&format!("starting termux-x11 {display} -ac"));

        let mut command = Command::new("termux-x11");
        command
            .arg(display)
            .arg("-ac")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // termux-x11 needs the Termux prefix and runtime dir; inherit the host
        // environment here (the clean environment is only for Wine).
        let mut child = command.spawn().map_err(|e| {
            Error::Launch(format!(
                "cannot start termux-x11: {e} (install with: pkg install termux-x11-nightly)"
            ))
        })?;

        if !wait_for_socket(&socket, START_TIMEOUT) {
            let status = child.try_wait().ok().flatten();
            let _ = child.kill();
            let _ = child.wait();
            let hint = match status {
                Some(status) => format!(", process exited with {status}"),
                None => String::new(),
            };
            return Err(Error::Launch(format!(
                "termux-x11 did not create {} within {}s{hint}",
                socket.display(),
                START_TIMEOUT.as_secs()
            )));
        }

        log(&format!("termux-x11 socket ready: {}", socket.display()));
        focus_android_activity(log);

        Ok(Self {
            child: Some(child),
            display: display.to_string(),
        })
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
        if let Some(mut child) = self.child.take() {
            log("stopping termux-x11");
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for X11Session {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Bring the Termux:X11 activity to the foreground. Best effort: a desktop
/// session has no Android `am`, and that is fine.
pub fn focus_android_activity(log: &mut dyn FnMut(&str)) {
    if !prefix_dir().join("bin/am").is_file() {
        return;
    }
    log("focusing Termux:X11 activity");
    match Command::new("am")
        .args(["start", "-n", X11_ACTIVITY])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) if status.success() => {}
        Ok(status) => log(&format!("am start returned {status}")),
        Err(err) => log(&format!("am start failed: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_name_is_the_documented_one() {
        assert_eq!(
            X11_ACTIVITY,
            "com.termux.x11/com.termux.x11.MainActivity"
        );
    }

    #[test]
    fn wait_timeout_is_bounded() {
        assert!(START_TIMEOUT.as_secs() >= 5);
        assert!(START_TIMEOUT.as_secs() <= 60);
    }
}
