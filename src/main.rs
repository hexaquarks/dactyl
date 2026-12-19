use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use crossterm::{
    cursor::SetCursorStyle,
    event::{
        self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, Event, MouseEvent, MouseEventKind,
    },
    execute,
};
use didakt::{
    arxiv::{CoverageCompletion, CoverageResult},
    discovery::{ArrivalCompletion, Client},
    workspace::Workspace,
};
use ratatui::{DefaultTerminal, layout::Rect};
use zeroize::Zeroize;

const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(50);
const GRAPHICS_POLL_INTERVAL: Duration = Duration::from_millis(8);
const ASSISTANT_REPLY_POLL_INTERVAL: Duration = Duration::from_millis(16);
const MAX_MOUSE_MOVE_BATCH: usize = 32;
// Allow a whole trackpad swipe and reversal in one frame when routing is cheap.
const MAX_WHEEL_BATCH: usize = 512;
const WHEEL_BATCH_BUDGET: Duration = Duration::from_millis(4);
const READER_BURST_GAP: Duration = Duration::from_millis(1);
const RAPID_TICK_INTERVAL: Duration = Duration::from_millis(30);
const RAPID_TICKS_PER_EXTRA_STEP: usize = 4;

fn main() -> io::Result<()> {
    let shutdown_requested = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(signal, Arc::clone(&shutdown_requested))?;
    }

    let mut workspace = Workspace::local()?;
    let session = ratatui::try_init().and_then(|terminal| {
        // Preserve the original terminal mode before a graphics probe can time out.
        workspace.detect_pdf_graphics();
        run(terminal, &mut workspace, &shutdown_requested)
    });
    let restored = ratatui::try_restore();

    session.and(restored)
}

fn run(
    mut terminal: DefaultTerminal,
    workspace: &mut Workspace,
    shutdown_requested: &AtomicBool,
) -> io::Result<()> {
    let mut input_mode = InputMode::default();
    let session = execute!(
        terminal.backend_mut(),
        EnableMouseCapture,
        EnableFocusChange
    )
    .and_then(|_| {
        run_events(
            &mut terminal,
            workspace,
            shutdown_requested,
            &mut input_mode,
        )
    });
    drop(input_mode);
    let cleanup = workspace.stop_pdf_graphics(terminal.backend_mut());

    workspace.finish_notes().and(session).and(cleanup)
}

fn run_events(
    terminal: &mut DefaultTerminal,
    workspace: &mut Workspace,
    shutdown_requested: &AtomicBool,
    input_mode: &mut InputMode,
) -> io::Result<()> {
    let discovery = workspace.discovery_client()?;
    let mut redraw = true;
    let mut bracketed_paste = false;
    let mut provider_paste_active = false;
    let mut discard_buffered_paste = false;
    let mut pending_event = None;
    let mut wheel = WheelSpeed::default();

    loop {
        if shutdown_requested.swap(false, Ordering::Relaxed) {
            if workspace.flush_notes_before_quitting() {
                break;
            }

            redraw = true;
        }

        let discovery_changed = update_discovery(workspace, &discovery);
        let inbox_changed = update_inbox(workspace, &discovery);
        redraw |= workspace.poll() || discovery_changed || inbox_changed;
        if workspace.quit_confirmed() {
            break;
        }
        let accepts_provider_paste = workspace.accepts_provider_paste();
        let provider_paste_ended = provider_paste_active && !accepts_provider_paste;
        provider_paste_active = accepts_provider_paste;

        // Wait for one idle poll before revealing chat. A credential paste may span multiple reads.
        if provider_paste_ended || discard_buffered_paste {
            discard_buffered_paste = pending_event.is_some() || event::poll(EVENT_POLL_INTERVAL)?;
        }

        if !discard_buffered_paste {
            update_bracketed_paste(terminal, workspace.accepts_paste(), &mut bracketed_paste)?;

            if redraw {
                workspace.draw_synchronized(&mut io::stdout(), |workspace, writer| {
                    input_mode.update_cursor(writer, workspace.vim_insert_cursor())?;
                    terminal.draw(|frame| workspace.draw(frame))?;
                    workspace.flush_pdf_graphics(terminal.backend_mut())
                })?;
                workspace.record_pdf_presentation();
                redraw = false;
            }

            if workspace.recover_pdf_uploads(terminal.backend_mut())? {
                redraw = true;
                continue;
            }

            let poll_interval = if workspace.pdf_graphics_pending() {
                GRAPHICS_POLL_INTERVAL
            } else if workspace.assistant_reply_pending() {
                // Reply deltas arrive independently of terminal input.
                ASSISTANT_REPLY_POLL_INTERVAL
            } else {
                EVENT_POLL_INTERVAL
            };

            // Leave typeahead in the terminal until the save returns to chat or shows an error.
            if workspace.saving_chat_model() {
                std::thread::sleep(poll_interval);
                continue;
            }

            if pending_event.is_none() && !event::poll(poll_interval)? {
                continue;
            }
        }

        let input = read_input(&mut pending_event)?;
        if let Event::Mouse(mouse) = input
            && plain_wheel(mouse)
        {
            let screen = terminal.get_frame().area();
            redraw |= wheel.scroll_batch(workspace, screen, mouse, &mut pending_event)?;
            continue;
        }

        wheel = WheelSpeed::default();
        match input {
            Event::Key(key) => {
                if workspace.handle_key(key).is_break() {
                    break;
                }

                redraw = true;
            }
            Event::Mouse(mouse) => {
                let screen = terminal.get_frame().area();
                redraw |= workspace.handle_mouse(mouse, screen);
                if workspace.quit_confirmed() {
                    break;
                }
            }
            Event::FocusGained => workspace.set_terminal_focus(true),
            Event::FocusLost => {
                workspace.set_terminal_focus(false);
                workspace.cancel_pending_input();
                redraw = true;
            }
            Event::Paste(mut text) if discard_buffered_paste => text.zeroize(),
            Event::Paste(text) => redraw |= workspace.handle_paste(text),
            Event::Resize(_, _) => redraw = true,
        }
    }

    Ok(())
}

fn read_input(pending: &mut Option<Event>) -> io::Result<Event> {
    let input = match pending.take() {
        Some(input) => input,
        None => event::read()?,
    };
    let Event::Mouse(mut mouse) = input else {
        return Ok(input);
    };
    if mouse.kind != MouseEventKind::Moved {
        return Ok(Event::Mouse(mouse));
    }

    // Keep only the latest position in a burst and leave clicks, drags and keys in order.
    for _ in 1..MAX_MOUSE_MOVE_BATCH {
        if !event::poll(Duration::ZERO)? {
            break;
        }
        match event::read()? {
            Event::Mouse(next) if next.kind == MouseEventKind::Moved => mouse = next,
            next => {
                *pending = Some(next);
                break;
            }
        }
    }

    Ok(Event::Mouse(mouse))
}

fn plain_wheel(mouse: MouseEvent) -> bool {
    mouse.modifiers.is_empty()
        && matches!(
            mouse.kind,
            MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        )
}

fn shares_wheel_frame(mouse: MouseEvent) -> bool {
    // Keep hover current while the pointer drifts during a swipe. A click or
    // drag needs the refreshed hit areas, so it must start a new frame.
    plain_wheel(mouse) || (mouse.kind == MouseEventKind::Moved && mouse.modifiers.is_empty())
}

#[derive(Default)]
struct WheelSpeed {
    previous: Option<(MouseEvent, Instant)>,
    rapid_ticks: usize,
}

impl WheelSpeed {
    fn extra_step(&mut self, mouse: MouseEvent, now: Instant) -> bool {
        // A matching cell and direction keep speed from carrying across panes or reversals.
        let sustained = self.previous.is_some_and(|(previous, time)| {
            previous == mouse && now.duration_since(time) <= RAPID_TICK_INTERVAL
        });
        self.previous = Some((mouse, now));

        if !sustained {
            self.rapid_ticks = 0;
            return false;
        }

        self.rapid_ticks += 1;
        if self.rapid_ticks == RAPID_TICKS_PER_EXTRA_STEP {
            self.rapid_ticks = 0;
            return true;
        }

        false
    }

    fn scroll_batch(
        &mut self,
        workspace: &mut Workspace,
        screen: Rect,
        mouse: MouseEvent,
        pending: &mut Option<Event>,
    ) -> io::Result<bool> {
        let start = Instant::now();
        let mut reader_burst = workspace.over_reader(mouse, screen);
        let mut redraw = workspace.handle_mouse(mouse, screen);

        // Crossterm has no arrival timestamps. Draining queued reports quickly says
        // nothing about swipe speed, so only time individually delivered ticks.
        if !event::poll(Duration::ZERO)? {
            // Each reader report moves one step, whether delivered alone or in a burst.
            if reader_burst {
                *self = Self::default();
            } else if self.extra_step(mouse, start) {
                redraw |= workspace.handle_mouse(mouse, screen);
            }

            return Ok(redraw);
        }

        *self = Self::default();
        for _ in 1..MAX_WHEEL_BATCH {
            // Reader ticks use the drawn pane and can drain the bounded queue
            // even if this thread was briefly descheduled. Other routes rebuild layout.
            if !reader_burst && start.elapsed() >= WHEEL_BATCH_BUDGET {
                break;
            }

            let next = match event::read()? {
                Event::Mouse(next) if shares_wheel_frame(next) => next,
                next => {
                    // Refresh hit targets before processing a click, drag or other input.
                    *pending = Some(next);
                    break;
                }
            };
            reader_burst = reader_burst && workspace.over_reader(next, screen);
            redraw |= workspace.handle_mouse(next, screen);

            // A terminal can split a single swipe across writes. Only bridge short
            // gaps once a burst is underway, within the existing frame budget.
            let wait = if reader_burst {
                READER_BURST_GAP.min(WHEEL_BATCH_BUDGET.saturating_sub(start.elapsed()))
            } else {
                Duration::ZERO
            };

            if !event::poll(wait)? {
                break;
            }
        }

        Ok(redraw)
    }
}

fn update_bracketed_paste(
    terminal: &mut DefaultTerminal,
    enable: bool,
    enabled: &mut bool,
) -> io::Result<()> {
    if enable == *enabled {
        return Ok(());
    }

    if enable {
        execute!(terminal.backend_mut(), EnableBracketedPaste)?;
    } else {
        execute!(terminal.backend_mut(), DisableBracketedPaste)?;
    }
    *enabled = enable;

    Ok(())
}

fn update_discovery(workspace: &mut Workspace, client: &Client) -> bool {
    // Filling a newly exposed tail can start between frames without user input.
    let request = workspace.take_discovery_update();
    let mut changed = request.is_some();
    if let Some(request) = request
        && let Err(completion) = client.submit(request)
    {
        workspace.finish_discovery(completion);
    }

    while let Some(completion) = client.try_completion() {
        changed |= workspace.finish_discovery(completion);
    }

    changed
}

fn update_inbox(workspace: &mut Workspace, client: &Client) -> bool {
    let arrivals = update_arrivals(workspace, client);
    update_coverage(workspace, client.arxiv()) || arrivals
}

fn update_arrivals(workspace: &mut Workspace, client: &Client) -> bool {
    if workspace.take_arrival_cancellation() {
        client.cancel_arrivals();
    }

    let mut changed = workspace.update_inbox_quota(client.openalex_quota());
    while let Some(completion) = client.try_arrivals() {
        changed |= workspace.finish_arrivals(completion);
    }

    if let Some(request) = workspace.take_arrival_request() {
        let generation = request.generation;
        if let Err(error) = client.submit_arrivals(request) {
            changed |= workspace.finish_arrivals(ArrivalCompletion {
                generation,
                result: Err(error),
            });
        }
    }

    changed
}

fn update_coverage(workspace: &mut Workspace, arxiv: &didakt::arxiv::Client) -> bool {
    let mut changed = false;
    while let Some(request) = workspace.take_inbox_cancellation() {
        let _ = arxiv.cancel_coverage(request);
    }

    while let Some(request) = workspace.take_inbox_request() {
        if let Err(error) = arxiv.submit_coverage(request.clone()) {
            changed |= workspace.finish_inbox_coverage(CoverageCompletion {
                request,
                result: CoverageResult::Failed(error.to_string()),
            });
        }
    }

    while let Some(completion) = arxiv.try_coverage_completion() {
        changed |= workspace.finish_inbox_coverage(completion);
    }

    changed
}

// Match Texo's terminal guard so signal shutdown, errors and unwinding restore input.
#[derive(Default)]
struct InputMode {
    insert_cursor: bool,
}

impl InputMode {
    fn update_cursor(&mut self, writer: &mut impl io::Write, insert: bool) -> io::Result<()> {
        if insert == self.insert_cursor {
            return Ok(());
        }

        let shape = if insert {
            SetCursorStyle::SteadyBar
        } else {
            SetCursorStyle::DefaultUserShape
        };
        execute!(writer, shape)?;
        self.insert_cursor = insert;
        Ok(())
    }
}

impl Drop for InputMode {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        let _ = self.update_cursor(&mut stdout, false);
        let _ = disable_workspace_input(&mut stdout);
    }
}

fn disable_workspace_input(writer: &mut impl io::Write) -> io::Result<()> {
    execute!(
        writer,
        DisableMouseCapture,
        DisableFocusChange,
        DisableBracketedPaste
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyModifiers, MouseButton};

    fn wheel_down() -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 20,
            row: 8,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn rapid_wheel_adds_one_step_per_four_intervals_without_ramping_further() {
        let mut speed = WheelSpeed::default();
        let mut now = Instant::now();
        let mouse = wheel_down();

        assert!(!speed.extra_step(mouse, now));
        for tick in 1..=40 {
            now += Duration::from_millis(10);
            assert_eq!(speed.extra_step(mouse, now), tick % 4 == 0);
        }
    }

    #[test]
    fn a_pause_reversal_or_new_cell_starts_at_normal_speed() {
        let mouse = wheel_down();
        let reverse = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            ..mouse
        };
        let other_pane = MouseEvent {
            column: 80,
            ..mouse
        };

        for next in [mouse, reverse, other_pane] {
            let mut speed = WheelSpeed::default();
            let now = Instant::now();
            for _ in 0..RAPID_TICKS_PER_EXTRA_STEP {
                assert!(!speed.extra_step(mouse, now));
            }

            let pause = if next == mouse {
                Duration::from_millis(100)
            } else {
                Duration::ZERO
            };
            assert!(!speed.extra_step(next, now + pause));
        }
    }

    #[test]
    fn pointer_drift_can_share_a_wheel_frame_but_button_events_cannot() {
        let mut mouse = wheel_down();
        mouse.kind = MouseEventKind::Moved;
        assert!(shares_wheel_frame(mouse));

        let button = MouseButton::Left;
        for kind in [
            MouseEventKind::Down(button),
            MouseEventKind::Drag(button),
            MouseEventKind::Up(button),
        ] {
            mouse.kind = kind;
            assert!(!shares_wheel_frame(mouse));
        }
    }

    #[test]
    fn both_pan_directions_share_a_frame_with_vertical_scroll() {
        for kind in [MouseEventKind::ScrollLeft, MouseEventKind::ScrollRight] {
            let pan = MouseEvent {
                kind,
                ..wheel_down()
            };

            assert!(plain_wheel(pan));
            assert!(shares_wheel_frame(pan));
        }
    }

    #[test]
    fn control_wheel_zoom_is_never_batched() {
        let zoom = MouseEvent {
            modifiers: KeyModifiers::CONTROL,
            ..wheel_down()
        };

        assert!(!plain_wheel(zoom));
        assert!(!shares_wheel_frame(zoom));
    }
}
