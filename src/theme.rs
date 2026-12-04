use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::{Color, Style},
    text::{Line, Span},
};

pub const BACKGROUND: Color = Color::Rgb(0, 0, 0);
pub const EDITOR: Color = BACKGROUND;
pub const PREVIEW: Color = Color::Rgb(0, 0, 0);
pub const SIDEBAR: Color = BACKGROUND;
pub const ELEVATED: Color = Color::Rgb(24, 24, 37);
pub const DIALOG_BACKGROUND: Color = ELEVATED;
pub const SELECTION: Color = Color::Rgb(30, 30, 46);
pub const DIVIDER: Color = Color::Rgb(49, 50, 68);
pub const TEXT: Color = Color::Rgb(205, 214, 244);
pub const MUTED: Color = Color::Rgb(127, 132, 156);
pub const ACCENT: Color = Color::Rgb(137, 180, 250);
pub const SYNTAX_COMMAND: Color = ACCENT;
pub const SYNTAX_ARGUMENT: Color = LAVENDER;
pub const BUTTON: Color = Color::Rgb(32, 32, 32);
pub const KEYCAP: Color = Color::Rgb(40, 42, 48);
pub const LAVENDER: Color = Color::Rgb(203, 166, 247);
pub const GREEN: Color = Color::Rgb(166, 227, 161);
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

pub fn pane_title(focused: bool) -> Style {
    Style::default().fg(if focused { ACCENT } else { MUTED })
}

const PAPER_SIDE_SWITCH_KEY: &str = "Ctrl-x m";
const KEYCAP_PADDING: &str = " ";
const MIN_PADDED_PAPER_SIDE_WIDTH: u16 = 38;
const MIN_PADDED_PAPER_SIDE_HEIGHT: u16 = 15;
pub(crate) const CHAT_LABEL: &str = "Chat";
pub(crate) const NOTES_LABEL: &str = "Notes";
pub(crate) const PAPER_SIDE_SWITCH_WIDTH: u16 =
    (PAPER_SIDE_SWITCH_KEY.len() + 2 * KEYCAP_PADDING.len() + 1 + NOTES_LABEL.len()) as u16;

pub(crate) fn paper_side_content(area: Rect) -> Rect {
    if area.height >= MIN_PADDED_PAPER_SIDE_HEIGHT && area.width >= MIN_PADDED_PAPER_SIDE_WIDTH {
        area.inner(Margin::new(PANEL_PADDING, 1))
    } else {
        area
    }
}

/// Keep the destination visible when the pane is too narrow for the title and shortcut.
pub(crate) fn draw_paper_side_heading(
    frame: &mut Frame,
    area: Rect,
    title: &'static str,
    focused: bool,
    context: Option<Span<'_>>,
    destination: &'static str,
) {
    let mut label = Line::styled(title, pane_title(focused));
    let mut switch = Line::from(vec![
        keycap(PAPER_SIDE_SWITCH_KEY),
        Span::styled(format!(" {destination}"), text()),
    ]);
    if switch.width() > usize::from(area.width) {
        switch.spans[0] = keycap("^X m");
    }

    if switch.width() > usize::from(area.width) {
        frame.render_widget(label, area);
        return;
    }

    let switch_width = switch.width() as u16;
    let label_width = area.width.saturating_sub(switch_width + 1);
    if let Some(context) = context
        && label.width() + 2 + context.width() <= usize::from(label_width)
    {
        label.push_span("  ");
        label.push_span(context);
    }
    if label.width() <= usize::from(label_width) {
        frame.render_widget(label, area);
    }

    let switch_area = Rect {
        x: area.right() - switch_width,
        width: switch_width,
        ..area
    };
    frame.render_widget(switch, switch_area);
}

pub fn keycap(key: &str) -> Span<'static> {
    Span::styled(
        format!("{KEYCAP_PADDING}{key}{KEYCAP_PADDING}"),
        Style::default().fg(TEXT).bg(KEYCAP),
    )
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
