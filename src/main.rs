use std::io;
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use crossterm::{
    SynchronizedUpdate,
    event::{
        self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, Event,
    },
    execute,
    terminal::{EnterAlternateScreen, enable_raw_mode},
};
use dactyl::{
    arxiv::{Client, Completion},
    notes_tools,
    workspace::{NotesRequest, Workspace},
};
use ratatui::DefaultTerminal;
use zeroize::Zeroize;

const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(50);
const GRAPHICS_POLL_INTERVAL: Duration = Duration::from_millis(8);
const ASSISTANT_REPLY_POLL_INTERVAL: Duration = Duration::from_millis(16);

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
    let input_mode = InputMode;
    let session = execute!(
        terminal.backend_mut(),
        EnableMouseCapture,
        EnableFocusChange
    )
    .and_then(|_| run_events(&mut terminal, workspace, shutdown_requested));
    drop(input_mode);
    let cleanup = workspace.stop_pdf_graphics(terminal.backend_mut());

    session.and(cleanup)
}

fn run_events(
    terminal: &mut DefaultTerminal,
    workspace: &mut Workspace,
    shutdown_requested: &AtomicBool,
) -> io::Result<()> {
    let arxiv = Client::start()?;
    let mut redraw = true;
    let mut bracketed_paste = false;
    let mut provider_paste_active = false;
    let mut discard_buffered_paste = false;

    loop {
        if shutdown_requested.swap(false, Ordering::Relaxed) {
            break;
        }

        let discovery_changed = update_discovery(workspace, &arxiv);
        redraw |= workspace.poll() || discovery_changed;
        let accepts_provider_paste = workspace.accepts_provider_paste();
        let provider_paste_ended = provider_paste_active && !accepts_provider_paste;
        provider_paste_active = accepts_provider_paste;

        // Wait for one idle poll before revealing chat. A credential paste may span multiple reads.
        if provider_paste_ended || discard_buffered_paste {
            discard_buffered_paste = event::poll(EVENT_POLL_INTERVAL)?;
        }

        if !discard_buffered_paste {
            update_bracketed_paste(terminal, workspace.accepts_paste(), &mut bracketed_paste)?;

            if redraw {
                io::stdout().sync_update(|_| -> io::Result<()> {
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

            if !event::poll(poll_interval)? {
                continue;
            }
        }

        match event::read()? {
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

        if let Some(request) = workspace.take_notes_request() {
            workspace.cancel_pending_input();
            let result =
                run_notes_tool(terminal, &request, &mut bracketed_paste, shutdown_requested)?;
            if result.is_err() {
                shutdown_requested.store(false, Ordering::Relaxed);
            }
            workspace.finish_notes_request(result);
            redraw = true;
        }
    }

    Ok(())
}

fn run_notes_tool(
    terminal: &mut DefaultTerminal,
    request: &NotesRequest,
    bracketed_paste: &mut bool,
    shutdown: &AtomicBool,
) -> io::Result<io::Result<()>> {
    let columns = terminal.size()?.width;
    disable_workspace_input(terminal.backend_mut())?;
    terminal.show_cursor()?;
    ratatui::try_restore()?;

    let result = run_with_terminal_input(request, columns, shutdown)?;
    enable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableFocusChange
    )?;
    terminal.clear()?;
    *bracketed_paste = false;

    Ok(result)
}

#[cfg(unix)]
fn run_with_terminal_input(
    request: &NotesRequest,
    columns: u16,
    shutdown: &AtomicBool,
) -> io::Result<io::Result<()>> {
    use std::fs::File;
    use std::io::IsTerminal;
    use std::os::fd::AsFd;

    use nix::sys::termios::{SetArg, tcgetattr, tcsetattr};

    let stdin = io::stdin();
    // Crossterm also uses the controlling terminal when stdin is redirected.
    let tty = if stdin.is_terminal() {
        None
    } else {
        Some(File::open("/dev/tty")?)
    };
    let (fd, input) = if let Some(tty) = &tty {
        (tty.as_fd(), tty.try_clone()?.into())
    } else {
        (stdin.as_fd(), Stdio::inherit())
    };

    let saved_mode = tcgetattr(fd)?;
    let result = notes_tools::run(request, columns, shutdown, input);

    // Restore the pre-child mode even if the child died before its own cleanup.
    tcsetattr(fd, SetArg::TCSANOW, &saved_mode)?;
    Ok(result)
}

#[cfg(not(unix))]
fn run_with_terminal_input(
    request: &NotesRequest,
    columns: u16,
    shutdown: &AtomicBool,
) -> io::Result<io::Result<()>> {
    Ok(notes_tools::run(
        request,
        columns,
        shutdown,
        Stdio::inherit(),
    ))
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

// Match Texo's terminal guard so signal shutdown, errors and unwinding restore input.
struct InputMode;

impl Drop for InputMode {
    fn drop(&mut self) {
        let _ = disable_workspace_input(&mut io::stdout());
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
