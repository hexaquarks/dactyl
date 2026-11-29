use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use crossterm::event::{self, Event};
use dactyl::workspace::Workspace;
use ratatui::DefaultTerminal;

const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(50);

fn main() -> io::Result<()> {
    let shutdown_requested = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    signal_hook::flag::register(
        signal_hook::consts::SIGTERM,
        Arc::clone(&shutdown_requested),
    )?;

    let mut workspace = Workspace::local()?;
    let session =
        ratatui::try_init().and_then(|terminal| run(terminal, &mut workspace, &shutdown_requested));
    let restored = ratatui::try_restore();

    session.and(restored)
}

fn run(
    mut terminal: DefaultTerminal,
    workspace: &mut Workspace,
    shutdown_requested: &AtomicBool,
) -> io::Result<()> {
    let mut redraw = true;

    while !shutdown_requested.load(Ordering::Relaxed) {
        if workspace.poll() || redraw {
            terminal.draw(|frame| workspace.draw(frame))?;
        }
        redraw = false;

        if !event::poll(EVENT_POLL_INTERVAL)? {
            continue;
        }

        match event::read()? {
            Event::Key(key) => {
                if workspace.handle_key(key).is_break() {
                    break;
                }

                redraw = true;
            }
            Event::Resize(_, _) => redraw = true,
            _ => {}
        }
    }

    Ok(())
}
