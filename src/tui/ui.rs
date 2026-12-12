use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Padding, Paragraph, Widget, Wrap};

use crate::mcp::types::{
    InstallScope, McpProbeResult, McpServerHealth, McpServerSummary, McpTargetSyncState,
    McpTransport,
};

use super::app::{HitAction, HitTarget, McpApp, McpField, McpForm, ModalState, TextInput};
use super::theme::Theme;

pub(crate) fn draw(frame: &mut Frame<'_>, app: &mut McpApp) -> Option<(u16, u16)> {
    let area = frame.area();
    if area.width < 12 || area.height < 6 {
        return None;
    }

    let [toolbar_area, body_area, footer_area] = area.layout(&Layout::vertical([
        Constraint::Length(3),
        Constraint::Fill(1),
        Constraint::Length(2),
    ]));

    app.targets.clear();
    app.modal_targets.clear();
    app.modal_outer = None;

    let mut targets = Vec::new();
    let mut cursor = render_toolbar(frame.buffer_mut(), toolbar_area, app, &mut targets);

    let is_stacked = body_area.width < 82;
    let [list_area, inspector_area] = if is_stacked {
        let list_h = (body_area.height * 42 / 100)
            .max(5)
            .min(body_area.height.saturating_sub(4).max(1));
        body_area.layout(&Layout::vertical([
            Constraint::Length(list_h),
            Constraint::Fill(1),
        ]))
    } else {
        let list_w = (body_area.width * 38 / 100).clamp(28, 46);
        body_area.layout(&Layout::horizontal([
            Constraint::Length(list_w),
            Constraint::Fill(1),
        ]))
    };

    app.inspector_pane_rect = inspector_area;
    render_server_list(frame.buffer_mut(), list_area, app, &mut targets);
    let max_scroll = render_inspector(frame.buffer_mut(), inspector_area, app);
    app.max_inspector_scroll = max_scroll;
    app.inspector_scroll = app.inspector_scroll.min(max_scroll);
    app.targets = targets;

    render_footer(frame.buffer_mut(), footer_area, app);

    if !matches!(app.modal, ModalState::None) {
        cursor = render_modal(frame.buffer_mut(), area, app);
    }

    cursor
}

fn render_toolbar(
    buf: &mut Buffer,
    area: Rect,
    app: &McpApp,
    targets: &mut Vec<HitTarget>,
) -> Option<(u16, u16)> {
    let theme = app.theme;
    let block = Block::default()
        .title(Span::styled(" ◆ mcp-cli ", theme.brand()))
        .borders(Borders::ALL)
        .border_type(theme.pane_border_type(app.search_focused))
        .border_style(theme.pane_border(app.search_focused))
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width < 10 || inner.height == 0 {
        return None;
    }

    let y = inner.y;
    let mut x = inner.x;
    let max_x = inner.right();

    for scope in [InstallScope::Project, InstallScope::Global] {
        let label = format!(" {} ", scope.label());
        let w = u16::try_from(label.chars().count()).unwrap_or(0);
        if x.saturating_add(w) > max_x {
            break;
        }
        let rect = Rect::new(x, y, w, 1);
        let idx = targets.len();
        let style = if app.active_scope == scope {
            theme.active_tab()
        } else if app.hovered_target == Some(idx) {
            theme.tab_hover()
        } else {
            theme.badge_muted()
        };
        Paragraph::new(Line::from(Span::styled(label, style))).render(rect, buf);
        targets.push(HitTarget {
            rect,
            action: HitAction::SetScope(scope),
        });
        x = x.saturating_add(w + 1);
    }

    let mut right_chips: Vec<(&str, HitAction)> = vec![
        (" [a] Add ", HitAction::AddMcp),
        (" [s] Sync ", HitAction::SyncMcps),
    ];
    if app.selected_server().is_some() {
        right_chips.push((" [p] Probe ", HitAction::ProbeSelected));
    }
    let total_right_w: u16 = right_chips
        .iter()
        .map(|(l, _)| u16::try_from(l.chars().count()).unwrap_or(0) + 1)
        .sum();

    let mut right_start = max_x;
    if max_x.saturating_sub(x) > total_right_w + 14 {
        right_start = max_x.saturating_sub(total_right_w);
        let mut rx = right_start.saturating_add(1);
        for (label, action) in right_chips {
            let w = u16::try_from(label.chars().count()).unwrap_or(0);
            let rect = Rect::new(rx, y, w, 1);
            let idx = targets.len();
            let style = if app.hovered_target == Some(idx) {
                theme.tab_hover()
            } else {
                theme.badge_muted()
            };
            Paragraph::new(Line::from(Span::styled(label, style))).render(rect, buf);
            targets.push(HitTarget { rect, action });
            rx = rx.saturating_add(w + 1);
        }
    }

    let search_w = right_start.saturating_sub(x).saturating_sub(1);
    if search_w < 8 {
        return None;
    }
    let search_rect = Rect::new(x, y, search_w, 1);
    targets.push(HitTarget {
        rect: search_rect,
        action: HitAction::FocusSearch,
    });

    let prefix = " / ";
    let prefix_w = prefix.chars().count();
    let inner_w = usize::from(search_w).saturating_sub(prefix_w + 1).max(1);
    let bg = theme.input_box(app.search_focused);

    let (span, cursor) = if app.filter.is_empty() && !app.search_focused {
        (
            Span::styled(
                truncate_right("Filter MCP servers...", inner_w),
                bg.patch(theme.muted()),
            ),
            None,
        )
    } else {
        let (win, col) = slice_input(&app.filter, inner_w);
        let c = app.search_focused.then_some((
            x.saturating_add(u16::try_from(prefix_w + col).unwrap_or(0)),
            y,
        ));
        (Span::styled(win, bg.patch(theme.surface_text(true))), c)
    };

    Paragraph::new(Line::from(vec![
        Span::styled(prefix, bg.patch(theme.accent_bold())),
        span,
    ]))
    .style(bg)
    .render(search_rect, buf);

    cursor
}

fn render_server_list(buf: &mut Buffer, area: Rect, app: &McpApp, targets: &mut Vec<HitTarget>) {
    let theme = app.theme;
    let filtered = app.filtered_servers();
    let title = format!(
        " MCP Servers ({}/{}) · {} ",
        filtered.len(),
        app.report.servers.len(),
        app.active_scope.label()
    );
    let block = Block::default()
        .title(Span::styled(title, theme.accent_bold()))
        .borders(Borders::ALL)
        .border_type(theme.pane_border_type(!app.search_focused))
        .border_style(theme.pane_border(!app.search_focused));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width < 6 || inner.height == 0 {
        return;
    }

    if filtered.is_empty() {
        let lines = if app.report.servers.is_empty() {
            vec![
                Line::from(""),
                Line::from(Span::styled("  No MCP servers configured.", theme.muted())),
                Line::from(""),
                Line::from(Span::styled("  Press [a] to add a server", theme.accent())),
                Line::from(Span::styled(
                    "  or [Ctrl-G] for Global scope.",
                    theme.muted(),
                )),
            ]
        } else {
            vec![
                Line::from(""),
                Line::from(Span::styled("  No matching MCP servers.", theme.muted())),
                Line::from(Span::styled(
                    "  Press [Esc] to clear filter.",
                    theme.accent(),
                )),
            ]
        };
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
        return;
    }

    let visible_rows = usize::from(inner.height);
    let selected = app.selected.min(filtered.len().saturating_sub(1));
    let offset = if selected >= visible_rows {
        selected + 1 - visible_rows
    } else {
        0
    };

    for (idx, server) in filtered.iter().enumerate().skip(offset).take(visible_rows) {
        let y = inner
            .y
            .saturating_add(u16::try_from(idx - offset).unwrap_or(0));
        let row_rect = Rect::new(inner.x, y, inner.width, 1);
        let hit_idx = targets.len();
        let is_selected = idx == selected;
        let row_style = if is_selected {
            theme.list_highlight(!app.search_focused)
        } else if app.hovered_target == Some(hit_idx) {
            theme.tab_hover()
        } else {
            theme.surface_text(false)
        };

        let dot = if server.enabled { "●" } else { "○" };
        let dot_style = if !server.enabled {
            theme.muted()
        } else {
            health_style(server.health, theme)
        };
        let probe = app.probe_results.get(&server.name);
        let (badge_txt, badge_style) = server_health_badge(server, probe, theme);
        let transport_tag = format!("[{}]", server.transport.label());

        let reserved = 5 + transport_tag.len() + 2 + badge_txt.len() + 2;
        let name_budget = usize::from(inner.width).saturating_sub(reserved).max(6);
        let bar_span = if is_selected {
            Span::styled("▎", theme.selection_bar(!app.search_focused))
        } else {
            Span::raw(" ")
        };
        let line = Line::from(vec![
            bar_span,
            Span::styled(format!(" {dot} "), row_style.patch(dot_style)),
            Span::styled(
                truncate_right(&server.name, name_budget),
                row_style.patch(theme.bold()),
            ),
            Span::styled(" ", row_style),
            Span::styled(transport_tag, row_style.patch(theme.muted())),
            Span::styled(" ", row_style),
            Span::styled(badge_txt, badge_style),
        ]);
        Paragraph::new(line).style(row_style).render(row_rect, buf);
        targets.push(HitTarget {
            rect: row_rect,
            action: HitAction::SelectServer(idx),
        });
    }
}

fn render_inspector(buf: &mut Buffer, area: Rect, app: &McpApp) -> u16 {
    let theme = app.theme;
    let selected = app.selected_server();
    let title = match selected {
        Some(s) => format!(" {} ({}) ", s.name, s.transport.label()),
        None => " MCP Inspector ".to_string(),
    };
    let block = Block::default()
        .title(Span::styled(title, theme.accent_bold()))
        .borders(Borders::ALL)
        .border_type(theme.pane_border_type(false))
        .border_style(theme.pane_border(false))
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width < 10 || inner.height == 0 {
        return 0;
    }

    let Some(server) = selected else {
        let detected = if app.report.default_targets.is_empty() {
            "none detected".to_string()
        } else {
            app.report
                .default_targets
                .iter()
                .map(|c| c.label())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                "Declarative MCP server manager (mcp-cli.toml).",
                theme.bold(),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled("Manifest: ", theme.kv_label()),
                Span::styled(&app.report.manifest_path, theme.surface_text(false)),
            ]),
            Line::from(vec![
                Span::styled("Clients:  ", theme.kv_label()),
                Span::styled(detected, theme.accent()),
            ]),
        ];
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
        return 0;
    };

    let mut lines: Vec<Line<'static>> = Vec::new();
    let probe_res = app.probe_results.get(&server.name);
    let (badge_txt, badge_style) = server_health_badge(server, probe_res, theme);
    lines.push(Line::from(vec![
        Span::styled("Status: ", theme.kv_label()),
        Span::styled(badge_txt.to_string(), badge_style),
        Span::raw("  "),
        Span::styled(
            if server.enabled {
                "enabled"
            } else {
                "disabled"
            }
            .to_string(),
            theme.muted(),
        ),
        Span::raw("  ·  "),
        Span::styled(format!("Scope: {}", server.scope.label()), theme.accent()),
    ]));

    if let Some(ref desc) = server.description {
        lines.push(Line::from(vec![
            Span::styled("Desc:   ", theme.kv_label()),
            Span::styled(desc.clone(), theme.surface_text(false)),
        ]));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "── Configuration ──",
        theme.accent_bold(),
    )));

    match server.transport {
        McpTransport::Stdio => {
            if let Some(ref cmd) = server.command {
                let mut cmd_line = cmd.clone();
                if !server.args.is_empty() {
                    cmd_line.push(' ');
                    cmd_line.push_str(&server.args.join(" "));
                }
                lines.push(Line::from(vec![
                    Span::styled("Command: ", theme.kv_label()),
                    Span::styled(cmd_line, theme.bold()),
                ]));
            }
            if let Some(ref resolved) = server.resolved_command {
                lines.push(Line::from(vec![
                    Span::styled("Binary:  ", theme.kv_label()),
                    Span::styled("✓ ", theme.ok_bold()),
                    Span::styled(resolved.clone(), theme.surface_text(false)),
                ]));
            } else {
                lines.push(Line::from(vec![
                    Span::styled("Binary:  ", theme.kv_label()),
                    Span::styled("✗ not found on PATH", theme.error_bold()),
                ]));
            }
        }
        McpTransport::Http | McpTransport::Sse => {
            if let Some(ref url) = server.url {
                lines.push(Line::from(vec![
                    Span::styled("URL:     ", theme.kv_label()),
                    Span::styled(url.clone(), theme.bold()),
                ]));
            }
        }
    }

    for (k, v) in &server.env {
        lines.push(Line::from(vec![
            Span::styled("  env ", theme.muted()),
            Span::styled(k.clone(), theme.accent()),
            Span::styled(" = ", theme.muted()),
            Span::styled(v.clone(), theme.surface_text(false)),
        ]));
    }
    for (k, v) in &server.headers {
        lines.push(Line::from(vec![
            Span::styled("  hdr ", theme.muted()),
            Span::styled(k.clone(), theme.accent()),
            Span::styled(": ", theme.muted()),
            Span::styled(v.clone(), theme.surface_text(false)),
        ]));
    }
    if !server.env_vars.is_empty() {
        let mut spans = vec![Span::styled("Env refs: ", theme.kv_label())];
        for (i, ev) in server.env_vars.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw("  "));
            }
            if ev.set {
                spans.push(Span::styled(format!("✓ ${{{}}}", ev.name), theme.ok()));
            } else {
                spans.push(Span::styled(
                    format!("✗ ${{{}}} unset", ev.name),
                    theme.warn_bold(),
                ));
            }
        }
        lines.push(Line::from(spans));
    }
    for w in &server.warnings {
        lines.push(Line::from(vec![
            Span::styled("⚠ ", theme.warn_bold()),
            Span::styled(w.clone(), theme.warn()),
        ]));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "── Target Clients ──",
        theme.accent_bold(),
    )));
    if server.targets.is_empty() {
        lines.push(Line::from(Span::styled(
            "  No target clients detected or configured.",
            theme.muted(),
        )));
    } else {
        for t in &server.targets {
            let st = match t.state {
                McpTargetSyncState::Synced => theme.ok(),
                McpTargetSyncState::Pending | McpTargetSyncState::Skipped => theme.warn(),
                McpTargetSyncState::Drifted | McpTargetSyncState::Collision => theme.error_bold(),
                McpTargetSyncState::Disabled => theme.muted(),
            };
            lines.push(Line::from(vec![
                Span::styled(format!("  {:9}", t.client.label()), theme.bold()),
                Span::styled(format!("[{}] ", t.state), st),
                Span::styled(t.path.clone(), theme.muted()),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "── Live Probe ([p]) ──",
        theme.accent_bold(),
    )));
    if app.probing_server.as_deref() == Some(server.name.as_str()) {
        let label = format!("  {} Probing {}...", app.spinner_frame(), server.name);
        lines.push(Line::from(theme.shimmer_spans(&label, app.spinner_tick)));
    } else if let Some(probe) = probe_res {
        if probe.ok {
            let mut info = Vec::new();
            if let Some(ref sn) = probe.server_name {
                info.push(sn.clone());
            }
            if let Some(ref sv) = probe.server_version {
                info.push(format!("v{sv}"));
            }
            info.push(format!("{}ms", probe.latency_ms));
            lines.push(Line::from(vec![
                Span::styled("  ✓ Connected ", theme.ok_bold()),
                Span::styled(info.join(" · "), theme.surface_text(false)),
            ]));
            if !probe.capabilities.is_empty() {
                lines.push(Line::from(vec![
                    Span::styled("  Capabilities: ", theme.kv_label()),
                    Span::styled(probe.capabilities.join(", "), theme.accent()),
                ]));
            }
            lines.push(Line::from(vec![
                Span::styled("  Tools: ", theme.kv_label()),
                Span::styled(format!("{}", probe.tools.len()), theme.bold()),
            ]));
            for tool in &probe.tools {
                let mut spans = vec![
                    Span::raw("    • "),
                    Span::styled(tool.name.clone(), theme.accent_bold()),
                ];
                if let Some(ref desc) = tool.description {
                    spans.push(Span::styled(format!(" — {desc}"), theme.muted()));
                }
                lines.push(Line::from(spans));
            }
        } else {
            lines.push(Line::from(vec![
                Span::styled("  ✗ Probe failed: ", theme.error_bold()),
                Span::styled(
                    probe
                        .error
                        .as_deref()
                        .unwrap_or("unknown error")
                        .to_string(),
                    theme.error(),
                ),
            ]));
        }
    } else {
        lines.push(Line::from(Span::styled(
            "  Press [p] to run a live JSON-RPC initialize + tools/list probe.",
            theme.muted(),
        )));
    }

    let total = lines.len();
    let vis = usize::from(inner.height);
    let max_scroll = u16::try_from(total.saturating_sub(vis)).unwrap_or(0);
    let scroll = app.inspector_scroll.min(max_scroll);
    Paragraph::new(lines).scroll((scroll, 0)).render(inner, buf);
    max_scroll
}

fn render_footer(buf: &mut Buffer, area: Rect, app: &McpApp) {
    let theme = app.theme;
    let [status_row, keys_row] = area.layout(&Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
    ]));

    let status_line = if let Some(ref label) = app.busy_label {
        Line::from(theme.shimmer_spans(
            &format!(" {} {label}", app.spinner_frame()),
            app.spinner_tick,
        ))
    } else if app.status_is_error {
        Line::from(vec![
            Span::styled(" ✗ ", theme.badge_error()),
            Span::raw(" "),
            Span::styled(
                truncate_right(
                    &app.status_message,
                    usize::from(area.width).saturating_sub(5),
                ),
                theme.error_bold(),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" ● ", theme.ok_bold()),
            Span::styled(
                truncate_right(
                    &app.status_message,
                    usize::from(area.width).saturating_sub(4),
                ),
                theme.surface_text(false),
            ),
        ])
    };
    Paragraph::new(status_line).render(status_row, buf);

    let keys: &[(&str, &str)] = if app.search_focused {
        &[("Enter", "Apply"), ("Esc", "Done")]
    } else {
        &[
            ("a", "Add"),
            ("e", "Edit"),
            ("Space", "Toggle"),
            ("p", "Probe"),
            ("s", "Sync"),
            ("d", "Remove"),
            ("^G", "Scope"),
            ("/", "Filter"),
            ("?", "Help"),
            ("q", "Quit"),
        ]
    };

    let mut spans = vec![Span::raw(" ")];
    for (i, (k, label)) in keys.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(format!(" {k} "), theme.button_key()));
        spans.push(Span::styled(format!(" {label}"), theme.muted()));
    }
    Paragraph::new(Line::from(spans)).render(keys_row, buf);
}

fn render_modal(buf: &mut Buffer, area: Rect, app: &mut McpApp) -> Option<(u16, u16)> {
    match app.modal.clone() {
        ModalState::None => None,
        ModalState::Help => {
            let popup = centered_rect(60, 15, area);
            app.modal_outer = Some(popup);
            Clear.render(popup, buf);
            let block = Block::default()
                .title(Span::styled(
                    " mcp-cli Keyboard Shortcuts ",
                    app.theme.accent_bold(),
                ))
                .borders(Borders::ALL)
                .border_type(app.theme.pane_border_type(true))
                .border_style(app.theme.modal_border())
                .style(app.theme.card_surface())
                .padding(Padding::uniform(1));
            let inner = block.inner(popup);
            block.render(popup, buf);
            let lines = vec![
                Line::from("  j / k / ↑ / ↓   Move server selection"),
                Line::from("  J / K           Scroll inspector pane"),
                Line::from("  a / e / d       Add / Edit / Remove MCP server"),
                Line::from("  Space           Enable or disable selected server"),
                Line::from("  p               Run live JSON-RPC probe"),
                Line::from("  s / S           Sync (or force-sync) client configs"),
                Line::from("  Ctrl-G          Switch Project / Global scope"),
                Line::from("  /               Filter servers"),
                Line::from("  r               Reload mcp-cli.toml from disk"),
                Line::from("  q / Esc         Quit or close modal"),
            ];
            Paragraph::new(lines).render(inner, buf);
            None
        }
        ModalState::ConfirmRemove { name } => {
            let popup = centered_rect(58, 9, area);
            app.modal_outer = Some(popup);
            Clear.render(popup, buf);
            let block = Block::default()
                .title(Span::styled(
                    " Confirm Remove MCP Server ",
                    app.theme.error_bold(),
                ))
                .borders(Borders::ALL)
                .border_type(app.theme.pane_border_type(true))
                .border_style(app.theme.error())
                .style(app.theme.card_surface())
                .padding(Padding::uniform(1));
            let inner = block.inner(popup);
            block.render(popup, buf);
            if inner.width < 12 || inner.height < 4 {
                return None;
            }
            let lines = vec![
                Line::from(vec![
                    Span::styled("Remove MCP server ", app.theme.surface_text(true)),
                    Span::styled(format!("\"{name}\""), app.theme.error_bold()),
                    Span::styled(" from mcp-cli.toml?", app.theme.surface_text(true)),
                ]),
                Line::from(Span::styled(
                    "Managed client entries will be pruned; unmanaged entries stay untouched.",
                    app.theme.muted(),
                )),
            ];
            Paragraph::new(lines).wrap(Wrap { trim: false }).render(
                Rect::new(
                    inner.x,
                    inner.y,
                    inner.width,
                    inner.height.saturating_sub(2),
                ),
                buf,
            );
            let btn_y = inner.bottom().saturating_sub(1);
            let yes_rect = Rect::new(inner.x, btn_y, 12.min(inner.width), 1);
            Paragraph::new(Line::from(Span::styled(
                " [y] Remove ",
                app.theme.error_bold(),
            )))
            .render(yes_rect, buf);
            app.modal_targets.push(HitTarget {
                rect: yes_rect,
                action: HitAction::ConfirmYes,
            });
            let no_x = inner.x.saturating_add(14);
            if no_x < inner.right() {
                let no_rect = Rect::new(no_x, btn_y, 16.min(inner.right() - no_x), 1);
                Paragraph::new(Line::from(Span::styled(
                    " [n/Esc] Cancel ",
                    app.theme.badge_muted(),
                )))
                .render(no_rect, buf);
                app.modal_targets.push(HitTarget {
                    rect: no_rect,
                    action: HitAction::ConfirmNo,
                });
            }
            None
        }
        ModalState::McpForm(form) => render_form_modal(buf, area, app, &form),
    }
}

fn render_form_modal(
    buf: &mut Buffer,
    area: Rect,
    app: &mut McpApp,
    form: &McpForm,
) -> Option<(u16, u16)> {
    let theme = app.theme;
    let is_edit = form.is_edit();
    let fields = McpField::ordered(is_edit, form.transport);
    let desired_h = u16::try_from(fields.len() * 2 + 6).unwrap_or(20);
    let popup = centered_rect(72, desired_h, area);
    app.modal_outer = Some(popup);
    Clear.render(popup, buf);

    let title = if is_edit {
        " Edit MCP Server (mcp-cli.toml) "
    } else {
        " Add MCP Server (mcp-cli.toml) "
    };
    let block = Block::default()
        .title(Span::styled(title, theme.accent_bold()))
        .borders(Borders::ALL)
        .border_type(theme.pane_border_type(true))
        .border_style(theme.modal_border())
        .style(theme.card_surface())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);

    if inner.width < 16 || inner.height < 6 {
        return None;
    }

    let mut cursor = None;
    let mut y = inner.y;
    let max_y = inner.bottom().saturating_sub(2);
    let label_w: u16 = 14;
    let input_x = inner.x.saturating_add(label_w);
    let input_w = inner.width.saturating_sub(label_w).max(8);

    for field in fields {
        if y >= max_y {
            break;
        }
        let focused = form.active_field == field && !form.submitting;
        match field {
            McpField::Scope => {
                Paragraph::new(Line::from(Span::styled(
                    "Scope:",
                    if focused {
                        theme.accent_bold()
                    } else {
                        theme.kv_label()
                    },
                )))
                .render(Rect::new(inner.x, y, label_w, 1), buf);
                let mut sx = input_x;
                for scope in [InstallScope::Project, InstallScope::Global] {
                    let txt = format!(" {} ", scope.label());
                    let w = u16::try_from(txt.chars().count()).unwrap_or(0);
                    if sx.saturating_add(w) > inner.right() {
                        break;
                    }
                    let r = Rect::new(sx, y, w, 1);
                    let st = if form.target_scope == scope {
                        theme.active_tab()
                    } else {
                        theme.badge_muted()
                    };
                    Paragraph::new(Line::from(Span::styled(txt, st))).render(r, buf);
                    app.modal_targets.push(HitTarget {
                        rect: r,
                        action: HitAction::SetFormScope(scope),
                    });
                    sx = sx.saturating_add(w + 1);
                }
            }
            McpField::Transport => {
                Paragraph::new(Line::from(Span::styled(
                    "Transport:",
                    if focused {
                        theme.accent_bold()
                    } else {
                        theme.kv_label()
                    },
                )))
                .render(Rect::new(inner.x, y, label_w, 1), buf);
                let mut tx = input_x;
                for t in [McpTransport::Stdio, McpTransport::Http, McpTransport::Sse] {
                    let txt = format!(" {} ", t.label());
                    let w = u16::try_from(txt.chars().count()).unwrap_or(0);
                    if tx.saturating_add(w) > inner.right() {
                        break;
                    }
                    let r = Rect::new(tx, y, w, 1);
                    let st = if form.transport == t {
                        theme.active_tab()
                    } else {
                        theme.badge_muted()
                    };
                    Paragraph::new(Line::from(Span::styled(txt, st))).render(r, buf);
                    app.modal_targets.push(HitTarget {
                        rect: r,
                        action: HitAction::SetFormTransport(t),
                    });
                    tx = tx.saturating_add(w + 1);
                }
            }
            _ => {
                let (label, input, placeholder) = match field {
                    McpField::Name => ("Name:", &form.name, "e.g. filesystem"),
                    McpField::CommandOrUrl => {
                        if form.transport == McpTransport::Stdio {
                            ("Command:", &form.command, "e.g. npx")
                        } else {
                            ("URL:", &form.url, "https://example.com/mcp")
                        }
                    }
                    McpField::Args => ("Args:", &form.args, "-y @pkg/server ."),
                    McpField::EnvOrHeaders => {
                        if form.transport == McpTransport::Stdio {
                            ("Env:", &form.env_or_headers, "API_KEY=${API_KEY}")
                        } else {
                            (
                                "Headers:",
                                &form.env_or_headers,
                                "Authorization: Bearer ${TOKEN}",
                            )
                        }
                    }
                    McpField::Targets => ("Targets:", &form.targets, "claude, cursor, pi (auto)"),
                    McpField::Description => {
                        ("Description:", &form.description, "Optional summary")
                    }
                    McpField::Scope | McpField::Transport => unreachable!(),
                };
                Paragraph::new(Line::from(Span::styled(
                    label,
                    if focused {
                        theme.accent_bold()
                    } else {
                        theme.kv_label()
                    },
                )))
                .render(Rect::new(inner.x, y, label_w, 1), buf);

                let input_rect = Rect::new(input_x, y, input_w, 1);
                let bg = theme.input_box(focused);
                let cols = usize::from(input_w).saturating_sub(2).max(1);
                let span = if input.is_empty() && !focused {
                    Span::styled(
                        format!(" {}", truncate_right(placeholder, cols)),
                        bg.patch(theme.muted()),
                    )
                } else {
                    let (win, col) = slice_input(input, cols);
                    if focused {
                        cursor = Some((
                            input_x.saturating_add(1 + u16::try_from(col).unwrap_or(0)),
                            y,
                        ));
                    }
                    Span::styled(format!(" {win}"), bg.patch(theme.surface_text(true)))
                };
                Paragraph::new(Line::from(span))
                    .style(bg)
                    .render(input_rect, buf);
                app.modal_targets.push(HitTarget {
                    rect: Rect::new(inner.x, y, inner.width, 1),
                    action: HitAction::SelectField(field),
                });
            }
        }
        y = y.saturating_add(2);
    }

    let err_y = inner.bottom().saturating_sub(2);
    if let Some(ref err) = form.inline_error {
        Paragraph::new(Line::from(vec![
            Span::styled("✗ ", theme.error_bold()),
            Span::styled(
                truncate_right(err, usize::from(inner.width).saturating_sub(3)),
                theme.error(),
            ),
        ]))
        .render(Rect::new(inner.x, err_y, inner.width, 1), buf);
    }

    let hint_y = inner.bottom().saturating_sub(1);
    Paragraph::new(Line::from(vec![
        Span::styled(" Tab ", theme.button_key()),
        Span::styled(" Next  ", theme.muted()),
        Span::styled(" Space ", theme.button_key()),
        Span::styled(" Toggle  ", theme.muted()),
        Span::styled(" Enter ", theme.button_key()),
        Span::styled(" Save  ", theme.muted()),
        Span::styled(" Esc ", theme.button_key()),
        Span::styled(" Cancel", theme.muted()),
    ]))
    .render(Rect::new(inner.x, hint_y, inner.width, 1), buf);

    cursor
}

fn centered_rect(max_w: u16, max_h: u16, area: Rect) -> Rect {
    let w = max_w.min(area.width.saturating_sub(2).max(1));
    let h = max_h.min(area.height.saturating_sub(2).max(1));
    let x = area.x.saturating_add(area.width.saturating_sub(w) / 2);
    let y = area.y.saturating_add(area.height.saturating_sub(h) / 2);
    Rect::new(x, y, w, h)
}

fn truncate_right(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn slice_input(input: &TextInput, max_cols: usize) -> (String, usize) {
    let chars: Vec<char> = input.value.chars().collect();
    let cur = input.cursor.min(chars.len());
    let start = cur.saturating_sub(max_cols.saturating_sub(1));
    let end = (start + max_cols).min(chars.len());
    let slice: String = chars[start..end].iter().collect();
    (slice, cur.saturating_sub(start))
}

fn health_style(health: McpServerHealth, theme: Theme) -> ratatui::style::Style {
    match health {
        McpServerHealth::Ok => theme.ok_bold(),
        McpServerHealth::Disabled => theme.muted(),
        McpServerHealth::MissingEnv | McpServerHealth::Drift => theme.warn_bold(),
        McpServerHealth::MissingBinary
        | McpServerHealth::InvalidConfig
        | McpServerHealth::ProbeFailed => theme.error_bold(),
    }
}

fn server_health_badge(
    server: &McpServerSummary,
    probe: Option<&McpProbeResult>,
    theme: Theme,
) -> (&'static str, ratatui::style::Style) {
    if !server.enabled {
        return (" disabled ", theme.badge_muted());
    }
    if let Some(p) = probe {
        return if p.ok {
            (" probe ok ", theme.badge_ok())
        } else {
            (" probe err ", theme.badge_error())
        };
    }
    match server.health {
        McpServerHealth::Ok => (" ok ", theme.badge_ok()),
        McpServerHealth::Disabled => (" disabled ", theme.badge_muted()),
        McpServerHealth::MissingBinary => (" no bin ", theme.badge_error()),
        McpServerHealth::MissingEnv => (" unset env ", theme.badge_warn()),
        McpServerHealth::InvalidConfig => (" invalid ", theme.badge_error()),
        McpServerHealth::Drift => (" drift ", theme.badge_warn()),
        McpServerHealth::ProbeFailed => (" probe err ", theme.badge_error()),
    }
}
