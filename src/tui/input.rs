use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};

use super::app::{HitAction, McpApp, McpField, ModalState, TextInput};

pub(crate) fn handle_key(app: &mut McpApp, key: KeyEvent) {
    if key.kind != KeyEventKind::Press {
        return;
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.should_quit = true;
        return;
    }

    if !matches!(app.modal, ModalState::None) {
        handle_modal_key(app, key);
        return;
    }

    if app.search_focused {
        match key.code {
            KeyCode::Esc | KeyCode::Enter => {
                app.search_focused = false;
            }
            KeyCode::Down => app.move_selection(1),
            KeyCode::Up => app.move_selection(-1),
            _ => {
                if apply_text_edit(&mut app.filter, key) {
                    app.selected = 0;
                    app.inspector_scroll = 0;
                }
            }
        }
        return;
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('g') => {
                app.toggle_scope();
                return;
            }
            KeyCode::Char('d') => {
                app.scroll_inspector(8);
                return;
            }
            KeyCode::Char('u') => {
                app.scroll_inspector(-8);
                return;
            }
            _ => {}
        }
    }

    match key.code {
        KeyCode::Char('q') => app.should_quit = true,
        KeyCode::Esc => {
            if !app.filter.is_empty() {
                app.filter.clear();
                app.selected = 0;
                app.inspector_scroll = 0;
            } else {
                app.should_quit = true;
            }
        }
        KeyCode::Char('/') => app.search_focused = true,
        KeyCode::Down | KeyCode::Char('j') => app.move_selection(1),
        KeyCode::Up | KeyCode::Char('k') => app.move_selection(-1),
        KeyCode::Home | KeyCode::Char('g') => app.select_index(0),
        KeyCode::End | KeyCode::Char('G') => {
            let count = app.filtered_servers().len();
            if count > 0 {
                app.select_index(count - 1);
            }
        }
        KeyCode::PageDown | KeyCode::Char('J') => app.scroll_inspector(8),
        KeyCode::PageUp | KeyCode::Char('K') => app.scroll_inspector(-8),
        KeyCode::Char('a') => app.open_add_modal(),
        KeyCode::Char('e' | 'E') => app.open_edit_modal(),
        KeyCode::Char(' ') => app.toggle_selected_enabled(),
        KeyCode::Char('p') => app.probe_selected(),
        KeyCode::Char('s') => app.sync_targets(false),
        KeyCode::Char('S') => app.sync_targets(true),
        KeyCode::Char('r') => app.refresh_sync(),
        KeyCode::Char('d') => app.open_remove_modal(),
        KeyCode::Char('?') => app.modal = ModalState::Help,
        _ => {}
    }
}

fn handle_modal_key(app: &mut McpApp, key: KeyEvent) {
    match &mut app.modal {
        ModalState::None => {}
        ModalState::Help => {
            if matches!(
                key.code,
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::Enter
            ) {
                app.modal = ModalState::None;
            }
        }
        ModalState::ConfirmRemove { .. } => match key.code {
            KeyCode::Char('y' | 'Y') => app.confirm_remove(),
            KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => {
                app.modal = ModalState::None;
                app.status_is_error = false;
                app.status_message = "Removal cancelled".to_string();
            }
            _ => {}
        },
        ModalState::McpForm(form) => {
            if form.submitting {
                if key.code == KeyCode::Esc {
                    app.modal = ModalState::None;
                }
                return;
            }
            match key.code {
                KeyCode::Esc => app.modal = ModalState::None,
                KeyCode::Tab | KeyCode::Down => {
                    form.active_field = form.active_field.next(form.is_edit(), form.transport);
                }
                KeyCode::BackTab | KeyCode::Up => {
                    form.active_field = form.active_field.prev(form.is_edit(), form.transport);
                }
                KeyCode::Enter => app.submit_form(),
                _ => match form.active_field {
                    McpField::Scope => {
                        if matches!(
                            key.code,
                            KeyCode::Char(' ' | 'h' | 'l') | KeyCode::Left | KeyCode::Right
                        ) {
                            form.target_scope = form.target_scope.toggle();
                            form.inline_error = None;
                        }
                    }
                    McpField::Transport => match key.code {
                        KeyCode::Char(' ' | 'l') | KeyCode::Right => {
                            form.transport = form.transport.next();
                            form.inline_error = None;
                        }
                        KeyCode::Char('h') | KeyCode::Left => {
                            form.transport = form.transport.prev();
                            form.inline_error = None;
                        }
                        _ => {}
                    },
                    _ => {
                        if let Some(input) = form.active_input_mut()
                            && apply_text_edit(input, key)
                        {
                            form.inline_error = None;
                        }
                    }
                },
            }
        }
    }
}

pub(crate) fn handle_mouse(app: &mut McpApp, mouse: MouseEvent) {
    let pos = Position::new(mouse.column, mouse.row);
    if !matches!(app.modal, ModalState::None) {
        if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
            if let Some(target) = app
                .modal_targets
                .iter()
                .find(|t| rect_contains(t.rect, pos))
                .cloned()
            {
                app.execute_hit(target.action);
            } else if let Some(outer) = app.modal_outer
                && !rect_contains(outer, pos)
            {
                app.execute_hit(HitAction::CloseModal);
            }
        }
        return;
    }

    match mouse.kind {
        MouseEventKind::Moved => {
            app.hovered_target = app.targets.iter().position(|t| rect_contains(t.rect, pos));
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(target) = app
                .targets
                .iter()
                .find(|t| rect_contains(t.rect, pos))
                .cloned()
            {
                app.execute_hit(target.action);
            } else {
                app.search_focused = false;
            }
        }
        MouseEventKind::ScrollDown => {
            if rect_contains(app.inspector_pane_rect, pos) {
                app.scroll_inspector(3);
            } else {
                app.move_selection(1);
            }
        }
        MouseEventKind::ScrollUp => {
            if rect_contains(app.inspector_pane_rect, pos) {
                app.scroll_inspector(-3);
            } else {
                app.move_selection(-1);
            }
        }
        _ => {}
    }
}

fn apply_text_edit(input: &mut TextInput, key: KeyEvent) -> bool {
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('u') => {
                let changed = !input.is_empty();
                input.clear();
                return changed;
            }
            KeyCode::Char('a') => {
                input.move_home();
                return false;
            }
            KeyCode::Char('e') => {
                input.move_end();
                return false;
            }
            _ => return false,
        }
    }
    match key.code {
        KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::ALT) && !ch.is_control() => {
            input.insert_char(ch);
            true
        }
        KeyCode::Backspace => input.backspace(),
        KeyCode::Delete => input.delete_char(),
        KeyCode::Left => {
            input.move_left();
            false
        }
        KeyCode::Right => {
            input.move_right();
            false
        }
        KeyCode::Home => {
            input.move_home();
            false
        }
        KeyCode::End => {
            input.move_end();
            false
        }
        _ => false,
    }
}

fn rect_contains(rect: Rect, pos: Position) -> bool {
    rect.width > 0
        && rect.height > 0
        && pos.x >= rect.x
        && pos.x < rect.x.saturating_add(rect.width)
        && pos.y >= rect.y
        && pos.y < rect.y.saturating_add(rect.height)
}
