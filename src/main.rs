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

    let session = ratatui::try_init().and_then(|terminal| run(terminal, &shutdown_requested));
    let restored = ratatui::try_restore();

    session.and(restored)
}

fn run(mut terminal: DefaultTerminal, shutdown_requested: &AtomicBool) -> io::Result<()> {
    let mut workspace = Workspace::default();
    terminal.draw(|frame| workspace.draw(frame))?;

    while !shutdown_requested.load(Ordering::Relaxed) {
        if !event::poll(EVENT_POLL_INTERVAL)? {
            continue;
        }

        if let Event::Key(key) = event::read()?
            && workspace.handle_key(key).is_break()
        {
            break;
        }

        terminal.draw(|frame| workspace.draw(frame))?;
    }

    Ok(())
}
