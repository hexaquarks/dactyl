mod hover;
pub(crate) use hover::Hover;

use ratatui::{
    layout::{Margin, Rect},
    style::{Color, Style},
    text::{Line, Span},
};

pub(crate) const BACKDROP_CHANNEL_DIVISOR: u8 = 2;

pub const CANVAS: Color = Color::Rgb(0, 0, 0);
pub const BACKGROUND: Color = CANVAS;
pub const EDITOR: Color = BACKGROUND;
pub const PREVIEW: Color = CANVAS;
pub const SIDEBAR: Color = BACKGROUND;
pub const ELEVATED: Color = Color::Rgb(24, 24, 37);
pub const DIALOG_BACKGROUND: Color = ELEVATED;
pub const SELECTION: Color = Color::Rgb(43, 44, 52);
pub const DIVIDER: Color = Color::Rgb(60, 62, 73);
pub const TEXT: Color = Color::Rgb(228, 229, 237);
pub const MUTED: Color = Color::Rgb(145, 151, 171);
pub const METADATA: Color = Color::Rgb(162, 168, 189);
pub const CHAT_STRONG: Color = Color::Rgb(255, 116, 148);
pub const REFERENCE_TEXT: Color = Color::Rgb(154, 183, 226);
pub const FOCUS: Color = Color::Rgb(104, 226, 251);
pub const ACCENT: Color = FOCUS;
const FOCUS_TINT: Color = Color::Rgb(53, 76, 102);
pub const PRIMARY_ACTION: Color = Color::Rgb(161, 222, 112);
pub const ON_PRIMARY_ACTION: Color = CANVAS;
pub const ATTENTION: Color = Color::Rgb(249, 188, 96);
pub const SYNTAX_COMMAND: Color = ACCENT;
pub const SYNTAX_ARGUMENT: Color = LAVENDER;
pub const BUTTON: Color = Color::Rgb(32, 32, 32);
pub const KEYCAP: Color = Color::Rgb(40, 42, 48);
pub const LAVENDER: Color = Color::Rgb(203, 166, 247);
pub const GREEN: Color = Color::Rgb(166, 227, 161);
pub const READING_FILL: Color = Color::Rgb(145, 219, 186);
pub const READING_TRACK: Color = Color::Rgb(78, 81, 93);
pub const TEAL: Color = Color::Rgb(148, 226, 213);
pub const ERROR: Color = Color::Rgb(243, 139, 168);
pub const PANEL_PADDING: u16 = 2;
pub(crate) const LIST_POINTER: &str = "❯";

pub fn text() -> Style {
    Style::default().fg(TEXT).bg(BACKGROUND)
}

pub fn dialog() -> Style {
    Style::default().fg(TEXT).bg(DIALOG_BACKGROUND)
}

pub fn dialog_title() -> Style {
    dialog().fg(ACCENT)
}

pub fn muted() -> Style {
    Style::default().fg(MUTED)
}

pub fn title(focused: bool) -> Style {
    let style = Style::new().fg(TEXT);

    if focused { style.bold() } else { style }
}

pub(crate) fn page_title(focused: bool) -> Style {
    title(focused).fg(ACCENT)
}

pub fn focus_rail(focused: bool) -> Style {
    Style::new().fg(if focused { FOCUS } else { MUTED })
}

pub fn primary_action() -> Style {
    Style::new().fg(ON_PRIMARY_ACTION).bg(PRIMARY_ACTION).bold()
}

pub(crate) fn selected_control(foreground: Color) -> Style {
    Style::new().fg(foreground).bg(FOCUS_TINT).bold()
}

pub fn active_tab(active: bool) -> Style {
    if active {
        selected_control(TEXT)
    } else {
        muted()
    }
}

pub(crate) fn choice_line<'a>(label: Line<'a>, selected: bool, focused: bool) -> Line<'a> {
    let active = selected && focused;
    let marker = if selected { LIST_POINTER } else { " " };
    let mut style = title(active);
    if selected {
        style = style.bg(SELECTION);
    }

    let mut line = Line::from(Span::styled(format!("{marker} "), focus_rail(active)));
    line.extend(label.spans);
    line.style(style)
}

pub fn attention(active: bool) -> Style {
    Style::new().fg(if active { ATTENTION } else { MUTED })
}

pub fn pane_title(focused: bool) -> Style {
    focus_rail(focused)
}

const KEYCAP_PADDING: &str = " ";
const MIN_PADDED_PANE_WIDTH: u16 = 38;
const MIN_PADDED_PANE_HEIGHT: u16 = 15;

pub(crate) fn pane_inset(area: Rect) -> Margin {
    if area.width >= MIN_PADDED_PANE_WIDTH && area.height >= MIN_PADDED_PANE_HEIGHT {
        Margin::new(PANEL_PADDING, 1)
    } else {
        Margin::new(0, 0)
    }
}

pub(crate) fn paper_side_content(area: Rect) -> Rect {
    area.inner(pane_inset(area))
}

pub fn keycap(key: &str) -> Span<'static> {
    Span::styled(
        format!("{KEYCAP_PADDING}{key}{KEYCAP_PADDING}"),
        Style::default().fg(TEXT).bg(KEYCAP),
    )
}

pub(crate) fn action_label(label: &str, style: Style) -> Span<'static> {
    Span::styled(format!(" {label} "), style)
}

pub(crate) fn keycap_action(key: &str, label: &str, style: Style) -> Line<'static> {
    Line::from(vec![keycap(key), action_label(label, style)])
}

pub(crate) fn subject_picker(key: &str, subject: &str) -> Line<'static> {
    keycap_action(key, &format!("{subject} ▾"), active_tab(true))
}

pub fn shortcuts(bindings: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();

    for (index, (key, description)) in bindings.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("  "));
        }

        spans.push(keycap(key));
        // Descriptions inherit the panel background; only the key gets a shaded box.
        spans.push(Span::styled(
            format!(" {description}"),
            Style::default().fg(MUTED),
        ));
    }

    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{
        buffer::Buffer,
        layout::Rect,
        widgets::{Paragraph, Widget},
    };

    #[test]
    fn shortcut_keys_are_shaded_and_descriptions_keep_the_panel_background() {
        let hints = shortcuts(&[("Ctrl+a u", "Maximize"), ("Esc", "cancel")]);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 60, 1));

        Paragraph::new(hints)
            .style(Style::default().bg(ELEVATED))
            .render(buffer.area, &mut buffer);

        assert_eq!(buffer[(1, 0)].symbol(), "C");
        assert_eq!(buffer[(1, 0)].bg, KEYCAP);
        assert_eq!(buffer[(11, 0)].symbol(), "M");
        assert_eq!(buffer[(11, 0)].bg, ELEVATED);
        assert_eq!(buffer[(11, 0)].fg, MUTED);
    }
}
