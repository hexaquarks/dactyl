use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{List, ListItem, ListState},
};

use crate::library::{Library, ReadingPosition, SavedPaper, SavedPapers};
use crate::paper::{Paper, PaperId};

use super::library_worker::{LibraryWorker, Reply, Request};
use crate::theme::{ACCENT, SELECTION};

use super::view::draw_empty_state;

pub(super) const TITLE: &str = "Saved papers";
const WORKER_UNAVAILABLE: &str = "Library worker is unavailable";

#[derive(Default)]
pub(super) struct Dashboard {
    worker: Option<LibraryWorker>,
    saved: SavedPapers,
    selected: usize,
    loading: bool,
    load_error: Option<String>,
    positions: HashMap<PaperId, ReadingPosition>,
    pending: HashSet<PaperId>,
    write_errors: HashMap<PaperId, WriteError>,
}

pub(super) enum Action {
    OpenPaper(Paper),
}

enum WriteError {
    Save(String),
    Position(String),
}

impl Dashboard {
    pub(super) fn new(library: Library) -> io::Result<Self> {
        let mut dashboard = Self {
            worker: Some(LibraryWorker::start(library)?),
            ..Self::default()
        };
        dashboard.load();

        Ok(dashboard)
    }

    pub(super) fn handle_key(&mut self, key: KeyCode) -> Option<Action> {
        if key == KeyCode::Char('r') && self.load_error.is_some() {
            self.load();
            return None;
        }

        let subjects = self.saved.by_subject();
        let papers = subjects.into_values().flatten();

        match key {
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                let last = papers.count().saturating_sub(1);
                self.selected = self.selected.saturating_add(1).min(last);
            }
            KeyCode::Enter => {
                let entry = papers.into_iter().nth(self.selected)?;
                return Some(Action::OpenPaper(entry.paper.clone()));
            }
            _ => {}
        }

        None
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;

        while let Some(reply) = self
            .worker
            .as_ref()
            .and_then(|worker| worker.replies.try_recv().ok())
        {
            match reply {
                Reply::Loaded(result) => {
                    self.loading = false;
                    match result {
                        Ok(saved) => {
                            self.saved = saved;
                            self.selected = 0;
                        }
                        Err(error) => {
                            self.load_error = Some(format!("Could not load saved papers: {error}"))
                        }
                    }
                }
                Reply::Saved(id, result) => {
                    self.pending.remove(&id);

                    match result {
                        Ok(record) => {
                            self.saved.insert(record);
                            self.write_errors.remove(&id);
                        }
                        Err(error) => {
                            let message = format!("Save failed: {error}");
                            self.write_errors.insert(id, WriteError::Save(message));
                        }
                    }
                }
                Reply::PositionUpdated(id, result) => {
                    if let Err(error) = result {
                        self.write_errors.insert(
                            id,
                            WriteError::Position(format!(
                                "Could not save reading position: {error}"
                            )),
                        );
                    } else if matches!(self.write_errors.get(&id), Some(WriteError::Position(_))) {
                        self.write_errors.remove(&id);
                    }
                }
            }

            changed = true;
        }

        changed
    }

    pub(super) fn is_loading(&self) -> bool {
        self.loading
    }

    pub(super) fn can_retry(&self) -> bool {
        self.load_error.is_some()
    }

    pub(super) fn saved_by_subject(&self) -> BTreeMap<&str, Vec<&SavedPaper>> {
        self.saved.by_subject()
    }

    pub(super) fn position(&self, id: &PaperId) -> ReadingPosition {
        self.positions
            .get(id)
            .copied()
            .or_else(|| self.saved.position(id))
            .unwrap_or_default()
    }

    pub(super) fn save(&mut self, paper: Paper, position: ReadingPosition) {
        let id = paper.id.clone();
        if self.pending.contains(&id) {
            return;
        }

        self.positions.insert(id.clone(), position);

        if self.send(Request::Save(paper, position)) {
            self.write_errors.remove(&id);
            self.pending.insert(id);
        } else {
            let message = format!("Save failed: {WORKER_UNAVAILABLE}");
            self.write_errors.insert(id, WriteError::Save(message));
        }
    }

    pub(super) fn update_position(&mut self, id: &PaperId, position: ReadingPosition) {
        if self.saved.position(id).is_none() && !self.pending.contains(id) {
            return;
        }

        self.positions.insert(id.clone(), position);
        if !self.send(Request::UpdatePosition(id.clone(), position)) {
            let message = format!("Could not save reading position: {WORKER_UNAVAILABLE}");
            self.write_errors
                .insert(id.clone(), WriteError::Position(message));
        }
    }

    pub(super) fn save_status(&self, id: &PaperId) -> Option<&'static str> {
        if self.pending.contains(id) {
            Some("Saving…")
        } else if self.saved.position(id).is_some() {
            Some("Saved")
        } else {
            None
        }
    }

    pub(super) fn write_error(&self, id: &PaperId) -> Option<&str> {
        match self.write_errors.get(id)? {
            WriteError::Save(message) | WriteError::Position(message) => Some(message),
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect) {
        if self.loading {
            draw_empty_state(frame, area, "Loading saved papers…");
            return;
        }

        let unreadable = self.saved.unreadable_records();
        let warning = if let Some(error) = &self.load_error {
            Some(error.clone())
        } else if unreadable > 0 {
            Some(format!("Unreadable saved records: {unreadable}"))
        } else {
            None
        };

        if self.saved.entries().is_empty() {
            draw_empty_state(frame, area, warning.as_deref().unwrap_or("No saved papers"));
            return;
        }

        let list_area = if let Some(warning) = warning {
            let [list, notice] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
            draw_empty_state(frame, notice, &warning);
            list
        } else {
            area
        };

        self.draw_subjects(frame, list_area);
    }

    fn draw_subjects(&self, frame: &mut Frame, area: Rect) {
        let mut rows = Vec::new();
        let mut selection = None;
        let mut paper_index = 0;

        for (subject, papers) in self.saved_by_subject() {
            rows.push(ListItem::new(Line::from(subject).fg(ACCENT).bold()));

            for entry in papers {
                if paper_index == self.selected {
                    selection = Some(rows.len());
                }

                let paper = &entry.paper;
                let label = format!("{}  {}", paper.id, paper.title);
                rows.push(ListItem::new(label));
                paper_index += 1;
            }
        }

        let list = List::new(rows)
            .highlight_symbol("▸ ")
            .highlight_style(Style::new().fg(ACCENT).bg(SELECTION));
        let mut state = ListState::default().with_selected(selection);
        frame.render_stateful_widget(list, area, &mut state);
    }

    fn load(&mut self) {
        self.loading = self.send(Request::Load);
        self.load_error = if self.loading {
            None
        } else {
            Some(format!("Could not load saved papers: {WORKER_UNAVAILABLE}"))
        };
    }

    fn send(&self, request: Request) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| worker.requests.send(request).is_ok())
    }
}
