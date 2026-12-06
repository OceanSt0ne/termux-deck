//! Terminal frontend for TermuxDeck, built on `ratatui` and `crossterm`.

#![forbid(unsafe_code)]

mod app;
mod ui;

pub use app::{App, Form, FormField, FormKind, Tab};

use std::io::{self, stdout};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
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

/// Run the TUI until the user quits.
pub fn run(paths: DeckPaths) -> Result<()> {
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
        execute!(stdout(), EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout());
        let terminal = Terminal::new(backend)?;
        Ok(Self { terminal })
    }

    fn leave(&mut self) -> Result<()> {
        disable_raw_mode()?;
        execute!(self.terminal.backend_mut(), LeaveAlternateScreen)?;
        self.terminal.show_cursor()?;
        Ok(())
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> Result<()> {
    loop {
        app.poll_launch();
        terminal.draw(|frame| ui::draw(frame, app))?;
        if app.should_quit {
            return Ok(());
        }
        if event::poll(Duration::from_millis(150))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    handle_key(app, key);
                }
            }
        }
    }
}

fn handle_key(app: &mut App, key: KeyEvent) {
    if app.modal_open() {
        app.handle_modal_key(key);
        return;
    }
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => app.should_quit = true,
        KeyCode::Up | KeyCode::Char('k') => app.select_previous(),
        KeyCode::Down | KeyCode::Char('j') => app.select_next(),
        KeyCode::Tab => app.next_tab(),
        KeyCode::BackTab => app.previous_tab(),
        KeyCode::Enter => app.request_launch(),
        KeyCode::Char('d') => app.cycle_driver(true),
        KeyCode::Char('D') => app.cycle_driver(false),
        KeyCode::Char('c') => app.cycle_container(true),
        KeyCode::Char('C') => app.cycle_container(false),
        KeyCode::Char('a') => app.open_modal(FormKind::AddGame),
        KeyCode::Char('n') => app.open_modal(FormKind::NewContainer),
        KeyCode::Char('i') => app.open_modal(FormKind::Import),
        KeyCode::Char('m') => app.open_modal(FormKind::Hub),
        KeyCode::Char('e') => app.open_modal(FormKind::EditGame),
        _ => {}
    }
}
