mod app;
mod input;
#[cfg(test)]
mod tests;
mod theme;
mod ui;
mod worker;

use std::io;
use std::path::Path;
use std::time::Duration;

use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind,
};
use ratatui::crossterm::execute;

use crate::error::{McpError, Result};
use crate::mcp::types::InstallScope;

use self::app::McpApp;
use self::input::{handle_key, handle_mouse};
use self::ui::draw;

const IDLE_POLL_TIMEOUT: Duration = Duration::from_millis(120);
const BUSY_POLL_TIMEOUT: Duration = Duration::from_millis(55);

#[derive(Debug, Clone, Copy, Default)]
pub struct TuiOptions {
    pub offline: bool,
    pub no_color: bool,
}

/// Launches the standalone interactive Ratatui MCP dashboard.
pub fn run_tui_with_scope(
    project_dir: &Path,
    global_dir: &Path,
    initial_scope: InstallScope,
    options: TuiOptions,
) -> Result<()> {
    let mut app = McpApp::load_with_scope(project_dir, global_dir, initial_scope, options);

    let run_result = ratatui::run(|terminal| -> io::Result<()> {
        execute!(io::stdout(), EnableMouseCapture)?;
        let loop_res = run_event_loop(terminal, &mut app);
        let _ = execute!(io::stdout(), DisableMouseCapture);
        loop_res
    });

    run_result.map_err(|e| McpError::io("running mcp-cli TUI", e))
}

fn run_event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut McpApp) -> io::Result<()> {
    loop {
        app.poll_worker();
        let mut cursor_pos: Option<(u16, u16)> = None;
        terminal.draw(|frame| {
            cursor_pos = draw(frame, app);
            if let Some((x, y)) = cursor_pos {
                frame.set_cursor_position((x, y));
            }
        })?;

        if app.should_quit {
            break;
        }

        let timeout = if app.is_busy() {
            BUSY_POLL_TIMEOUT
        } else {
            IDLE_POLL_TIMEOUT
        };

        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => handle_key(app, key),
                Event::Mouse(mouse) => handle_mouse(app, mouse),
                _ => {}
            }
        }

        if app.is_busy() {
            app.tick_spinner();
        }
    }
    Ok(())
}
