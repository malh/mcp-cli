use ratatui::style::{Color, Style};
use ratatui::text::Span;
use ratatui::widgets::BorderType;
use tui_shimmer::shimmer_spans_with_style_at_phase;

// Ultra-minimal Linear / Vercel monochrome palette — identical tokens to `skills-cli`:
// - True neutral grayscale chrome (zero blue/purple cast, zero loud colored borders).
// - Zero opaque background blocks at rest (`Color::Reset` everywhere).
// - Single restrained slate-blue accent reserved strictly for active markers and shimmer.
// - Quiet, desaturated semantic colors calibrated for both dark and light terminals.
const NEUTRAL_BORDER: Color = Color::Rgb(82, 82, 88);
const NEUTRAL_BORDER_FOCUS: Color = Color::Rgb(152, 152, 160);
const NEUTRAL_MUTED: Color = Color::Rgb(128, 128, 136);

const ACCENT: Color = Color::Rgb(124, 158, 210);

const OK: Color = Color::Rgb(94, 158, 122);
const WARN: Color = Color::Rgb(196, 152, 82);
const ERROR: Color = Color::Rgb(198, 102, 108);

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Theme {
    pub(crate) no_color: bool,
}

impl Theme {
    pub(crate) const fn new(no_color: bool) -> Self {
        Self { no_color }
    }

    fn fg(self, style: Style, color: Color) -> Style {
        if self.no_color {
            style
        } else {
            style.fg(color)
        }
    }

    pub(crate) fn brand(self) -> Style {
        Style::new().bold()
    }

    pub(crate) fn bold(self) -> Style {
        Style::new().bold()
    }

    pub(crate) fn muted(self) -> Style {
        if self.no_color {
            Style::new().dim()
        } else {
            Style::new().fg(NEUTRAL_MUTED)
        }
    }

    pub(crate) fn kv_label(self) -> Style {
        self.muted()
    }

    pub(crate) fn surface_text(self, _on_surface: bool) -> Style {
        Style::new()
    }

    pub(crate) fn accent(self) -> Style {
        self.fg(Style::new(), ACCENT)
    }

    pub(crate) fn accent_bold(self) -> Style {
        self.fg(Style::new().bold(), ACCENT)
    }

    pub(crate) fn ok(self) -> Style {
        self.fg(Style::new(), OK)
    }

    pub(crate) fn ok_bold(self) -> Style {
        self.fg(Style::new().bold(), OK)
    }

    pub(crate) fn warn(self) -> Style {
        self.fg(Style::new(), WARN)
    }

    pub(crate) fn warn_bold(self) -> Style {
        if self.no_color {
            Style::new().bold().underlined()
        } else {
            Style::new().fg(WARN).bold()
        }
    }

    pub(crate) fn error(self) -> Style {
        self.fg(Style::new(), ERROR)
    }

    pub(crate) fn error_bold(self) -> Style {
        self.fg(Style::new().bold(), ERROR)
    }

    pub(crate) fn badge_ok(self) -> Style {
        self.ok()
    }

    pub(crate) fn badge_warn(self) -> Style {
        self.warn_bold()
    }

    pub(crate) fn badge_error(self) -> Style {
        if self.no_color {
            Style::new().reversed().bold()
        } else {
            Style::new().fg(ERROR).bold()
        }
    }

    pub(crate) fn badge_muted(self) -> Style {
        self.muted()
    }

    pub(crate) fn active_tab(self) -> Style {
        if self.no_color {
            Style::new().reversed().bold()
        } else {
            Style::new().bold().underlined()
        }
    }

    pub(crate) fn tab_hover(self) -> Style {
        Style::new().bold().underlined()
    }

    pub(crate) fn card_surface(self) -> Style {
        Style::new()
    }

    pub(crate) fn modal_border(self) -> Style {
        if self.no_color {
            Style::new().bold()
        } else {
            Style::new().fg(NEUTRAL_BORDER_FOCUS)
        }
    }

    pub(crate) fn pane_border(self, focused: bool) -> Style {
        if focused {
            if self.no_color {
                Style::new().bold()
            } else {
                Style::new().fg(NEUTRAL_BORDER_FOCUS)
            }
        } else if self.no_color {
            Style::new().dim()
        } else {
            Style::new().fg(NEUTRAL_BORDER)
        }
    }

    pub(crate) fn pane_border_type(self, focused: bool) -> BorderType {
        if self.no_color && focused {
            BorderType::Thick
        } else {
            BorderType::Rounded
        }
    }

    pub(crate) fn list_highlight(self, focused: bool) -> Style {
        if self.no_color && focused {
            Style::new().reversed().bold()
        } else {
            Style::new().bold()
        }
    }

    pub(crate) fn selection_bar(self, focused: bool) -> Style {
        if self.no_color {
            Style::new().bold()
        } else if focused {
            Style::new().fg(ACCENT).bold()
        } else {
            Style::new().fg(NEUTRAL_MUTED)
        }
    }

    pub(crate) fn input_box(self, active: bool) -> Style {
        if self.no_color && active {
            Style::new().bold().underlined()
        } else if active {
            Style::new().bold()
        } else {
            Style::new()
        }
    }

    pub(crate) fn button_key(self) -> Style {
        if self.no_color {
            Style::new().bold().reversed()
        } else {
            Style::new().bold()
        }
    }

    pub(crate) fn shimmer_spans(self, text: &str, tick: usize) -> Vec<Span<'static>> {
        if self.no_color {
            return vec![Span::styled(text.to_string(), Style::new().bold())];
        }
        let step = (tick % 20) as f32 / 20.0;
        let phase = 0.15 + step * 0.25;
        shimmer_spans_with_style_at_phase(text, Style::new().fg(ACCENT).bold(), phase)
    }
}
