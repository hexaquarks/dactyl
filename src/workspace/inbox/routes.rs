use crossterm::event::{Event, KeyCode, MouseEvent};
use ratatui::{Frame, layout::Rect};

use crate::{
    arxiv::{CoverageCompletion, CoverageRequest},
    discovery::{ArrivalCompletion, ArrivalRequest, OpenAlexQuota},
    paper::Paper,
    scrollbar::is_wheel,
    workspace::{Focus, Workspace, navigation::ReaderOrigin, sidebar::Destination},
};

use super::{picker, preview, view::Command};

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
        self.browse = None;
        self.discovery.close_details();
        self.reader_origin = None;
        self.reset_reader();
        self.restore_inbox_origin();
        self.inbox.view.open(&self.inbox.state);
        self.inbox.acknowledge_visible_arrivals();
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
        let (handled, command) = self.inbox.view.mouse(mouse, content);
        if handled && !is_wheel(mouse) {
            self.focus_pane(Focus::Content);
        }
        if let Some(command) = command {
            self.handle_inbox_command(command);
        }
        handled
    }

    fn handle_inbox_command(&mut self, command: Command) {
        match command {
            Command::ToggleDay(date) => self.inbox.view.toggle_day(date, &self.inbox.state),
            Command::Subject => {
                let subjects = self.discovery.followed_subjects();
                let active = self.inbox.view.subject();
                self.inbox.view.picker = Some(picker::Picker::subjects(subjects, active));
            }
            Command::Jump => {
                let picker = picker::Picker::dates(self.inbox.view.dates());
                self.inbox.view.picker = Some(picker);
            }
            Command::Preview => {
                if let Some(paper) = self.selected_inbox_paper().cloned() {
                    self.inbox.view.preview_dialog = Some(preview::Dialog::new(paper));
                }
            }
            Command::Filter => self.inbox.view.toggle_filter(&self.inbox.state),
            Command::ShowMore(index) => self.inbox.view.show_more(index, &self.inbox.state),
            Command::Fetch(day) => self.inbox.load_more(day),
            Command::Refresh => self.inbox.refresh(true),
            Command::Browse => self.browse_inbox_subjects(),
            Command::Open => {
                if let Some(paper) = self.selected_inbox_paper().cloned() {
                    self.open_inbox_paper(paper);
                }
            }
            Command::ToggleRead => {
                if let Some(id) = self.inbox.view.selected().cloned() {
                    self.inbox.toggle_read(id);
                }
            }
            Command::Actions => self.open_actions(),
            Command::OpenQueue => self.open_selected_queue_entry(),
            Command::NextProblem => {
                let count = self.inbox.status().detail_count();
                self.inbox.view.next_problem(count);
            }
        }
    }

    pub(in crate::workspace) fn inbox_overlay_open(&self) -> bool {
        self.inbox.view.picker.is_some() || self.inbox.view.preview_dialog.is_some()
    }

    pub(in crate::workspace) fn draw_inbox_overlay(&self, frame: &mut Frame) {
        if let Some(picker) = &self.inbox.view.picker {
            picker.draw(frame);
            picker.hover_actions(frame, &self.hover.borrow());
        } else if let Some(dialog) = &self.inbox.view.preview_dialog {
            let panel = preview::Panel {
                preview: &self.discovery.preview,
                loading: &self.pdf_loading,
            };
            dialog.draw(
                frame,
                panel,
                self.dashboard.queue.contains(dialog.paper_id()),
            );
            dialog.hover_actions(frame, &self.hover.borrow());
            if self
                .selected_inbox_paper()
                .is_some_and(|paper| &paper.id == dialog.paper_id())
            {
                self.inbox
                    .view
                    .preload_previews(&self.inbox.state, &mut self.discovery.preview.borrow_mut());
            }
        }
    }

    pub(in crate::workspace) fn handle_inbox_overlay(&mut self, event: Event) -> bool {
        if let Some(dialog) = &mut self.inbox.view.preview_dialog {
            if self.dashboard.queue.contains(dialog.paper_id()) && dialog.opens_queue(&event) {
                let id = dialog.paper_id().clone();
                self.inbox.view.preview_dialog = None;
                self.open_queue_entry(id);
            } else if dialog.dismiss(event) {
                self.inbox.view.preview_dialog = None;
            }
            return true;
        }

        let Some(picker) = &mut self.inbox.view.picker else {
            return false;
        };

        match picker.handle(event) {
            picker::Result::Keep => return true,
            picker::Result::Close => {}
            picker::Result::Choose(picker::Choice::Subject(subject)) => {
                self.inbox.view.filter_subject(subject, &self.inbox.state);
            }
            picker::Result::Choose(picker::Choice::Date(date)) => {
                self.inbox.view.jump_to(date, &self.inbox.state);
            }
        }

        self.inbox.view.picker = None;
        true
    }

    fn open_inbox_paper(&mut self, paper: Paper) {
        if !self.prepare_paper_change() {
            return;
        }

        self.start_reader(paper, ReaderOrigin::Inbox);
    }

    pub(in crate::workspace) fn restore_inbox_origin(&mut self) {
        self.destination = Destination::Inbox;
        self.focus_pane(Focus::Content);
    }

    pub(in crate::workspace) fn observe_follow_changes(&mut self) {
        while let Some(subject) = self.discovery.take_follow_change() {
            self.inbox.following_changed(subject);
        }
    }

    pub fn update_inbox_quota(&mut self, quota: OpenAlexQuota) -> bool {
        self.inbox.update_quota(quota)
    }

    pub fn take_arrival_request(&mut self) -> Option<ArrivalRequest> {
        self.inbox.arrivals.take(&self.inbox.state)
    }

    pub fn take_arrival_cancellation(&mut self) -> bool {
        std::mem::take(&mut self.inbox.arrivals.cancel)
    }

    pub fn finish_arrivals(&mut self, completion: ArrivalCompletion) -> bool {
        self.inbox.finish_arrivals(completion)
    }

    pub fn take_inbox_request(&mut self) -> Option<CoverageRequest> {
        self.inbox.take_request()
    }

    pub fn take_inbox_cancellation(&mut self) -> Option<CoverageRequest> {
        self.inbox.take_cancellation()
    }

    pub fn finish_inbox_coverage(&mut self, completion: CoverageCompletion) -> bool {
        self.inbox.finish(completion)
    }
}
