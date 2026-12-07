use std::{
    cell::RefCell,
    collections::HashMap,
    mem,
    time::{Duration, Instant},
};

use ratatui::{Frame, layout::Rect, style::Style, text::Line};

use crate::{paper::PaperId, theme};

const FRAMES: &[&str] = &["◐", "◓", "◑", "◒"];
// Leave the slot quiet while a warm disk thumbnail has time to decode.
const REVEAL_DELAY: Duration = Duration::from_millis(180);
const STEP_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Surface {
    Reader,
    Discover,
    Library,
    #[allow(dead_code, reason = "the Inbox caller lands separately")]
    Inbox,
}

#[derive(Default)]
pub(super) struct PdfLoading {
    frame: RefCell<LoadingFrame>,
}

#[derive(Default)]
struct LoadingFrame {
    now: Option<Instant>,
    next_redraw: Option<Instant>,
    visible: HashMap<(Surface, Option<PaperId>, Rect), Indicator>,
}

struct Indicator {
    seen: bool,
    step: Option<usize>,
    next_step: Instant,
}

impl PdfLoading {
    pub(super) fn needs_redraw(&self, now: Instant) -> bool {
        self.frame
            .borrow()
            .next_redraw
            .is_some_and(|next| now >= next)
    }

    pub(super) fn begin_frame(&self, now: Instant) {
        let mut state = self.frame.borrow_mut();
        state.now = Some(now);
        state.next_redraw = None;
    }

    pub(super) fn end_frame(&self) {
        // A worker may still be running when its slot disappears. Discard the
        // old timing so reopening or selecting another paper starts a new delay.
        self.frame
            .borrow_mut()
            .visible
            .retain(|_, indicator| mem::take(&mut indicator.seen));
    }

    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        surface: Surface,
        paper: &PaperId,
        label: Option<&str>,
    ) {
        if area.is_empty() {
            return;
        }

        let middle_row = area.y + (area.height - 1) / 2;
        if let Some(glyph) = self.glyph(surface, Some(paper), area, REVEAL_DELAY) {
            let spinner_area = Rect::new(area.x, middle_row, area.width, 1);
            let spinner = Line::styled(glyph, Style::new().fg(theme::ACCENT)).centered();
            frame.render_widget(spinner, spinner_area);
        }

        if let Some(label) = label
            && middle_row + 1 < area.bottom()
        {
            let label = Line::styled(label, theme::muted()).centered();
            if label.width() <= usize::from(area.width) {
                let label_area = Rect::new(area.x, middle_row + 1, area.width, 1);
                frame.render_widget(label, label_area);
            }
        }
    }

    #[allow(dead_code, reason = "the text loading callers land separately")]
    pub(super) fn text_glyph(&self, surface: Surface, area: Rect) -> &'static str {
        self.glyph(surface, None, area, Duration::ZERO)
            .expect("text loading has no reveal delay")
    }

    fn glyph(
        &self,
        surface: Surface,
        paper: Option<&PaperId>,
        area: Rect,
        delay: Duration,
    ) -> Option<&'static str> {
        let mut state = self.frame.borrow_mut();
        let now = state.now.expect("PDF loading frame started");

        let indicator = state
            .visible
            .entry((surface, paper.cloned(), area))
            .or_insert(Indicator {
                seen: false,
                step: None,
                next_step: now + delay,
            });
        indicator.seen = true;

        if now >= indicator.next_step {
            indicator.step = Some(indicator.step.map_or(0, |step| (step + 1) % FRAMES.len()));
            indicator.next_step = now + STEP_INTERVAL;
        }

        let step = indicator.step;
        let next = indicator.next_step;
        state.next_redraw = Some(state.next_redraw.map_or(next, |pending| pending.min(next)));

        step.map(|step| FRAMES[step])
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    const CENTER: (u16, u16) = (4, 2);

    #[test]
    fn a_fast_thumbnail_never_paints_a_spinner() {
        let loading = PdfLoading::default();
        let mut terminal = Terminal::new(TestBackend::new(9, 5)).unwrap();
        let now = Instant::now();
        let paper = PaperId::new("2501.00001", NonZeroU32::MIN);

        draw_loading(&loading, &mut terminal, now, &paper);
        assert_eq!(terminal.backend().buffer()[CENTER].symbol(), " ");

        loading.begin_frame(now + REVEAL_DELAY / 2);
        loading.end_frame();
        assert!(!loading.needs_redraw(now + REVEAL_DELAY));
    }

    #[test]
    fn a_visible_slow_thumbnail_animates_until_dismissed() {
        let loading = PdfLoading::default();
        let mut terminal = Terminal::new(TestBackend::new(9, 5)).unwrap();
        let now = Instant::now();
        let paper = PaperId::new("2501.00001", NonZeroU32::MIN);

        assert!(!loading.needs_redraw(now));
        draw_loading(&loading, &mut terminal, now, &paper);
        assert!(!loading.needs_redraw(now));

        let reveal = now + REVEAL_DELAY;
        assert!(loading.needs_redraw(reveal));
        draw_loading(&loading, &mut terminal, reveal, &paper);
        assert_eq!(terminal.backend().buffer()[CENTER].symbol(), FRAMES[0]);

        let next = reveal + STEP_INTERVAL;
        assert!(loading.needs_redraw(next));
        draw_loading(&loading, &mut terminal, next, &paper);
        assert_eq!(terminal.backend().buffer()[CENTER].symbol(), FRAMES[1]);

        loading.begin_frame(next);
        loading.end_frame();
        assert!(!loading.needs_redraw(next + STEP_INTERVAL));
    }

    #[test]
    fn selecting_another_paper_restarts_the_delay_in_the_same_slot() {
        let loading = PdfLoading::default();
        let mut terminal = Terminal::new(TestBackend::new(9, 5)).unwrap();
        let now = Instant::now();
        let first = PaperId::new("2501.00001", NonZeroU32::MIN);
        let second = PaperId::new("2501.00002", NonZeroU32::MIN);
        let switch_at = now + REVEAL_DELAY;

        draw_loading(&loading, &mut terminal, now, &first);
        draw_loading(&loading, &mut terminal, switch_at, &second);

        assert_eq!(terminal.backend().buffer()[CENTER].symbol(), " ");
        assert!(!loading.needs_redraw(switch_at));
        assert!(loading.needs_redraw(switch_at + REVEAL_DELAY));
    }

    #[test]
    fn text_loading_animates_immediately_and_stops_when_hidden() {
        let loading = PdfLoading::default();
        let area = Rect::new(0, 0, 20, 1);
        let now = Instant::now();

        loading.begin_frame(now);
        assert_eq!(loading.text_glyph(Surface::Discover, area), FRAMES[0]);
        loading.end_frame();

        let next = now + STEP_INTERVAL;
        assert!(loading.needs_redraw(next));
        loading.begin_frame(next);
        assert_eq!(loading.text_glyph(Surface::Discover, area), FRAMES[1]);
        assert_eq!(loading.text_glyph(Surface::Inbox, area), FRAMES[0]);
        loading.end_frame();

        loading.begin_frame(next);
        loading.end_frame();
        assert!(!loading.needs_redraw(next + STEP_INTERVAL));
    }

    fn draw_loading(
        loading: &PdfLoading,
        terminal: &mut Terminal<TestBackend>,
        now: Instant,
        paper: &PaperId,
    ) {
        loading.begin_frame(now);
        terminal
            .draw(|frame| loading.draw(frame, frame.area(), Surface::Library, paper, None))
            .unwrap();
        loading.end_frame();
    }
}
