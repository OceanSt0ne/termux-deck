//! Terminal frontend for TermuxDeck, built on `ratatui` and `crossterm`.

#![forbid(unsafe_code)]

mod app;
pub mod layout;
pub mod theme;
mod ui;
pub mod widgets;

pub use app::{
    App, Form, FormField, FormKind, Tab, TweakField, TweakFieldKind, TweaksEditor, TweaksTarget,
};

use std::io::{self, stdout};
use std::time::{Duration, Instant};

use crossterm::cursor::Show;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tdeck_core::{DeckPaths, Error as CoreError};

/// Errors raised by the terminal frontend.
#[derive(Debug, thiserror::Error)]
pub enum TuiError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("terminal error: {0}")]
    Io(#[from] io::Error),
}

pub type Result<T> = std::result::Result<T, TuiError>;

/// Restore the terminal even when the process panics mid-frame.
///
/// The hook is best-effort: it does not borrow the live [`TerminalSession`],
/// because a panic can unwind past it. Raw `execute!` calls on stdout are
/// enough to leave the alternate screen, drop mouse capture and show the
/// cursor again before the previous hook prints the message.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen, Show);
        previous(info);
    }));
}

/// Run the TUI until the user quits.
pub fn run(paths: DeckPaths) -> Result<()> {
    install_panic_hook();
    let mut app = App::new(paths)?;
    let mut terminal = TerminalSession::enter()?;
    let result = event_loop(&mut terminal.terminal, &mut app);
    terminal.leave()?;
    result
}

struct TerminalSession {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
}

impl TerminalSession {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut out = stdout();
        if let Err(err) = execute!(out, EnterAlternateScreen, EnableMouseCapture) {
            let _ = disable_raw_mode();
            return Err(err.into());
        }
        match Terminal::new(CrosstermBackend::new(stdout())) {
            Ok(mut terminal) => {
                if let Err(err) = terminal.clear() {
                    let _ = execute!(out, LeaveAlternateScreen, DisableMouseCapture);
                    let _ = disable_raw_mode();
                    return Err(err.into());
                }
                Ok(Self { terminal })
            }
            Err(err) => {
                let _ = execute!(out, LeaveAlternateScreen, DisableMouseCapture);
                let _ = disable_raw_mode();
                Err(err.into())
            }
        }
    }

    fn leave(&mut self) -> Result<()> {
        disable_raw_mode()?;
        execute!(
            self.terminal.backend_mut(),
            LeaveAlternateScreen,
            DisableMouseCapture
        )?;
        self.terminal.show_cursor()?;
        Ok(())
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            LeaveAlternateScreen,
            DisableMouseCapture
        );
        let _ = self.terminal.show_cursor();
    }
}

const POLL_MAX: Duration = Duration::from_millis(120);
const STARTUP_CLEAR_DELAY: Duration = Duration::from_millis(300);
const RESIZE_CLEAR_DELAY: Duration = Duration::from_millis(150);

/// Debounces screen clears across startup and resize bursts.
///
/// Compositors such as mangowm emit a burst of intermediate dimensions while
/// a window is mapped. Clearing on every resize leaves stale column stripes
/// until another event arrives, so a clear is scheduled after the dimensions
/// settle and the startup clear at +300ms is preserved even if an early
/// resize arrives first.
#[derive(Debug, Clone)]
struct ClearDebouncer {
    pending_until: Option<Instant>,
}

impl ClearDebouncer {
    fn new(now: Instant) -> Self {
        Self {
            pending_until: Some(now + STARTUP_CLEAR_DELAY),
        }
    }

    fn on_resize(&mut self, now: Instant) {
        let deadline = now + RESIZE_CLEAR_DELAY;
        self.pending_until = Some(match self.pending_until {
            Some(existing) => existing.max(deadline),
            None => deadline,
        });
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.pending_until
    }

    fn take_due(&mut self, now: Instant) -> bool {
        match self.pending_until {
            Some(deadline) if now >= deadline => {
                self.pending_until = None;
                true
            }
            _ => false,
        }
    }
}

fn poll_timeout(debouncer: &ClearDebouncer, now: Instant) -> Duration {
    let timeout = match debouncer.next_deadline() {
        Some(deadline) => POLL_MAX.min(deadline.saturating_duration_since(now)),
        None => POLL_MAX,
    };
    if timeout.is_zero() {
        Duration::from_millis(1)
    } else {
        timeout
    }
}

fn event_loop(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> Result<()> {
    let mut clear_debouncer = ClearDebouncer::new(Instant::now());
    loop {
        app.poll_launch();
        app.poll_tasks();
        app.poll_telemetry_tick();
        if let Ok(size) = terminal.size() {
            app.update_width(size.width);
        }
        if clear_debouncer.take_due(Instant::now()) {
            terminal.clear()?;
        }
        terminal.draw(|frame| ui::draw(frame, app))?;
        if app.should_quit {
            return Ok(());
        }
        let timeout = poll_timeout(&clear_debouncer, Instant::now());
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => app.handle_key(key),
                Event::Resize(cols, _) => {
                    // Terminal::autoresize also handles this, but recording the
                    // new width here keeps the cockpit correct immediately.
                    // Clearing is debounced until the resize burst settles so
                    // intermediate compositor sizes do not smear cells.
                    app.update_width(cols);
                    clear_debouncer.on_resize(Instant::now());
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_clears_after_three_hundred_ms_once() {
        let base = Instant::now();
        let mut debouncer = ClearDebouncer::new(base);
        assert_eq!(
            debouncer.next_deadline(),
            Some(base + Duration::from_millis(300))
        );
        assert!(!debouncer.take_due(base + Duration::from_millis(299)));
        assert!(debouncer.take_due(base + Duration::from_millis(300)));
        assert!(!debouncer.take_due(base + Duration::from_millis(301)));
        assert_eq!(debouncer.next_deadline(), None);
    }

    #[test]
    fn resize_clears_one_hundred_fifty_ms_after_last_resize() {
        let base = Instant::now();
        let mut debouncer = ClearDebouncer::new(base);
        assert!(debouncer.take_due(base + Duration::from_millis(300)));

        debouncer.on_resize(base + Duration::from_millis(400));
        assert_eq!(
            debouncer.next_deadline(),
            Some(base + Duration::from_millis(550))
        );
        assert!(!debouncer.take_due(base + Duration::from_millis(549)));
        assert!(debouncer.take_due(base + Duration::from_millis(550)));
        assert!(!debouncer.take_due(base + Duration::from_millis(600)));
    }

    #[test]
    fn rapid_resizes_extend_the_deadline() {
        let base = Instant::now();
        let mut debouncer = ClearDebouncer::new(base);
        assert!(debouncer.take_due(base + Duration::from_millis(300)));

        debouncer.on_resize(base + Duration::from_millis(400));
        debouncer.on_resize(base + Duration::from_millis(450));
        debouncer.on_resize(base + Duration::from_millis(510));
        assert_eq!(
            debouncer.next_deadline(),
            Some(base + Duration::from_millis(660))
        );
        assert!(!debouncer.take_due(base + Duration::from_millis(659)));
        assert!(debouncer.take_due(base + Duration::from_millis(660)));
        assert!(!debouncer.take_due(base + Duration::from_millis(700)));
    }

    #[test]
    fn early_resize_keeps_startup_deadline() {
        let base = Instant::now();
        let mut debouncer = ClearDebouncer::new(base);
        debouncer.on_resize(base + Duration::from_millis(20));
        assert_eq!(
            debouncer.next_deadline(),
            Some(base + Duration::from_millis(300))
        );
        assert!(!debouncer.take_due(base + Duration::from_millis(299)));
        assert!(debouncer.take_due(base + Duration::from_millis(300)));
    }

    #[test]
    fn resize_during_startup_window_debounces_past_it() {
        let base = Instant::now();
        let mut debouncer = ClearDebouncer::new(base);
        assert!(debouncer.take_due(base + Duration::from_millis(300)));
        debouncer.on_resize(base + Duration::from_millis(590));
        assert_eq!(
            debouncer.next_deadline(),
            Some(base + Duration::from_millis(740))
        );
        assert!(!debouncer.take_due(base + Duration::from_millis(739)));
        assert!(debouncer.take_due(base + Duration::from_millis(740)));
    }

    #[test]
    fn poll_timeout_tracks_nearest_deadline() {
        let base = Instant::now();
        let mut debouncer = ClearDebouncer::new(base);
        assert_eq!(poll_timeout(&debouncer, base), POLL_MAX);
        assert_eq!(
            poll_timeout(&debouncer, base + Duration::from_millis(250)),
            Duration::from_millis(50)
        );
        assert_eq!(
            poll_timeout(&debouncer, base + Duration::from_millis(300)),
            Duration::from_millis(1)
        );
        assert!(debouncer.take_due(base + Duration::from_millis(300)));
        assert_eq!(
            poll_timeout(&debouncer, base + Duration::from_millis(300)),
            POLL_MAX
        );
        debouncer.on_resize(base + Duration::from_millis(1000));
        assert_eq!(
            poll_timeout(&debouncer, base + Duration::from_millis(1100)),
            Duration::from_millis(50)
        );
    }
}
