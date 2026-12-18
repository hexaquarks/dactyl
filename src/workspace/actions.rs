use std::{cell::RefCell, num::NonZeroUsize};

use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Margin, Position, Rect},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
};

use super::{notebook::ReaderAction, notebook_sources::SourceLink, questions::QuestionAction};
use crate::{
    paper::{Paper, PaperId},
    scrollbar::{ListRows, ListScroll, Scroll},
    theme,
};
use uuid::Uuid;

use super::{
    Focus, Workspace, projects::ProjectOption, queue_worker::QueueJob, research::MoveDirection,
    sidebar::Destination, text::truncate,
};

const MENU_WIDTH: u16 = 68;
const MENU_MARGIN: Margin = Margin::new(2, 1);
const HEADER_ROWS: u16 = 3;

#[derive(Clone, Copy)]
pub(super) enum Source {
    Saved,
    ReadingQueue,
    ProjectPapers,
    Browse,
    Inbox,
    ReaderPdf,
    ReaderNotes,
    ReaderChat,
}

pub(super) struct Target {
    pub(super) paper: Paper,
    pub(super) source: Source,
}

#[derive(Clone, Copy)]
pub(super) enum Command {
    SaveToLibrary,
    RetryLibraryMembership,
    SaveAndQueue,
    AddToQueue,
    OpenQueue,
    RetryQueue,
    RetryOpened,
    MoveEarlier(bool),
    MoveLater(bool),
    FinishReading,
    RemoveFromQueue,
    AddToProject { saved: bool },
    Project(ProjectOption),
    Question(QuestionAction),
    CaptureProjectQuestion,
    AttachQuestionEvidence,
    CaptureNotebook(ReaderAction),
    InsertPageLink(NonZeroUsize),
    FollowPageLink(NonZeroUsize),
}

impl Command {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::InsertPageLink(_) => "Insert link to PDF page",
            Self::FollowPageLink(_) => "Go to PDF page",
            Self::Question(action) => action.label(),
            Self::CaptureProjectQuestion => "Capture project question…",
            Self::AttachQuestionEvidence => "Add this page to a question…",
            Self::CaptureNotebook(action) => action.label(),
            Self::SaveToLibrary => "Bookmark",
            Self::RetryLibraryMembership => "Retry adding paper to library",
            Self::SaveAndQueue => "Bookmark & queue",
            Self::AddToQueue => "Add to queue",
            Self::OpenQueue => "Open queue",
            Self::RetryQueue => "Retry adding to queue",
            Self::RetryOpened => "Retry recording open",
            Self::MoveEarlier(_) => "Move earlier",
            Self::MoveLater(_) => "Move later",
            Self::FinishReading => "Finish",
            Self::RemoveFromQueue => "Remove from queue",
            Self::AddToProject { saved: true } => "Add to project…",
            Self::AddToProject { saved: false } => "Bookmark & add to project…",
            Self::Project(ProjectOption::Rename(_)) => "Rename…",
            Self::Project(ProjectOption::Archive(_)) => "Archive…",
            Self::Project(ProjectOption::Restore(_)) => "Restore",
        }
    }

    fn menu_label(self) -> String {
        match self {
            Self::InsertPageLink(page) | Self::FollowPageLink(page) => {
                format!("{} {page}", self.label())
            }
            _ => self.label().to_owned(),
        }
    }

    fn enabled(self) -> bool {
        match self {
            Self::MoveEarlier(enabled) | Self::MoveLater(enabled) => enabled,
            _ => true,
        }
    }
}

enum MenuTarget {
    Paper(Target),
    Note(Paper),
    Project(String),
    Question {
        project: String,
        selected: Option<Uuid>,
    },
}

pub(super) struct Menu {
    target: MenuTarget,
    commands: Vec<Command>,
    selected: usize,
    scroll: RefCell<ListScroll>,
}

enum Outcome {
    Cancel,
    Run(Command),
}

impl Menu {
    fn layout(&self, screen: Rect) -> (Rect, Rect) {
        let width = screen.width.min(MENU_WIDTH);
        let height = screen
            .height
            .min(2 + HEADER_ROWS + self.commands.len() as u16);
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let inner = if area.width >= 8 && area.height >= 3 {
            area.inner(MENU_MARGIN)
        } else {
            area
        };

        (area, inner)
    }

    fn list_area(&self, inner: Rect) -> Rect {
        let header = HEADER_ROWS.min(inner.height.saturating_sub(1));
        Rect {
            y: inner.y + header,
            height: inner.height - header,
            ..inner
        }
    }

    fn handle(&mut self, event: Event, screen: Rect) -> Option<Outcome> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc => return Some(Outcome::Cancel),
                KeyCode::Enter => return Some(Outcome::Run(self.commands[self.selected])),
                KeyCode::Up | KeyCode::Char('k') => {
                    self.scroll.get_mut().reveal_selection();
                    if let Some(previous) = self.commands[..self.selected]
                        .iter()
                        .rposition(|command| command.enabled())
                    {
                        self.selected = previous;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.scroll.get_mut().reveal_selection();
                    let next = self.selected + 1;
                    if let Some(offset) = self.commands[next..]
                        .iter()
                        .position(|command| command.enabled())
                    {
                        self.selected = next + offset;
                    }
                }
                _ => {}
            },
            Event::Mouse(mouse) => {
                let (_, inner) = self.layout(screen);
                let area = self.list_area(inner);
                let scroll = self.scroll.get_mut();
                if scroll.wheel(mouse) {
                    return None;
                }
                if let Some(update) = scroll.mouse(mouse) {
                    if let Scroll::To(_) = update {
                        scroll.keep_viewport();
                    }
                    return None;
                }
                let geometry = ListRows::single_lines(self.commands.len(), area.height);
                let body = geometry.body(area);
                if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && body.contains(Position::new(mouse.column, mouse.row))
                    && let Some(&command) = self
                        .commands
                        .get(scroll.start() + usize::from(mouse.row - body.y))
                    && command.enabled()
                {
                    return Some(Outcome::Run(command));
                }
            }
            _ => {}
        }

        None
    }

    pub(super) fn hover_actions(&self, frame: &mut Frame, hover: &theme::Hover) {
        let (_, inner) = self.layout(frame.area());
        let list = self.list_area(inner);
        let geometry = ListRows::single_lines(self.commands.len(), list.height);
        let visible = self.scroll.borrow().visible(&geometry, Some(self.selected));
        let rows = geometry.body(list).rows();
        let enabled_rows = rows
            .zip(&self.commands[visible])
            .filter_map(|(area, command)| command.enabled().then_some(area));

        hover.paint_rows(frame, enabled_rows);
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        let (area, inner) = self.layout(frame.area());
        let list = self.list_area(inner);
        let geometry = ListRows::single_lines(self.commands.len(), list.height);
        let rows = geometry.body(list);
        let mut scroll = self.scroll.borrow_mut();
        let visible = scroll.visible(&geometry, Some(self.selected));
        frame.render_widget(Clear, area);

        let surface = Block::default().style(theme::dialog());
        if area == inner {
            frame.render_widget(surface, area);
        } else {
            frame.render_widget(
                surface
                    .borders(ratatui::widgets::Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .title(Line::styled(" Actions ", theme::title(true)))
                    .border_style(theme::focus_rail(true)),
                area,
            );
        }

        let header_height = rows.y - inner.y;
        if header_height > 0 {
            let (title, edition) = match &self.target {
                MenuTarget::Paper(target) => {
                    (&target.paper.title, Some(target.paper.id.to_string()))
                }
                MenuTarget::Note(paper) => (&paper.title, Some(paper.id.to_string())),
                MenuTarget::Project(name) | MenuTarget::Question { project: name, .. } => {
                    (name, None)
                }
            };
            let mut lines = vec![Line::styled(
                truncate(title, usize::from(inner.width)),
                theme::title(false),
            )];
            if let Some(edition) = edition {
                lines.push(Line::styled(edition, theme::muted()));
            }
            frame.render_widget(
                Paragraph::new(lines),
                Rect {
                    height: header_height,
                    ..inner
                },
            );
        }

        for row in visible.clone() {
            let command = self.commands[row];
            let selected = row == self.selected;
            let style = if command.enabled() {
                theme::title(false)
            } else {
                theme::muted()
            };
            let (marker, background) = if selected {
                (theme::LIST_POINTER, theme::SELECTION)
            } else {
                (" ", theme::DIALOG_BACKGROUND)
            };
            let line = Line::from(vec![
                Span::styled(format!("{marker} "), theme::focus_rail(selected)),
                Span::styled(command.menu_label(), style),
            ]);

            frame.render_widget(
                Paragraph::new(line).style(theme::dialog().bg(background)),
                Rect {
                    y: rows.y + (row - visible.start) as u16,
                    height: 1,
                    ..rows
                },
            );
        }
        scroll.draw(frame, list, geometry, visible.start, true);
    }
}

impl Workspace {
    pub(super) fn action_target(&self) -> Option<(&Paper, Source)> {
        self.action_target_for(self.focus.get())
    }

    pub(super) fn action_target_for(&self, focus: Focus) -> Option<(&Paper, Source)> {
        if self.browse.is_some() {
            if focus != Focus::Content || !self.discovery.actions_available() {
                return None;
            }
            return self
                .discovery
                .selected_paper()
                .map(|paper| (paper, Source::Browse));
        }

        if focus == Focus::Navigation {
            return None;
        }
        if let Some(reader) = &self.reader {
            reader.document()?;
            let source = match focus {
                Focus::Content => Source::ReaderPdf,
                _ if self.notes.visible => Source::ReaderNotes,
                _ => Source::ReaderChat,
            };
            return Some((&reader.paper, source));
        }

        if self.inbox_screen() {
            return self
                .selected_inbox_paper()
                .map(|paper| (paper, Source::Inbox));
        }
        if self.question_screen() || self.notebook_screen() || self.notes_screen() {
            return None;
        }
        if self.on_reading_queue() {
            let id = self.dashboard.queue.selected_id()?;
            return self
                .dashboard
                .saved()
                .entries()
                .iter()
                .find(|entry| entry.paper.id == *id)
                .map(|entry| (&entry.paper, Source::ReadingQueue));
        }
        if self.project_screen() {
            return self
                .selected_project_paper()
                .map(|paper| (paper, Source::ProjectPapers));
        }

        if self.dashboard.editing_filter() {
            return None;
        }
        self.dashboard
            .openable_paper()
            .map(|paper| (paper, Source::Saved))
    }

    pub(super) fn available_actions(&self, paper: &Paper, source: Source) -> Vec<Command> {
        let mut commands = self.library_and_queue_actions(paper, source);
        if matches!(source, Source::Inbox) {
            return commands;
        }
        if self.project_ui.can_add_to_project() {
            let saved = self.dashboard.saved().position(&paper.id).is_some();
            commands.push(Command::AddToProject { saved });
        }

        if super::PROJECT_QUESTIONS_ENABLED
            && self.project_ui.can_add_to_project()
            && matches!(
                source,
                Source::ReaderPdf | Source::ReaderNotes | Source::ReaderChat
            )
        {
            commands.extend([
                Command::CaptureProjectQuestion,
                Command::AttachQuestionEvidence,
            ]);
        }

        if self.has_notebook_target() && self.evidence_target().is_none() {
            let capture = match source {
                Source::ReaderPdf => Some(ReaderAction::Page),
                Source::ReaderNotes => Some(ReaderAction::Note),
                Source::ReaderChat if !self.assistant.finalized_turns(&paper.id).is_empty() => {
                    Some(ReaderAction::Chat)
                }
                _ => None,
            };
            commands.extend(capture.map(Command::CaptureNotebook));
        }

        commands
    }

    fn library_and_queue_actions(&self, paper: &Paper, source: Source) -> Vec<Command> {
        let queue = &self.dashboard.queue;
        if matches!(source, Source::ReadingQueue) {
            let mut commands = Vec::new();
            if queue.is_up_next(&paper.id) {
                commands.push(Command::MoveEarlier(
                    queue.move_available(&paper.id, MoveDirection::Earlier),
                ));
                commands.push(Command::MoveLater(
                    queue.move_available(&paper.id, MoveDirection::Later),
                ));
            }
            commands.extend([Command::FinishReading, Command::RemoveFromQueue]);
            return commands;
        }

        let saved = self.dashboard.save_status(&paper.id).is_some();
        let mut commands = Vec::new();
        if self.dashboard.note_membership_failed(&paper.id) {
            commands.push(Command::RetryLibraryMembership);
        } else if !saved && !matches!(source, Source::Saved) {
            commands.push(Command::SaveToLibrary);
        }
        if queue.retry_opened(&paper.id).is_some() {
            commands.push(Command::RetryOpened);
        }
        let queue_command = if queue.retry_add(&paper.id).is_some() {
            Command::RetryQueue
        } else if queue.contains(&paper.id) {
            Command::OpenQueue
        } else if !saved && matches!(source, Source::Browse | Source::Inbox) {
            Command::SaveAndQueue
        } else {
            Command::AddToQueue
        };
        commands.push(queue_command);
        commands
    }

    // Parse the draft only when opening Actions, never during footer layout.
    fn add_page_link_actions(&self, commands: &mut Vec<Command>) {
        let Some(current) = self.current_paper_source() else {
            return;
        };
        let id = &current.paper().id;
        if SourceLink::new(id.clone(), Some(current.page())).is_none() {
            return;
        }

        commands.push(Command::InsertPageLink(current.page()));

        if let Some(link) = self.notes.link_at_cursor()
            && link.paper_id() == id
            && let Some(page) = link.page()
            && let Some((_, document, _)) = self.active_document()
            && page.get() <= document.page_count()
        {
            commands.push(Command::FollowPageLink(page));
        }
    }

    pub(super) fn follow_page_link(&mut self, paper: &PaperId, page: NonZeroUsize) {
        if self.notes.can_link_page(paper) {
            self.follow_reader_page(paper, page);
        }
    }

    pub(super) fn follow_chat_citation(&mut self, page: NonZeroUsize) {
        if let Some(paper) = self.assistant.citation_paper().cloned() {
            self.follow_reader_page(&paper, page);
        }
    }

    fn follow_reader_page(&mut self, paper: &PaperId, page: NonZeroUsize) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        if &reader.paper.id != paper
            || reader
                .document()
                .is_none_or(|pdf| page.get() > pdf.page_count())
        {
            return;
        }

        reader.turn_to_page(page.get(), self.graphics.get_mut());

        // Single-pane layouts need to reveal the PDF. Keep typing focus in split layouts.
        if self.workspace_layout(self.screen.get()).paper.is_empty() {
            self.focus_pane(Focus::Content);
        }
    }

    pub(super) fn execute_action(&mut self, command: Command, target: Target) {
        match (command, target.source) {
            (Command::InsertPageLink(page), Source::ReaderNotes) => {
                if let Some(link) = SourceLink::new(target.paper.id, Some(page)) {
                    self.notes.insert_page_link(&link, self.editor_input_mode());
                }
            }
            (Command::FollowPageLink(page), Source::ReaderNotes) => {
                self.follow_page_link(&target.paper.id, page);
            }
            (Command::CaptureNotebook(action), _) => {
                self.begin_notebook_capture(action, &target.paper.id);
            }
            (Command::CaptureProjectQuestion, _) => {
                self.open_question_capture(&target.paper.id, false)
            }
            (Command::AttachQuestionEvidence, _) => {
                self.open_question_capture(&target.paper.id, true)
            }
            (Command::AddToProject { saved }, _) => {
                let reader_position = self.reader.as_ref().and_then(|reader| {
                    if reader.paper.id != target.paper.id || reader.document().is_none() {
                        return None;
                    }

                    self.graphics.borrow().displayed_resume_position()
                });
                let position = self
                    .dashboard
                    .note_retry_position(&target.paper.id)
                    .or(reader_position)
                    .unwrap_or_default();
                self.project_ui
                    .show_destinations(target.paper, saved, position);
            }
            (Command::SaveToLibrary, Source::Saved) => {}
            (Command::SaveToLibrary | Command::RetryLibraryMembership, _) => {
                let from_note = matches!(command, Command::RetryLibraryMembership)
                    || self.dashboard.note_membership_failed(&target.paper.id);
                self.ensure_paper_membership(target.paper, from_note);
            }
            (Command::SaveAndQueue | Command::AddToQueue, _) => {
                self.save_and_queue(target.paper, None);
            }
            (Command::OpenQueue, _) => self.open_queue_entry(target.paper.id),
            (Command::RetryOpened, _) => {
                if let Some(job) = self.dashboard.queue.retry_opened(&target.paper.id) {
                    self.dashboard.queue_job(job);
                }
            }
            (Command::RetryQueue, _) => self.retry_queue_add(&target.paper.id),
            (Command::MoveEarlier(true), Source::ReadingQueue) => {
                self.dashboard
                    .queue_job(QueueJob::Move(target.paper.id, MoveDirection::Earlier));
            }
            (Command::MoveLater(true), Source::ReadingQueue) => {
                self.dashboard
                    .queue_job(QueueJob::Move(target.paper.id, MoveDirection::Later));
            }
            (Command::FinishReading, Source::ReadingQueue) => {
                self.dashboard.queue_job(QueueJob::Finish(target.paper.id));
            }
            (Command::RemoveFromQueue, Source::ReadingQueue) => {
                self.dashboard.queue_job(QueueJob::Remove(target.paper.id));
            }
            _ => {}
        }
    }

    pub(super) fn retry_browse_note_membership(&mut self) {
        if let Some(paper) = self.discovery.selected_paper()
            && self.dashboard.note_membership_failed(&paper.id)
        {
            let target = Target {
                paper: paper.clone(),
                source: Source::Browse,
            };
            self.execute_action(Command::RetryLibraryMembership, target);
        }
    }

    pub(super) fn open_actions(&mut self) {
        if self.question_screen()
            && self.focus.get() == Focus::Content
            && let Destination::ProjectQuestions(id) = self.destination
            && let Some(project) = self.project_ui.projects().get(id)
            && !project.is_archived()
        {
            let name = project.name().to_owned();
            let (selected, actions) = self.question_actions();
            self.actions = Some(Menu {
                target: MenuTarget::Question {
                    project: name,
                    selected,
                },
                commands: actions.into_iter().map(Command::Question).collect(),
                selected: 0,
                scroll: RefCell::default(),
            });
            return;
        }
        if self.project_screen()
            && self.destination == Destination::ManageProjects
            && self.focus.get() == Focus::Content
        {
            self.open_project_actions();
            return;
        }

        let Some((paper, source)) = self.action_target() else {
            return;
        };
        let mut commands = self.available_actions(paper, source);
        if matches!(source, Source::ReaderNotes) && self.notes.can_link_page(&paper.id) {
            self.add_page_link_actions(&mut commands);
        }

        let Some(selected) = commands.iter().position(|command| command.enabled()) else {
            return;
        };

        let target = Target {
            paper: paper.clone(),
            source,
        };
        self.actions = Some(Menu {
            target: MenuTarget::Paper(target),
            commands,
            selected,
            scroll: RefCell::default(),
        });
        self.graphics.get_mut().set_occluded(true);
    }

    pub(super) fn open_page_actions(
        &mut self,
        paper: Paper,
        links: impl IntoIterator<Item = SourceLink>,
    ) {
        let commands: Vec<_> = links
            .into_iter()
            .filter(|link| link.paper_id() == &paper.id)
            .filter_map(|link| link.page())
            .map(Command::FollowPageLink)
            .collect();
        if commands.is_empty() {
            return;
        }

        self.actions = Some(Menu {
            target: MenuTarget::Note(paper),
            commands,
            selected: 0,
            scroll: RefCell::default(),
        });
    }

    fn open_project_actions(&mut self) {
        let options = self.project_ui.options();
        let Some(first) = options.first() else {
            return;
        };
        let id = match first {
            ProjectOption::Rename(id) | ProjectOption::Archive(id) | ProjectOption::Restore(id) => {
                *id
            }
        };
        let Some(project) = self.project_ui.projects().get(id) else {
            return;
        };

        self.actions = Some(Menu {
            target: MenuTarget::Project(project.name().to_owned()),
            commands: options.into_iter().map(Command::Project).collect(),
            selected: 0,
            scroll: RefCell::default(),
        });
    }

    pub(super) fn handle_actions(&mut self, event: Event, screen: Rect) -> bool {
        let Some(menu) = &mut self.actions else {
            return false;
        };

        if let Some(outcome) = menu.handle(event, screen) {
            let menu = self.actions.take().expect("Actions owns this event");
            if let Outcome::Run(command) = outcome {
                match (command, menu.target) {
                    (Command::Project(option), MenuTarget::Project(_)) => {
                        let action = self.project_ui.choose_option(option);
                        self.apply_project_action(action);
                    }
                    (Command::Question(action), MenuTarget::Question { selected, .. }) => {
                        self.run_question_action(action, selected);
                    }
                    (Command::FollowPageLink(page), MenuTarget::Note(paper)) => {
                        if let Some(link) = SourceLink::new(paper.id, Some(page)) {
                            self.follow_note_link(link);
                        }
                    }
                    (command, MenuTarget::Paper(target)) => self.execute_action(command, target),
                    _ => {}
                }
            }
        }

        true
    }
}
