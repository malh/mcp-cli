use comfy_table::{Color, ContentArrangement, Table, presets};
use console::style;

// Unified Linear / Vercel Minimal CLI table colors (matching `tui::theme` and `skills-cli`).
pub(crate) const TABLE_OK: Color = Color::Rgb {
    r: 94,
    g: 158,
    b: 122,
};
pub(crate) const TABLE_WARN: Color = Color::Rgb {
    r: 196,
    g: 152,
    b: 82,
};
pub(crate) const TABLE_ERROR: Color = Color::Rgb {
    r: 198,
    g: 102,
    b: 108,
};
pub(crate) const TABLE_MUTED: Color = Color::Rgb {
    r: 128,
    g: 128,
    b: 136,
};

// Closest 256-color ANSI equivalent for `console::style` (automatically stripped under `NO_COLOR`).
const ANSI_WARN: u8 = 179;

pub(crate) fn borderless_table() -> Table {
    let mut table = Table::new();
    table
        .load_style(presets::NOTHING)
        .set_content_arrangement(ContentArrangement::Disabled);
    table
}

pub(crate) fn warn(s: &str) -> String {
    style(s).color256(ANSI_WARN).to_string()
}
