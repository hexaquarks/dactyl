use ratatui::{Frame, layout::Rect};

use super::view::draw_empty_state;

pub(super) const TITLE: &str = "Saved papers";

pub(super) fn draw(frame: &mut Frame, area: Rect) {
    draw_empty_state(frame, area, "No saved papers");
}
