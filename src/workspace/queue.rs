use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

use crossterm::event::{KeyCode, MouseEvent};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
    widgets::Paragraph,
};
use time::OffsetDateTime;

use crate::{
    library::{SaveOutcome, SavedPaper, SavedPapers},
    math::render_prose,
    paper::{Paper, PaperId},
    scrollbar::{ListRows, ListScroll, Scroll, clamp_selection},
    theme,
};

use super::{
    Focus, Workspace,
    input::{is_list_navigation, move_list_selection},
    library::{Dashboard, row},
    queue_worker::{QueueDetails, QueueJob, QueuePdfStatus, QueueReply},
    research::{MoveDirection, QueueOutcome, QueueUndo, ReadingQueue},
    sidebar::Destination,
    text::truncate,
    view::below_header,
};

pub(super) const TITLE: &str = "Reading queue";
pub(super) const IN_READING_QUEUE: &str = "In reading queue";

const HEADING_ROWS: u16 = 2;
const ROW_TEXT_MIN_WIDTH: u16 = 43;
const DETAILS_MIN_ROWS: u16 = 7;
const COMPACT_MIN_ROWS: u16 = 4;
const CONTROL_GAP: usize = 2;

#[derive(Default)]
pub(super) struct QueueView {
    queue: ReadingQueue,
    details: HashMap<PaperId, QueueDetails>,
    paper_ids: Vec<PaperId>,
    selected: usize,
    undo: Option<(QueueUndo, PaperId)>,
    restore_selection: Option<PaperId>,
    offer_undo: bool,
    retry: Option<QueueJob>,
    open_retries: HashMap<PaperId, OffsetDateTime>,
    notice: Option<String>,
    add_notice: Option<(PaperId, &'static str)>,
    add_retries: HashMap<PaperId, (&'static str, QueueJob)>,
    adding: HashSet<PaperId>,
    working: bool,
    loading: bool,
    geometry: RefCell<Geometry>,
}

#[derive(Default)]
struct Geometry {
    hits: Vec<(Rect, usize)>,
    controls: Vec<(Rect, KeyCode)>,
    scroll: ListScroll,
}

pub(super) enum Action {
    Open(PaperId),
    Saved,
    Work(QueueJob),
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
        self.paper_ids = self
            .queue
            .reading()
            .iter()
            .map(|paper| &paper.id)
            .chain(self.queue.up_next().iter().map(|paper| &paper.id))
            .filter(|id| saved.position(id).is_some())
            .cloned()
            .collect();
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
            let feedback = add_feedback(&reply);
            if reply.result.is_err() {
                self.add_retries
                    .insert(id.clone(), (feedback, reply.job.clone()));
            } else {
                self.add_retries.remove(id);
                self.add_notice = Some((id.clone(), feedback));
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

        if let Some(&(feedback, _)) = self.add_retries.get(id) {
            return Some(feedback);
        }

        if !self.contains(id) {
            return None;
        }

        self.add_notice
            .as_ref()
            .filter(|(target, _)| target == id)
            .map(|(_, notice)| *notice)
            .or(Some(IN_READING_QUEUE))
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
            .or_else(|| {
                self.open_retries
                    .iter()
                    .max_by_key(|(id, at)| (**at, id.arxiv_id(), id.version()))
            });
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
            return (key == KeyCode::Enter
                && !self.loading
                && self.retry.is_none()
                && self.open_retries.is_empty())
            .then_some(Action::Saved);
        };
        let command = match key {
            KeyCode::Enter => return Some(Action::Open(id.clone())),
            KeyCode::Char('F') => QueueJob::Finish(id.clone()),
            KeyCode::Delete => QueueJob::Remove(id.clone()),
            _ => {
                let geometry = self.geometry.get_mut();
                if is_list_navigation(key) {
                    geometry.scroll.reveal_selection();
                }
                let visible = geometry.hits.len();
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

    pub(super) fn click(&mut self, point: Position) -> Option<Action> {
        let geometry = self.geometry.get_mut();
        if let Some((_, key)) = geometry
            .controls
            .iter()
            .find(|(area, _)| area.contains(point))
            .copied()
        {
            return self.key(key);
        }
        if let Some((_, index)) = geometry.hits.iter().find(|(area, _)| area.contains(point)) {
            self.selected = *index;
            geometry.scroll.reveal_selection();
        }
        None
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

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, dashboard: &Dashboard, focused: bool) {
        let mut geometry = self.geometry.borrow_mut();
        geometry.hits.clear();
        geometry.controls.clear();
        if area.is_empty() {
            geometry.clear();
            return;
        }

        let title = Line::styled(TITLE, theme::pane_title(focused).bold());
        frame.render_widget(Destination::ReadingQueue.heading(title, area.width), area);
        let heading_rows = if area.height > HEADING_ROWS {
            HEADING_ROWS
        } else {
            1
        };
        let content = below_header(area, heading_rows);
        let notice = self.notice.as_deref().or_else(|| {
            (!self.open_retries.is_empty()).then_some("Could not record successful open")
        });
        let (list, notice_area, footer) = footer_areas(content, notice);
        if let Some(message) = notice {
            frame.render_widget(Line::styled(message, theme::muted()), notice_area);
        }
        self.draw_controls(frame, footer, &mut geometry);
        if self.paper_ids.is_empty() {
            geometry.scroll.clear_geometry();
            let message = if self.loading {
                "Loading reading queue…"
            } else if self.retry.is_some() {
                "Reading queue unavailable"
            } else {
                "No papers in the reading queue"
            };
            frame.render_widget(Line::styled(message, theme::muted()), list);
            return;
        }

        self.draw_rows(frame, list, dashboard, focused, &mut geometry);
    }

    fn draw_controls(&self, frame: &mut Frame, footer: Rect, geometry: &mut Geometry) {
        let mut controls = Vec::new();
        if self.retry.is_some() || !self.open_retries.is_empty() {
            controls.push((KeyCode::Char('r'), "r", "Retry"));
        }
        if self.undo.is_some() {
            controls.push((KeyCode::Char('u'), "u", "Undo"));
        }
        if self.paper_ids.is_empty() {
            if !self.loading && self.retry.is_none() && self.open_retries.is_empty() {
                controls.push((KeyCode::Enter, "Enter", "Browse saved papers"));
            }
        } else {
            controls.extend([
                (KeyCode::Enter, "Enter", "Open"),
                (KeyCode::Char('F'), "F", "Finish"),
                (KeyCode::Delete, "Del", "Remove"),
            ]);
        }

        let mut x = footer.x;
        for (code, key, label) in controls.into_iter().take(4) {
            let hint = theme::shortcuts(&[(key, label)]);
            let width = hint.width() as u16;
            if x.saturating_add(width) > footer.right() || footer.is_empty() {
                break;
            }

            let area = Rect::new(x, footer.y, width, 1);
            frame.render_widget(hint, area);
            geometry.controls.push((area, code));
            x += width + CONTROL_GAP as u16;
        }
    }

    fn draw_rows(
        &self,
        frame: &mut Frame,
        area: Rect,
        dashboard: &Dashboard,
        focused: bool,
        geometry: &mut Geometry,
    ) {
        if area.is_empty() {
            geometry.scroll.clear_geometry();
            return;
        }

        let row_height = if area.height >= DETAILS_MIN_ROWS && area.width >= ROW_TEXT_MIN_WIDTH {
            3
        } else if area.height >= COMPACT_MIN_ROWS {
            2
        } else {
            1
        };
        let heading_height = if area.height >= row_height + HEADING_ROWS {
            HEADING_ROWS
        } else {
            0
        };
        let group = |index| {
            let id = &self.paper_ids[index];
            self.queue.reading().iter().any(|entry| entry.id == *id)
        };
        let starts_group = |index| index == 0 || group(index) != group(index - 1);
        let row_lines = |index| {
            row_height
                + if starts_group(index) {
                    heading_height
                } else {
                    0
                }
        };
        let heights = ListRows::new(
            (0..self.paper_ids.len()).map(|index| usize::from(row_lines(index))),
            area.height,
        )
        .with_clipped_records();
        let body = heights.body(area);
        let window = geometry.scroll.visible(&heights, Some(self.selected));

        for index in window.clone() {
            let (area, visible) = geometry
                .scroll
                .clip_record(&heights, body, window.start, index);
            let heading_rows = if starts_group(index) {
                usize::from(heading_height)
            } else {
                0
            };
            if heading_rows > 0 && visible.start == 0 {
                let label = if group(index) {
                    "Continue reading"
                } else {
                    "Up next"
                };
                let heading = Rect { height: 1, ..area };
                frame.render_widget(
                    Line::styled(label, theme::pane_title(focused).bold()),
                    heading,
                );
            }
            if visible.end <= heading_rows {
                continue;
            }

            let id = &self.paper_ids[index];
            let Some(paper) = dashboard
                .saved()
                .entries()
                .iter()
                .find(|entry| entry.paper.id == *id)
            else {
                continue;
            };

            let selected = index == self.selected;
            let first = visible.start.max(heading_rows);
            let row = Rect::new(
                area.x,
                area.y + (first - visible.start) as u16,
                area.width,
                (visible.end - first) as u16,
            );
            let visible_lines = (first - heading_rows) as u16..(visible.end - heading_rows) as u16;
            let details = self.details.get(id);
            let page = dashboard.position(id).page;
            draw_row(
                frame,
                row::Slice::new(row, row_height, visible_lines),
                paper,
                page,
                details,
                row::Focus { selected, focused },
            );
            geometry.hits.push((row, index));
        }

        geometry
            .scroll
            .draw(frame, area, heights, window.start, focused);
    }
}

fn add_feedback(reply: &QueueReply) -> &'static str {
    match &reply.result {
        Ok(snapshot) if matches!(snapshot.outcome, QueueOutcome::Unchanged) => IN_READING_QUEUE,
        Ok(_) => "Added to reading queue",
        Err(_) if reply.saved.is_some() => "Paper saved. Couldn’t add to queue. Retry.",
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            "Paper removed from Library. Retry."
        }
        Err(_) => "Could not save paper to Library. Retry.",
    }
}

impl Geometry {
    fn clear(&mut self) {
        self.hits.clear();
        self.controls.clear();
        self.scroll.cancel_drag();
        self.scroll.clear_geometry();
    }
}

fn footer_areas(content: Rect, notice: Option<&str>) -> (Rect, Rect, Rect) {
    let footer_rows = u16::from(content.height >= 2);
    let footer = Rect::new(
        content.x,
        content.bottom() - footer_rows,
        content.width,
        footer_rows,
    );
    let notice_rows = u16::from(notice.is_some() && content.height >= 3);
    let list = Rect {
        height: content.height.saturating_sub(footer.height + notice_rows),
        ..content
    };
    let notice = Rect::new(content.x, list.bottom(), content.width, notice_rows);
    (list, notice, footer)
}

fn draw_row(
    frame: &mut Frame,
    slice: row::Slice,
    record: &SavedPaper,
    page: usize,
    details: Option<&QueueDetails>,
    focus: row::Focus,
) {
    let (content, title_style) = row::prepare(frame, slice.area, focus);
    let title = render_prose(&record.paper.title);
    let availability = match details.map(|details| details.pdf_status) {
        Some(QueuePdfStatus::Ready) => "PDF on disk",
        Some(QueuePdfStatus::Missing) => "PDF downloads on open",
        Some(QueuePdfStatus::Unavailable) | None => "Cached PDF unavailable",
    };

    let position = format!("Page {page}  {}", record.paper.id);
    let title = if slice.height == 1 {
        format!("{position}  {title}")
    } else {
        title.into_owned()
    };
    let mut lines = vec![Line::styled(
        truncate(&title, usize::from(content.width)),
        title_style,
    )];
    if slice.height > 1 {
        let metadata = format!("{position}  {availability}");
        lines.push(Line::styled(metadata, theme::muted()));
    }
    if slice.height > 2
        && let Some(note) = details.and_then(|details| details.latest_note.as_deref())
    {
        let excerpt = truncate(note, usize::from(content.width));
        lines.push(Line::styled(excerpt, theme::muted()));
    }

    let lines = lines
        .into_iter()
        .skip(usize::from(slice.lines.start))
        .take(slice.lines.len())
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), content);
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
            *initial_position = Some(
                self.graphics
                    .borrow()
                    .displayed_position()
                    .unwrap_or(reader.position),
            );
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
