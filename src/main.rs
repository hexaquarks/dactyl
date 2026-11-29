use std::io;

use crossterm::event::{self, Event};
use dactyl::workspace::Workspace;
use ratatui::DefaultTerminal;

fn main() -> io::Result<()> {
    let session = ratatui::try_init().and_then(run);
    let restored = ratatui::try_restore();

    session.and(restored)
}

fn run(mut terminal: DefaultTerminal) -> io::Result<()> {
    let mut workspace = Workspace::default();

    loop {
        terminal.draw(|frame| workspace.draw(frame))?;

        if let Event::Key(key) = event::read()?
            && workspace.handle_key(key).is_break()
        {
            return Ok(());
        }
    }
}
