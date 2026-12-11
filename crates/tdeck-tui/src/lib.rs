//! Terminal frontend for TermuxDeck, built on `ratatui` and `crossterm`.

#![forbid(unsafe_code)]

mod app;
mod ui;

pub use app::{
    App, Form, FormField, FormKind, Tab, TweakField, TweakFieldKind, TweaksEditor, TweaksTarget,
};

use std::io::{self, stdout};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tdeck_core::{ContainerTool, DeckPaths, Error as CoreError};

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

fn event_loop(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> Result<()> {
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
    if app.pending_game_delete.is_some() {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => app.confirm_delete_game(),
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => app.cancel_delete_game(),
            _ => app.cancel_delete_game(),
        }
        return;
    }
    if app.pending_delete.is_some() {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => app.confirm_delete_container(),
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => app.cancel_delete_container(),
            _ => app.cancel_delete_container(),
        }
        return;
    }
    if app.version_picker_open() {
        app.handle_version_key(key);
        return;
    }
    if app.modal_open() {
        app.handle_modal_key(key);
        return;
    }
    if app.tweaks_editor_open() {
        app.handle_tweaks_key(key);
        return;
    }
    let library = app.tab == Tab::Library;
    let containers = app.tab == Tab::Containers;
    let drivers = app.tab == Tab::Drivers;
    let hub = app.tab == Tab::Hub;
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => app.should_quit = true,
        KeyCode::Char('1') => app.select_tab(Tab::Library),
        KeyCode::Char('2') => app.select_tab(Tab::Containers),
        KeyCode::Char('3') => app.select_tab(Tab::Drivers),
        KeyCode::Char('4') => app.select_tab(Tab::Hub),
        KeyCode::Char('5') => app.select_tab(Tab::Logs),
        KeyCode::Tab => app.next_tab(),
        KeyCode::BackTab => app.previous_tab(),
        KeyCode::Up => app.select_active_previous(),
        KeyCode::Down => app.select_active_next(),
        KeyCode::Enter => app.enter_active_tab(),
        KeyCode::Char('j') => app.select_active_next(),
        KeyCode::Char('K') if containers => app.kill_all_wine_now(),
        KeyCode::Char('k') if containers => app.kill_selected_container(),
        KeyCode::Char('k') => app.select_active_previous(),
        KeyCode::Char('f') if containers => {
            app.launch_selected_container_tool(ContainerTool::FileManager)
        }
        KeyCode::Char('w') if containers => {
            app.launch_selected_container_tool(ContainerTool::WineCfg)
        }
        KeyCode::Char('g') if containers => {
            app.launch_selected_container_tool(ContainerTool::Regedit)
        }
        KeyCode::Char('c') if containers => app.launch_selected_container_tool(ContainerTool::Cmd),
        KeyCode::Char('d') if containers => app.cycle_container_driver(true),
        KeyCode::Char('D') if containers => app.cycle_container_driver(false),
        KeyCode::Char('r') if containers => app.open_modal(FormKind::AdHocExe),
        KeyCode::Char('y') if containers => app.cycle_container_runner(true),
        KeyCode::Char('Y') if containers => app.cycle_container_runner(false),
        KeyCode::Char('x') if containers => app.cycle_container_dxvk(true),
        KeyCode::Char('X') if containers => app.cycle_container_dxvk(false),
        KeyCode::Delete | KeyCode::Backspace if library => app.request_delete_selected_game(),
        KeyCode::Delete | KeyCode::Backspace if containers => {
            app.request_delete_selected_container()
        }
        KeyCode::Char('v') if drivers => app.test_selected_driver_icd(),
        KeyCode::Char('/') if hub => app.open_modal(FormKind::Hub),
        KeyCode::Char('v') if hub => app.open_version_picker(),
        KeyCode::Char('i') if hub => app.install_selected_hub_source(),
        KeyCode::Char('r') if hub => app.refresh_selected_hub_versions(),
        KeyCode::Char('n') if library || containers => app.open_modal(FormKind::NewContainer),
        KeyCode::Char('d') if library => app.cycle_driver(true),
        KeyCode::Char('D') if library => app.cycle_driver(false),
        KeyCode::Char('c') if library => app.cycle_container(true),
        KeyCode::Char('C') if library => app.cycle_container(false),
        KeyCode::Char('y') if library => app.cycle_game_runner(true),
        KeyCode::Char('Y') if library => app.cycle_game_runner(false),
        KeyCode::Char('x') if library => app.cycle_game_dxvk(true),
        KeyCode::Char('X') if library => app.cycle_game_dxvk(false),
        KeyCode::Char('a') if library => app.open_modal(FormKind::AddGame),
        KeyCode::Char('i') if library => app.open_modal(FormKind::Import),
        KeyCode::Char('m') if library => app.open_modal(FormKind::Hub),
        KeyCode::Char('e') if library => app.open_modal(FormKind::EditGame),
        KeyCode::Char('t') if library || containers => app.open_tweaks_editor(),
        _ => {}
    }
}
