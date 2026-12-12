use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use crossterm::{
    SynchronizedUpdate,
    cursor::SetCursorStyle,
    event::{
        self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, Event, MouseEventKind,
    },
    execute,
};
use dactyl::{
    arxiv::{Client, Completion, CoverageCompletion, CoverageResult},
    workspace::Workspace,
};
use ratatui::DefaultTerminal;
use zeroize::Zeroize;

const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(50);
const GRAPHICS_POLL_INTERVAL: Duration = Duration::from_millis(8);
const ASSISTANT_REPLY_POLL_INTERVAL: Duration = Duration::from_millis(16);
const MAX_MOUSE_MOVE_BATCH: usize = 32;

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
    let arxiv = Client::start()?;
    let mut redraw = true;
    let mut bracketed_paste = false;
    let mut provider_paste_active = false;
    let mut discard_buffered_paste = false;
    let mut pending_event = None;

    loop {
        if shutdown_requested.swap(false, Ordering::Relaxed) {
            if workspace.flush_notes_before_quitting() {
                break;
            }

            redraw = true;
        }

        let discovery_changed = update_discovery(workspace, &arxiv);
        let inbox_changed = update_inbox(workspace, &arxiv);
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
                io::stdout().sync_update(|writer| -> io::Result<()> {
                    input_mode.update_cursor(writer, workspace.vim_insert_cursor())?;
                    terminal.draw(|frame| workspace.draw(frame))?;
                    workspace.flush_pdf_graphics(terminal.backend_mut())
                })??;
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

        match read_input(&mut pending_event)? {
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
            Event::FocusLost => {
                workspace.cancel_pending_input();
                redraw = true;
            }
            Event::Paste(mut text) if discard_buffered_paste => text.zeroize(),
            Event::Paste(text) => redraw |= workspace.handle_paste(text),
            Event::Resize(_, _) => redraw = true,
            _ => {}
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

fn update_discovery(workspace: &mut Workspace, arxiv: &Client) -> bool {
    let mut changed = false;
    if let Some(request) = workspace.take_discovery_update()
        && let Err(error) = arxiv.submit(request)
    {
        changed = workspace.finish_discovery(Completion {
            generation: error.0.generation,
            result: Err("arXiv request worker stopped".into()),
        });
    }

    while let Some(completion) = arxiv.try_completion() {
        changed |= workspace.finish_discovery(completion);
    }

    changed
}

fn update_inbox(workspace: &mut Workspace, arxiv: &Client) -> bool {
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
