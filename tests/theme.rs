use dactyl::theme;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
    widgets::{Paragraph, Widget},
};

#[test]
fn workspace_and_shortcuts_use_the_approved_palette() {
    assert_eq!(theme::text().bg, Some(Color::Rgb(21, 22, 28)));
    assert_eq!(theme::pane_title(true).fg, Some(Color::Rgb(143, 197, 232)));

    let mut buffer = Buffer::empty(Rect::new(0, 0, 30, 1));
    Paragraph::new(theme::shortcuts(&[("Ctrl+x", "Prefix")]))
        .style(Style::new().bg(theme::ELEVATED))
        .render(buffer.area, &mut buffer);

    assert_eq!(buffer[(1, 0)].symbol(), "C");
    assert_eq!(buffer[(1, 0)].bg, Color::Rgb(40, 42, 48));
    assert_eq!(buffer[(9, 0)].symbol(), "P");
    assert_eq!(buffer[(9, 0)].bg, Color::Rgb(24, 24, 37));
}
