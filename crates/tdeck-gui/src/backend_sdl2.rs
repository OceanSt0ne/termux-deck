//! SDL2 window + OpenGL ES backend for the imgui frontend.
//!
//! SDL2 picks Wayland or X11 itself. We request an OpenGL ES 2.0 context so
//! the same code works on Mesa KGSL / Turnip and through Xwayland.
//!
//! On Wayland compositors such as mangowm the Xwayland `libX11` path can hit
//! `_XIOError` (`X connection to :1 broken`) inside C during GL context
//! creation, killing the process before Rust can retry. The native Wayland
//! EGL path can also fail on Adreno KGSL (`failed to get dmabuf fd` / SELinux
//! `kcmp`). Under `$WAYLAND_DISPLAY` we therefore stay on native Wayland for
//! every attempt, starting with software GL (`LIBGL_ALWAYS_SOFTWARE=1`) and
//! retrying with zink / plain Wayland before giving up and letting the CLI
//! fall back to the TUI. Outside Wayland we force X11 with the same GL
//! fallbacks.

use std::ffi::OsString;
use std::fmt::Display;
use std::time::Duration;

use glow::HasContext;
use imgui::{ConfigFlags, Context};
use imgui_sdl2_support::SdlPlatform;
use sdl2::event::{Event, WindowEvent};
use sdl2::video::{GLProfile, SwapInterval};
use tdeck_core::DeckPaths;

use crate::{ui, GuiError, GuiState, Result};

/// Environment variables owned by the GUI retry planner. Every attempt resets
/// these to their original process values before applying its own overrides.
const MANAGED_ENV: [&str; 3] = [
    "SDL_VIDEODRIVER",
    "MESA_LOADER_DRIVER_OVERRIDE",
    "LIBGL_ALWAYS_SOFTWARE",
];

/// Build the ordered list of environment overrides to try.
///
/// `wayland` is whether `$WAYLAND_DISPLAY` is set and non-empty. Under
/// Wayland every attempt sets `SDL_VIDEODRIVER=wayland` — never X11, because
/// Xwayland's `libX11` can terminate the process with `_XIOError`. The primary
/// attempt also sets `LIBGL_ALWAYS_SOFTWARE=1` to avoid the Adreno KGSL dmabuf
/// path while keeping the window native. Attempts: wayland + software →
/// wayland + zink → plain wayland.
///
/// Without Wayland every attempt sets `SDL_VIDEODRIVER=x11` (even when
/// `$DISPLAY` is absent, so SDL fails cleanly and the CLI falls back to the
/// TUI). Attempt order: X11 default → X11 + zink → X11 + software.
pub(crate) fn gui_env_attempts(wayland: bool, _display: bool) -> Vec<Vec<(String, String)>> {
    let with = |base: &[(&str, &str)], extra: &[(&str, &str)]| -> Vec<(String, String)> {
        base.iter()
            .chain(extra.iter())
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    };

    if wayland {
        let base = [("SDL_VIDEODRIVER", "wayland")];
        vec![
            with(&base, &[("LIBGL_ALWAYS_SOFTWARE", "1")]),
            with(&base, &[("MESA_LOADER_DRIVER_OVERRIDE", "zink")]),
            with(&base, &[]),
        ]
    } else {
        let base = [("SDL_VIDEODRIVER", "x11")];
        vec![
            with(&base, &[]),
            with(&base, &[("MESA_LOADER_DRIVER_OVERRIDE", "zink")]),
            with(&base, &[("LIBGL_ALWAYS_SOFTWARE", "1")]),
        ]
    }
}

fn env_nonempty(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|value| !value.is_empty())
}

fn apply_env(restore: &EnvRestore, vars: &[(String, String)]) {
    restore.restore_original();
    for (key, value) in vars {
        std::env::set_var(key, value);
    }
}

fn attempt_label(index: usize, vars: &[(String, String)]) -> String {
    let mut parts = Vec::new();
    if let Some((_, value)) = vars.iter().find(|(key, _)| key == "SDL_VIDEODRIVER") {
        parts.push(format!("SDL_VIDEODRIVER={value}"));
    }
    if let Some((_, value)) = vars
        .iter()
        .find(|(key, _)| key == "MESA_LOADER_DRIVER_OVERRIDE")
    {
        parts.push(format!("MESA_LOADER_DRIVER_OVERRIDE={value}"));
    }
    if let Some((_, value)) = vars.iter().find(|(key, _)| key == "LIBGL_ALWAYS_SOFTWARE") {
        parts.push(format!("LIBGL_ALWAYS_SOFTWARE={value}"));
    }
    if parts.is_empty() {
        format!("attempt {} default", index + 1)
    } else {
        format!("attempt {} {}", index + 1, parts.join(", "))
    }
}

/// Restores the managed environment variables when dropped, so the process
/// environment is not left pointing at a failed attempt's override.
struct EnvRestore {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvRestore {
    fn capture() -> Self {
        let saved = MANAGED_ENV
            .iter()
            .map(|&key| (key, std::env::var_os(key)))
            .collect();
        Self { saved }
    }

    fn restore_original(&self) {
        for (key, original) in &self.saved {
            match original {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        self.restore_original();
    }
}

struct AttemptError {
    message: String,
    retryable: bool,
}

impl AttemptError {
    fn init(message: impl Display) -> Self {
        Self {
            message: message.to_string(),
            retryable: true,
        }
    }

    fn runtime(message: impl Display) -> Self {
        Self {
            message: message.to_string(),
            retryable: false,
        }
    }
}

pub fn run(paths: DeckPaths) -> Result<()> {
    let mut state = GuiState::new(paths)?;

    let wayland = env_nonempty("WAYLAND_DISPLAY");
    let display = env_nonempty("DISPLAY");
    let attempts = gui_env_attempts(wayland, display);
    let restore = EnvRestore::capture();
    let mut failures = Vec::new();

    for (index, vars) in attempts.iter().enumerate() {
        let label = attempt_label(index, vars);
        apply_env(&restore, vars);
        eprintln!("tdeck: GUI {label}");
        match run_once(&mut state) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let retryable = err.retryable;
                eprintln!("tdeck: GUI {label} failed: {}", err.message);
                failures.push(format!("{label}: {}", err.message));
                if !retryable {
                    break;
                }
            }
        }
    }

    let summary = if failures.is_empty() {
        "no GUI attempt was made".to_string()
    } else {
        failures.join("; ")
    };
    Err(GuiError::Backend(format!(
        "all SDL2 GUI attempts failed: {summary}"
    )))
}

/// Run one complete SDL2 init + event-loop lifetime with the current
/// environment. Everything SDL-related is local so a retry starts from a fresh
/// SDL/video/window/GL context.
fn run_once(state: &mut GuiState) -> std::result::Result<(), AttemptError> {
    let sdl = sdl2::init().map_err(|e| AttemptError::init(format!("SDL init failed: {e}")))?;
    let video = sdl
        .video()
        .map_err(|e| AttemptError::init(format!("SDL video subsystem failed: {e}")))?;
    {
        let attr = video.gl_attr();
        attr.set_context_profile(GLProfile::GLES);
        attr.set_context_version(2, 0);
        attr.set_double_buffer(true);
    }

    let window = video
        .window("TermuxDeck", 1280, 720)
        .position_centered()
        .resizable()
        .opengl()
        .build()
        .map_err(|e| AttemptError::init(format!("SDL window creation failed: {e}")))?;
    let gl_context = window
        .gl_create_context()
        .map_err(|e| AttemptError::init(format!("GL context creation failed: {e}")))?;
    window
        .gl_make_current(&gl_context)
        .map_err(|e| AttemptError::init(format!("GL make-current failed: {e}")))?;
    let _ = video.gl_set_swap_interval(SwapInterval::VSync);

    // Safety: the GL context is current on this thread for the whole loop and
    // the loader closure stays valid as long as `video` (and thus SDL) lives.
    let gl = unsafe {
        glow::Context::from_loader_function(|name| video.gl_get_proc_address(name) as *const _)
    };

    let mut imgui = Context::create();
    imgui.set_ini_filename(None::<std::path::PathBuf>);
    imgui
        .io_mut()
        .config_flags
        .insert(ConfigFlags::NAV_ENABLE_KEYBOARD);
    crate::theme::apply(&mut imgui);

    let mut platform = SdlPlatform::new(&mut imgui);
    let mut renderer = imgui_glow_renderer::AutoRenderer::new(gl, &mut imgui)
        .map_err(|e| AttemptError::init(format!("imgui renderer init failed: {e}")))?;
    let mut event_pump = sdl
        .event_pump()
        .map_err(|e| AttemptError::init(format!("SDL event pump failed: {e}")))?;

    let mut frames_rendered = 0u64;
    loop {
        let mut quit = false;
        for event in event_pump.poll_iter() {
            match &event {
                Event::Quit { .. } => quit = true,
                Event::Window {
                    win_event: WindowEvent::Close,
                    ..
                } => quit = true,
                _ => {}
            }
            platform.handle_event(&mut imgui, &event);
        }
        if quit {
            break;
        }

        state.poll_launch();

        platform.prepare_frame(&mut imgui, &window, &event_pump);
        {
            let ui = imgui.frame();
            ui::draw(ui, state);
        }
        let draw_data = imgui.render();

        let (width, height) = window.drawable_size();
        let gl = renderer.gl_context();
        unsafe {
            gl.viewport(0, 0, width as i32, height as i32);
            let [r, g, b, a] = crate::theme::BG;
            gl.clear_color(r, g, b, a);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        renderer.render(draw_data).map_err(|e| {
            let message = format!("imgui render failed: {e}");
            if frames_rendered == 0 {
                AttemptError::init(message)
            } else {
                AttemptError::runtime(message)
            }
        })?;
        window.gl_swap_window();
        frames_rendered += 1;

        std::thread::sleep(Duration::from_millis(10));
    }

    drop(gl_context);
    if frames_rendered == 0 {
        return Err(AttemptError::init(
            "GUI exited before first frame: SDL event loop stopped before any frame was rendered",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value_for<'a>(vars: &'a [(String, String)], key: &str) -> Option<&'a str> {
        vars.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn wayland_uses_native_wayland_with_software_gl_first() {
        for display in [true, false] {
            let attempts = gui_env_attempts(true, display);
            assert_eq!(attempts.len(), 3);

            for attempt in &attempts {
                assert_eq!(value_for(attempt, "SDL_VIDEODRIVER"), Some("wayland"));
                assert_ne!(value_for(attempt, "SDL_VIDEODRIVER"), Some("x11"));
            }

            assert_eq!(value_for(&attempts[0], "LIBGL_ALWAYS_SOFTWARE"), Some("1"));
            assert_eq!(value_for(&attempts[0], "MESA_LOADER_DRIVER_OVERRIDE"), None);

            assert_eq!(
                value_for(&attempts[1], "MESA_LOADER_DRIVER_OVERRIDE"),
                Some("zink")
            );
            assert_eq!(value_for(&attempts[1], "LIBGL_ALWAYS_SOFTWARE"), None);

            assert_eq!(value_for(&attempts[2], "MESA_LOADER_DRIVER_OVERRIDE"), None);
            assert_eq!(value_for(&attempts[2], "LIBGL_ALWAYS_SOFTWARE"), None);
        }
    }

    #[test]
    fn non_wayland_forces_x11_with_gl_fallbacks() {
        for display in [true, false] {
            let attempts = gui_env_attempts(false, display);
            assert_eq!(attempts.len(), 3);
            for attempt in &attempts {
                assert_eq!(value_for(attempt, "SDL_VIDEODRIVER"), Some("x11"));
            }
            assert_eq!(value_for(&attempts[0], "MESA_LOADER_DRIVER_OVERRIDE"), None);
            assert_eq!(value_for(&attempts[0], "LIBGL_ALWAYS_SOFTWARE"), None);
            assert_eq!(
                value_for(&attempts[1], "MESA_LOADER_DRIVER_OVERRIDE"),
                Some("zink")
            );
            assert_eq!(value_for(&attempts[2], "LIBGL_ALWAYS_SOFTWARE"), Some("1"));
        }
    }

    #[test]
    fn wayland_never_selects_x11_even_without_xwayland() {
        let attempts = gui_env_attempts(true, false);
        assert_eq!(attempts.len(), 3);
        for attempt in &attempts {
            assert_eq!(value_for(attempt, "SDL_VIDEODRIVER"), Some("wayland"));
        }
        assert_eq!(value_for(&attempts[0], "LIBGL_ALWAYS_SOFTWARE"), Some("1"));
        assert_eq!(
            value_for(&attempts[1], "MESA_LOADER_DRIVER_OVERRIDE"),
            Some("zink")
        );
    }

    #[test]
    fn attempt_labels_describe_overrides() {
        assert_eq!(attempt_label(0, &[]), "attempt 1 default");
        assert_eq!(
            attempt_label(0, &[("SDL_VIDEODRIVER".into(), "wayland".into())]),
            "attempt 1 SDL_VIDEODRIVER=wayland"
        );
        assert_eq!(
            attempt_label(
                1,
                &[
                    ("SDL_VIDEODRIVER".into(), "wayland".into()),
                    ("LIBGL_ALWAYS_SOFTWARE".into(), "1".into()),
                ]
            ),
            "attempt 2 SDL_VIDEODRIVER=wayland, LIBGL_ALWAYS_SOFTWARE=1"
        );
        assert_eq!(
            attempt_label(
                1,
                &[
                    ("SDL_VIDEODRIVER".into(), "x11".into()),
                    ("MESA_LOADER_DRIVER_OVERRIDE".into(), "zink".into()),
                ]
            ),
            "attempt 2 SDL_VIDEODRIVER=x11, MESA_LOADER_DRIVER_OVERRIDE=zink"
        );
    }
}
