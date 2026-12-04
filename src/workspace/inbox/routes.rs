use crossterm::event::{KeyCode, MouseEvent};
use ratatui::layout::Rect;
use time::OffsetDateTime;

use crate::{
    arxiv::{CoverageCompletion, CoverageRequest},
    paper::Paper,
    workspace::{Focus, Workspace, navigation::ReaderOrigin, sidebar::Destination},
};

use super::{EventId, view::Command};

pub(in crate::workspace) struct InboxOpen {
    event: EventId,
    marked: bool,
}

impl Workspace {
    pub(in crate::workspace) fn inbox_screen(&self) -> bool {
        self.destination == Destination::Inbox && self.reader.is_none() && self.browse.is_none()
    }

    pub(in crate::workspace) fn inbox_has_focus(&self) -> bool {
        self.inbox_screen() && self.focus.get() == Focus::Content
    }

    pub(in crate::workspace) fn selected_inbox_paper(&self) -> Option<&Paper> {
        let event = self.inbox.state.event(self.inbox.view.selected()?)?;
        Some(&event.paper)
    }

    pub(in crate::workspace) fn show_inbox(&mut self) {
        if !self.prepare_paper_change() {
            return;
        }

        self.dashboard.queue.depart();
        self.project_ui.clear_feedback();
        self.browse = None;
        self.discovery.close_details();
        self.reader_origin = None;
        self.reset_reader();
        self.restore_inbox_origin();
        self.inbox.refresh(false);
    }

    pub(in crate::workspace) fn handle_inbox_key(&mut self, key: KeyCode) {
        if let Some(command) = self.inbox.view.key(key) {
            self.handle_inbox_command(command);
        }
    }

    pub(in crate::workspace) fn handle_inbox_mouse(
        &mut self,
        mouse: MouseEvent,
        content: Rect,
    ) -> bool {
        if !content.contains(ratatui::layout::Position::new(mouse.column, mouse.row)) {
            return false;
        }

        self.focus_pane(Focus::Content);
        if let Some(command) = self.inbox.view.mouse(mouse, content) {
            self.handle_inbox_command(command);
        }
        true
    }

    fn handle_inbox_command(&mut self, command: Command) {
        match command {
            Command::Filter => self.inbox.view.toggle_filter(&self.inbox.state),
            Command::Refresh => self.inbox.refresh(true),
            Command::Browse => self.browse_inbox_subjects(),
            Command::Open => {
                if let Some(id) = self.inbox.view.selected().cloned()
                    && let Some(event) = self.inbox.state.event(&id)
                {
                    self.open_inbox_paper(id, event.paper.clone());
                }
            }
            Command::ToggleRead => {
                if let Some(id) = self.inbox.view.selected().cloned()
                    && let Some(event) = self.inbox.state.event(&id)
                {
                    self.inbox.mark(id, !event.is_read());
                }
            }
            Command::Actions => self.open_actions(),
        }
    }

    pub(in crate::workspace) fn open_inbox_paper(&mut self, id: EventId, paper: Paper) {
        if !self.prepare_paper_change() {
            return;
        }

        self.inbox.view.pin(id.clone(), &self.inbox.state);
        let origin = ReaderOrigin::Inbox(InboxOpen {
            event: id,
            marked: false,
        });
        self.start_reader(paper, origin);
    }

    pub(in crate::workspace) fn inbox_reader_ready(&mut self) {
        let Some(open) = self
            .reader_origin
            .as_mut()
            .and_then(ReaderOrigin::inbox_open_mut)
        else {
            return;
        };
        if open.marked {
            return;
        }

        if self
            .inbox
            .state
            .event(&open.event)
            .is_some_and(|event| !event.is_read())
        {
            self.inbox.mark(open.event.clone(), true);
        }
        open.marked = true;
    }

    pub(in crate::workspace) fn restore_inbox_origin(&mut self) {
        self.inbox.view.unpin(&self.inbox.state);
        self.destination = Destination::Inbox;
        self.focus_pane(Focus::Content);
    }

    pub(in crate::workspace) fn observe_follow_changes(&mut self, previous: &[&'static str]) {
        let current = self.discovery.favorite_subjects();
        if current == previous {
            return;
        }

        let now = OffsetDateTime::now_utc();
        for code in previous.iter().filter(|code| !current.contains(code)) {
            self.inbox.following_changed((*code).into(), false, now);
        }
        for code in current.iter().filter(|code| !previous.contains(code)) {
            self.inbox.following_changed((*code).into(), true, now);
        }
    }

    pub fn take_inbox_request(&mut self) -> Option<CoverageRequest> {
        self.inbox.take_request()
    }

    pub fn finish_inbox_coverage(&mut self, completion: CoverageCompletion) -> bool {
        self.inbox.finish(completion)
    }
}
