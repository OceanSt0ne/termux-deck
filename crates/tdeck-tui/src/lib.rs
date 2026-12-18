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
use std::time::Duration;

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

fn event_loop(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> Result<()> {
    // Start from a clean screen so the first frame never shows stale cells.
    terminal.clear()?;
    loop {
        app.poll_launch();
        app.poll_tasks();
        app.poll_telemetry_tick();
        if let Ok(size) = terminal.size() {
            app.update_width(size.width);
        }
        terminal.draw(|frame| ui::draw(frame, app))?;
        if app.should_quit {
            return Ok(());
        }
        if event::poll(Duration::from_millis(120))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => app.handle_key(key),
                Event::Resize(cols, _) => {
                    // Terminal::autoresize also handles this, but clearing and
                    // redrawing here keeps the cockpit correct even when the
                    // backend does not report the new size until the next
                    // frame, and avoids smeared cells after a resize.
                    app.update_width(cols);
                    terminal.clear()?;
                    terminal.draw(|frame| ui::draw(frame, app))?;
                }
                _ => {}
            }
        }
    }
}
