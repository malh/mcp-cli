use std::fs;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Color;
use tempfile::TempDir;

use crate::mcp::types::{InstallScope, McpProbeResult, McpToolInfo, McpTransport};

use super::TuiOptions;
use super::app::{McpApp, McpField, ModalState};
use super::input::handle_key;
use super::theme::Theme;
use super::ui::draw;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn buffer_to_string(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn assert_zero_colors(buf: &Buffer, context: &str) {
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let cell = &buf[(x, y)];
            assert_eq!(
                cell.fg,
                Color::Reset,
                "{context}: non-reset fg {:?} at ({x},{y})",
                cell.fg
            );
            assert_eq!(
                cell.bg,
                Color::Reset,
                "{context}: non-reset bg {:?} at ({x},{y})",
                cell.bg
            );
        }
    }
}

#[test]
fn standalone_mcp_tui_supports_redaction_modals_probe_scope_no_color_and_narrow_viewports() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("mcp-cli.toml"),
        concat!(
            "targets = [\"claude\", \"pi\"]\n\n",
            "[servers.filesystem]\n",
            "command = \"/bin/sh\"\n",
            "args = [\"-c\", \"echo ok\"]\n",
            "description = \"Local filesystem tool\"\n\n",
            "[servers.docs]\n",
            "url = \"https://example.com/mcp\"\n",
            "headers = { Authorization = \"Bearer sk-secret-literal-99999\" }\n",
        ),
    )
    .unwrap();

    let mut app = McpApp::load(
        dir.path(),
        TuiOptions {
            offline: true,
            no_color: false,
        },
    );
    let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
    term.draw(|f| {
        draw(f, &mut app);
    })
    .unwrap();
    let screen = buffer_to_string(term.backend().buffer());
    assert!(screen.contains("mcp-cli"), "screen:\n{screen}");
    assert!(screen.contains("MCP Servers (2/2)"), "screen:\n{screen}");
    assert!(!screen.contains("sk-secret-literal-99999"));
    assert!(screen.contains("••••"));

    // Add modal + transport toggle + validation + NO_COLOR
    handle_key(&mut app, key(KeyCode::Char('a')));
    assert!(matches!(app.modal, ModalState::McpForm(_)));
    if let ModalState::McpForm(form) = &mut app.modal {
        form.active_field = McpField::Transport;
    }
    handle_key(&mut app, key(KeyCode::Char(' ')));
    if let ModalState::McpForm(form) = &app.modal {
        assert_eq!(form.transport, McpTransport::Http);
    }
    handle_key(&mut app, key(KeyCode::Enter));
    if let ModalState::McpForm(form) = &app.modal {
        assert!(form.inline_error.is_some());
    }
    app.theme = Theme::new(true);
    term.draw(|f| {
        draw(f, &mut app);
    })
    .unwrap();
    assert_zero_colors(term.backend().buffer(), "McpForm NO_COLOR");
    app.theme = Theme::new(false);
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(app.modal, ModalState::None);

    // Destructive confirm modal ignores Enter
    handle_key(&mut app, key(KeyCode::Char('d')));
    assert!(matches!(app.modal, ModalState::ConfirmRemove { .. }));
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(matches!(app.modal, ModalState::ConfirmRemove { .. }));
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(app.modal, ModalState::None);

    // Probe display
    app.probe_results.insert(
        "docs".to_string(),
        McpProbeResult {
            ok: true,
            server_name: Some("docs-mcp".to_string()),
            server_version: Some("1.0.0".to_string()),
            protocol_version: Some("2025-03-26".to_string()),
            capabilities: vec!["tools".to_string()],
            tools: vec![McpToolInfo {
                name: "search_docs".to_string(),
                description: Some("Search documentation".to_string()),
            }],
            latency_ms: 21,
            auth_required: false,
            error: None,
        },
    );
    term.draw(|f| {
        draw(f, &mut app);
    })
    .unwrap();
    let probed = buffer_to_string(term.backend().buffer());
    assert!(probed.contains("docs-mcp"));
    assert!(probed.contains("search_docs"));

    // Scope switch + NO_COLOR + narrow viewports
    handle_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
    );
    assert_eq!(app.active_scope, InstallScope::Global);
    app.theme = Theme::new(true);
    term.draw(|f| {
        draw(f, &mut app);
    })
    .unwrap();
    assert_zero_colors(term.backend().buffer(), "Main view NO_COLOR");
    app.theme = Theme::new(false);

    for (w, h) in [(60, 18), (30, 10), (12, 6), (4, 2)] {
        let mut small = Terminal::new(TestBackend::new(w, h)).unwrap();
        small
            .draw(|f| {
                draw(f, &mut app);
            })
            .unwrap();
    }
}
