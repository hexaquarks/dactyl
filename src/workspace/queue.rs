use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
};
use time::OffsetDateTime;

use crate::{
    library::{SaveOutcome, SavedPapers},
    paper::{Paper, PaperId},
    scrollbar::{ListScroll, Scroll, clamp_selection},
    theme,
};

use super::{
    Focus, Workspace,
    actions::Source,
    input::{is_list_navigation, move_list_selection},
    keybindings::REMOVE_PAPER_KEY,
    navigation::ReaderOrigin,
    queue_worker::{QueueDetails, QueueJob, QueueReply},
    research::{MoveDirection, QueueOutcome, QueueUndo, ReadingQueue},
    sidebar::Destination,
    view::below_header,
};

mod rows;

pub(super) const TITLE: &str = "Reading queue";

const HEADING_ROWS: u16 = 2;

#[derive(Default)]
pub(super) struct QueueView {
    queue: ReadingQueue,
    details: HashMap<PaperId, QueueDetails>,
    paper_ids: Vec<PaperId>,
    reading_count: usize,
    repeated_titles: HashSet<String>,
    selected: usize,
    undo: Option<(QueueUndo, PaperId)>,
    restore_selection: Option<PaperId>,
    offer_undo: bool,
    retry: Option<QueueJob>,
    open_retries: HashMap<PaperId, OffsetDateTime>,
    notice: Option<String>,
    add_retries: HashMap<PaperId, (&'static str, QueueJob)>,
    adding: HashSet<PaperId>,
    working: bool,
    loading: bool,
    geometry: RefCell<Geometry>,
}

#[derive(Default)]
struct Geometry {
    hits: Vec<super::library::row::Hit>,
    pinned_count: usize,
    scroll: ListScroll,
}

pub(super) enum Action {
    Open(PaperId),
    Saved,
    Work(QueueJob),
}

fn repeated_reading_titles(saved: &SavedPapers, reading: &[PaperId]) -> HashSet<String> {
    let mut repeated = HashSet::new();
    if reading.len() < 2 {
        return repeated;
    }

    let ids: HashSet<_> = reading.iter().collect();
    let mut seen = HashSet::new();
    for entry in saved.entries() {
        let paper = &entry.paper;
        if ids.contains(&paper.id) && !seen.insert(&paper.title) {
            repeated.insert(paper.title.clone());
        }
    }

    repeated
}

impl QueueView {
    pub(super) fn up_next_count(&self) -> usize {
        self.queue.up_next().len()
    }

    pub(super) fn selected_id(&self) -> Option<&PaperId> {
        self.paper_ids.get(self.selected)
    }

    pub(super) fn select(&mut self, id: PaperId) {
        self.geometry.get_mut().scroll.reveal_selection();
        if let Some(index) = self.paper_ids.iter().position(|entry| *entry == id) {
            self.selected = index;
        } else {
            self.restore_selection = Some(id);
        }
    }

    pub(super) fn contains(&self, id: &PaperId) -> bool {
        self.queue.reading().iter().any(|entry| entry.id == *id)
            || self.queue.up_next().iter().any(|entry| entry.id == *id)
    }

    pub(super) fn is_up_next(&self, id: &PaperId) -> bool {
        self.queue.up_next().iter().any(|entry| entry.id == *id)
    }

    pub(super) fn is_finished(&self, id: &PaperId) -> bool {
        self.queue.is_finished(id)
    }

    pub(super) fn depart(&mut self) {
        self.offer_undo = false;
        self.undo = None;
        self.restore_selection = None;
        self.geometry.get_mut().clear();
    }

    pub(super) fn reconcile(&mut self, saved: &SavedPapers) {
        let previous = self
            .restore_selection
            .take()
            .or_else(|| self.selected_id().cloned());

        let is_saved = |id: &&PaperId| saved.position(id).is_some();
        self.paper_ids = self
            .queue
            .reading()
            .iter()
            .map(|paper| &paper.id)
            .filter(is_saved)
            .cloned()
            .collect();
        self.reading_count = self.paper_ids.len();
        self.repeated_titles = repeated_reading_titles(saved, &self.paper_ids);

        self.paper_ids.extend(
            self.queue
                .up_next()
                .iter()
                .map(|paper| &paper.id)
                .filter(is_saved)
                .cloned(),
        );

        let retained = previous
            .as_ref()
            .and_then(|id| self.paper_ids.iter().position(|entry| entry == id));
        if retained.is_none() {
            self.geometry.get_mut().scroll.reveal_selection();
        }
        self.selected =
            retained.unwrap_or_else(|| self.selected.min(self.paper_ids.len().saturating_sub(1)));
    }

    pub(super) fn begin(&mut self, job: &QueueJob) -> bool {
        match job {
            QueueJob::Opened(..) => true,
            QueueJob::SaveAndAdd { paper, .. } => self.adding.insert(paper.id.clone()),
            QueueJob::Refresh if !self.loading => {
                self.loading = true;
                if matches!(self.retry, Some(QueueJob::Refresh)) {
                    self.retry = None;
                    self.notice = None;
                }
                true
            }
            QueueJob::Refresh => false,
            _ if self.working => false,
            _ => {
                self.working = true;
                self.offer_undo = matches!(job, QueueJob::Finish(_) | QueueJob::Remove(_));
                true
            }
        }
    }

    pub(super) fn finish(&mut self, reply: QueueReply) -> Option<SaveOutcome> {
        let add = reply.job.add_target();
        if let Some(id) = add {
            self.adding.remove(id);
            if let Err(error) = &reply.result {
                let message = if reply.saved.is_some() {
                    "Bookmarked. Couldn’t add to queue. Retry."
                } else if error.kind() == std::io::ErrorKind::NotFound {
                    "Paper removed from Library. Retry."
                } else {
                    "Could not bookmark paper. Retry."
                };

                self.add_retries
                    .insert(id.clone(), (message, reply.job.clone()));
            } else {
                self.add_retries.remove(id);
            }
        }
        let is_add = add.is_some();
        let is_open = if let QueueJob::Opened(id, at) = &reply.job {
            if reply.result.is_err() {
                let pending = self.open_retries.entry(id.clone()).or_insert(*at);
                *pending = (*pending).max(*at);
            } else if self
                .open_retries
                .get(id)
                .is_some_and(|pending| pending <= at)
            {
                self.open_retries.remove(id);
            }
            true
        } else {
            false
        };
        let is_refresh = matches!(reply.job, QueueJob::Refresh);
        if is_refresh {
            self.loading = false;
        } else if !is_open && !is_add {
            self.working = false;
            self.retry = None;
            self.notice = None;
        }

        let snapshot = match reply.result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                if !is_open && !is_add {
                    self.notice = Some(match reply.job {
                        QueueJob::Refresh => format!("Could not load reading queue: {error}"),
                        _ => format!("Could not update reading queue: {error}"),
                    });
                    self.retry = Some(reply.job);
                }
                return reply.saved;
            }
        };

        if is_open && matches!(self.retry, Some(QueueJob::Refresh)) {
            self.retry = None;
            self.notice = None;
        }

        if let Some(id) = reply.job.add_target()
            && let Some(pending) = self.open_retries.get(id)
            && snapshot
                .queue
                .reading()
                .iter()
                .any(|entry| &entry.id == id && entry.last_opened >= *pending)
        {
            self.open_retries.remove(id);
        }

        self.queue = snapshot.queue;
        self.details = snapshot.details;
        match snapshot.outcome {
            QueueOutcome::UndoAvailable(token) => {
                if self.offer_undo
                    && let QueueJob::Finish(id) | QueueJob::Remove(id) = reply.job
                {
                    self.undo = Some((token, id));
                }
            }
            QueueOutcome::Conflict => {
                self.undo = None;
                self.notice = Some("Queue changed. Review queue.".into());
            }
            QueueOutcome::Changed => {
                if matches!(reply.job, QueueJob::Undo(_)) {
                    self.restore_selection = self.undo.take().map(|(_, id)| id);
                } else {
                    self.undo = None;
                }
            }
            QueueOutcome::Unchanged => {}
        }

        reply.saved
    }

    pub(super) fn add_notice(&self, id: &PaperId) -> Option<&str> {
        if self.adding.contains(id) {
            return Some("Adding to reading queue…");
        }

        self.add_retries.get(id).map(|(feedback, _)| *feedback)
    }

    pub(super) fn retry_opened(&self, id: &PaperId) -> Option<QueueJob> {
        self.open_retries
            .get(id)
            .map(|at| QueueJob::Opened(id.clone(), *at))
    }

    pub(super) fn retry_add(&self, id: &PaperId) -> Option<QueueJob> {
        self.add_retries.get(id).map(|(_, job)| job.clone())
    }

    pub(super) fn retry(&self) -> Option<QueueJob> {
        if self.working {
            return None;
        }

        if let Some(retry) = self
            .retry
            .as_ref()
            .filter(|job| !matches!(job, QueueJob::Refresh))
        {
            return Some(retry.clone());
        }
        let pending_open = self
            .selected_id()
            .and_then(|id| self.open_retries.get_key_value(id))
            .or_else(|| self.open_retries.iter().max_by_key(|(id, at)| (**at, *id)));
        if let Some((id, at)) = pending_open {
            // An open can be recorded as soon as the worker finishes an existing refresh.
            return Some(QueueJob::Opened(id.clone(), *at));
        }

        (!self.loading).then(|| self.retry.clone()).flatten()
    }

    pub(super) fn move_available(&self, id: &PaperId, direction: MoveDirection) -> bool {
        let pending = self.queue.up_next();
        let Some(index) = pending.iter().position(|paper| paper.id == *id) else {
            return false;
        };

        match direction {
            MoveDirection::Earlier => index > 0,
            MoveDirection::Later => index + 1 < pending.len(),
        }
    }

    pub(super) fn key(&mut self, key: KeyCode) -> Option<Action> {
        if key == KeyCode::Char('r') {
            return self.retry().or(Some(QueueJob::Refresh)).map(Action::Work);
        }
        if key == KeyCode::Char('u') {
            return self
                .undo
                .as_ref()
                .map(|(token, _)| Action::Work(QueueJob::Undo(token.clone())));
        }

        let Some(id) = self.selected_id() else {
            return (key == KeyCode::Enter && self.can_browse_saved()).then_some(Action::Saved);
        };
        let command = match key {
            KeyCode::Enter => return Some(Action::Open(id.clone())),
            KeyCode::Char('F') => QueueJob::Finish(id.clone()),
            KeyCode::Char(REMOVE_PAPER_KEY) => QueueJob::Remove(id.clone()),
            _ => {
                let geometry = self.geometry.get_mut();
                if key == KeyCode::End {
                    geometry.scroll.reveal_end();
                } else if is_list_navigation(key) {
                    geometry.scroll.reveal_selection();
                }

                let visible = geometry.hits.len().saturating_sub(geometry.pinned_count);
                self.selected =
                    move_list_selection(key, self.selected, self.paper_ids.len(), visible);
                return None;
            }
        };
        Some(Action::Work(command))
    }

    pub(super) fn cancel_drag(&mut self) {
        self.geometry.get_mut().scroll.cancel_drag();
    }

    /// Select the clicked row and report whether the pointer hit its Notes link.
    pub(super) fn click(&mut self, point: Position) -> bool {
        let geometry = self.geometry.get_mut();
        let Some(hit) = geometry.hits.iter().find(|hit| hit.area.contains(point)) else {
            return false;
        };

        self.selected = hit.index;
        geometry.scroll.reveal_selection();
        hit.notes.is_some_and(|area| area.contains(point))
    }

    pub(super) fn has_retry(&self) -> bool {
        self.retry.is_some() || !self.open_retries.is_empty()
    }

    pub(super) fn has_undo(&self) -> bool {
        self.undo.is_some()
    }

    pub(super) fn can_browse_saved(&self) -> bool {
        self.paper_ids.is_empty() && !self.loading && !self.has_retry()
    }

    pub(super) fn scroll(&mut self, mouse: MouseEvent) -> bool {
        let scroll = &mut self.geometry.get_mut().scroll;
        if scroll.wheel(mouse) {
            return true;
        }
        match scroll.mouse(mouse) {
            Some(Scroll::To(window)) => self.selected = clamp_selection(self.selected, &window),
            Some(Scroll::Consumed) => {}
            None => return false,
        }
        true
    }

    fn visible_notice(&self) -> Option<&str> {
        // Returning from the reader can fail a refresh before the next draw.
        // Match Retry, which records pending opens ahead of a refresh.
        let refresh_failed = matches!(self.retry, Some(QueueJob::Refresh));
        if !self.open_retries.is_empty() && (self.notice.is_none() || refresh_failed) {
            return Some("Could not record successful open");
        }

        self.notice.as_deref()
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, workspace: &Workspace, focused: bool) {
        let mut geometry = self.geometry.borrow_mut();
        geometry.hits.clear();
        if area.is_empty() {
            geometry.clear();
            return;
        }

        let title = Line::styled(TITLE, theme::page_title(focused));
        frame.render_widget(Destination::ReadingQueue.heading(title, area.width), area);
        let heading_rows = if area.height > HEADING_ROWS {
            HEADING_ROWS
        } else {
            1
        };
        let content = below_header(area, heading_rows);
        let notice = self
            .visible_notice()
            .or_else(|| workspace.project_ui.feedback());
        let notice_rows = u16::from(notice.is_some() && content.height >= 2);
        let list = Rect {
            height: content.height.saturating_sub(notice_rows),
            ..content
        };
        if let Some(message) = notice
            && notice_rows > 0
        {
            let notice_area = Rect::new(content.x, list.bottom(), content.width, notice_rows);
            let style = if self.retry.is_some() || !self.open_retries.is_empty() {
                theme::muted().fg(theme::ERROR)
            } else {
                theme::muted()
            };
            frame.render_widget(Line::styled(message, style), notice_area);
        }

        if self.paper_ids.is_empty() {
            geometry.scroll.clear_geometry();
            let message = if self.loading {
                "Loading reading queue…"
            } else if self.retry.is_some() {
                "Reading queue unavailable"
            } else {
                "No papers in the reading queue"
            };
            let style = if self.retry.is_some() {
                theme::muted().fg(theme::ERROR)
            } else {
                theme::muted()
            };
            frame.render_widget(Line::styled(message, style), list);
            return;
        }

        self.draw_rows(frame, list, workspace, focused, &mut geometry);
    }
}

impl Geometry {
    fn clear(&mut self) {
        self.hits.clear();
        self.scroll.cancel_drag();
        self.scroll.clear_geometry();
    }
}

impl Workspace {
    pub(super) fn save_and_queue(&mut self, paper: Paper, opened_at: Option<OffsetDateTime>) {
        self.queue_with_current_reader(QueueJob::SaveAndAdd {
            paper: Box::new(paper),
            opened_at,
            initial_position: None,
        });
    }

    pub(super) fn retry_queue_add(&mut self, id: &PaperId) {
        if let Some(job) = self.dashboard.queue.retry_add(id) {
            self.queue_with_current_reader(job);
        }
    }

    fn queue_with_current_reader(&mut self, mut job: QueueJob) {
        if let QueueJob::SaveAndAdd {
            paper,
            opened_at,
            initial_position,
        } = &mut job
            && let Some(reader) = self.reader.as_ref()
            && reader.paper.id == paper.id
            && reader.document().is_some()
        {
            // Shortcut Browse leaves its reader and displayed position available.
            *opened_at = reader.opened_at.or(*opened_at);
            if let Some(displayed) = self.graphics.borrow().displayed_resume_position() {
                *initial_position = Some(displayed);
            }
        }

        self.dashboard.queue_job(job);
    }

    pub(super) fn on_reading_queue(&self) -> bool {
        self.destination == super::sidebar::Destination::ReadingQueue
            && self.reader.is_none()
            && self.browse.is_none()
    }

    pub(super) fn queue_has_focus(&self) -> bool {
        self.on_reading_queue() && self.focus.get() == Focus::Content
    }

    pub(super) fn queue_shortcut_target(&self) -> Option<&PaperId> {
        if self.focus.get() != Focus::Content {
            return None;
        }

        self.content_queue_target()
    }

    pub(super) fn content_queue_target(&self) -> Option<&PaperId> {
        // The abstract still belongs to the selected paper, even though its
        // other actions are hidden while reading the abstract.
        let paper = if self.browse.is_some() {
            if !self.discovery.paper_has_focus() {
                return None;
            }
            self.discovery.selected_paper()?
        } else {
            let (paper, source) = self.action_target_for(Focus::Content)?;
            match source {
                Source::ReadingQueue => return None,
                Source::ProjectPapers if self.destination == Destination::ManageProjects => {
                    return None;
                }
                Source::ReaderPdf
                    if self.evidence_target().is_some()
                        || matches!(self.reader_origin, Some(ReaderOrigin::ReadingQueue(_))) =>
                {
                    return None;
                }
                _ => paper,
            }
        };

        self.dashboard
            .queue
            .contains(&paper.id)
            .then_some(&paper.id)
    }

    pub(super) fn open_selected_queue_entry(&mut self) {
        if let Some(id) = self.queue_shortcut_target().cloned() {
            self.open_queue_entry(id);
        }
    }

    pub(super) fn open_queue_entry(&mut self, id: PaperId) {
        if self.show_reading_queue() {
            self.dashboard.queue.select(id);
        }
    }

    pub(super) fn show_reading_queue(&mut self) -> bool {
        if !self.prepare_paper_change() {
            return false;
        }

        self.dismiss_browse();
        self.reader_origin = None;
        self.reset_reader();
        self.destination = super::sidebar::Destination::ReadingQueue;
        self.dashboard.queue_job(QueueJob::Refresh);
        self.focus_pane(Focus::Content);
        true
    }

    pub(super) fn apply_queue_action(&mut self, action: Option<Action>) {
        match action {
            Some(Action::Open(id)) => {
                let paper = self
                    .dashboard
                    .saved()
                    .entries()
                    .iter()
                    .find(|entry| entry.paper.id == id)
                    .map(|entry| entry.paper.clone());
                if let Some(paper) = paper
                    && self.prepare_paper_change()
                {
                    self.dashboard.queue.depart();
                    self.start_reader(paper, super::navigation::ReaderOrigin::ReadingQueue(id));
                }
            }
            Some(Action::Saved) => {
                self.show_saved_papers();
            }
            Some(Action::Work(job)) => self.dashboard.queue_job(job),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io, num::NonZeroU32};

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn late_refresh_failure_keeps_the_open_retry_visible_on_the_first_draw() {
        let mut queue = QueueView::default();
        let id = PaperId::new("2601.12345", NonZeroU32::MIN);
        let opened = QueueJob::Opened(id.clone(), OffsetDateTime::UNIX_EPOCH);

        for job in [opened, QueueJob::Refresh] {
            assert!(queue.begin(&job));
            queue.finish(QueueReply {
                job,
                saved: None,
                result: Err(io::Error::other("invalid queue")),
            });
        }

        let workspace = Workspace::default();
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| queue.draw(frame, frame.area(), &workspace, true))
            .unwrap();

        let screen = terminal.backend().to_string();
        assert!(
            screen.contains("Could not record successful open"),
            "{screen}"
        );
        assert!(matches!(queue.retry(), Some(QueueJob::Opened(paper, _)) if paper == id));
        assert!(matches!(queue.retry, Some(QueueJob::Refresh)));
    }
}
