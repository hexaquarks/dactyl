mod discovery;
mod library;
mod library_worker;
mod reader;
mod view;

use std::io;
use std::ops::ControlFlow;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use directories::ProjectDirs;
use ratatui::Frame;

use crate::library::{Library, ReadingPosition};
use crate::paper::Paper;
use crate::pdf::{PdfCache, PdfDocument};

#[derive(Default)]
pub struct Workspace {
    destination: Destination,
    focus: Focus,
    dashboard: library::Dashboard,
    reader: Option<reader::Reader>,
    pdf_cache: Option<PdfCache>,
}

impl Workspace {
    pub fn local() -> io::Result<Self> {
        let directories = ProjectDirs::from("", "", "dactyl")
            .ok_or_else(|| io::Error::other("Could not locate Dactyl's local data directories"))?;

        Self::with_profile(
            directories.data_local_dir().join("library"),
            directories.cache_dir().join("pdf"),
        )
    }

    pub fn with_profile(library_dir: PathBuf, cache_dir: PathBuf) -> io::Result<Self> {
        Ok(Self {
            dashboard: library::Dashboard::new(Library::new(library_dir))?,
            pdf_cache: Some(PdfCache::new(cache_dir)),
            ..Self::default()
        })
    }

    /// Open a selected paper in the center pane. Escape returns to the current destination.
    pub fn open(&mut self, paper: Paper) {
        self.reader = Some(reader::Reader::open(paper, self.pdf_cache.as_ref()));
        self.focus = Focus::Content;
    }

    /// The active paper, its cached PDF and text, and the current physical reading position.
    pub fn active_document(&self) -> Option<(&Paper, &PdfDocument, ReadingPosition)> {
        let reader = self.reader.as_ref()?;

        Some((&reader.paper, reader.document()?, reader.position))
    }

    /// Apply completed background work and report whether the terminal needs to redraw.
    pub fn poll(&mut self) -> bool {
        let dashboard_changed = self.dashboard.poll();
        let Some(reader) = &mut self.reader else {
            return dashboard_changed;
        };

        // Wait for the saved position before presenting the document.
        if self.dashboard.is_loading() {
            return dashboard_changed;
        }

        let resume = self.dashboard.position(&reader.paper.id);
        let reader_changed = reader.poll(resume);

        dashboard_changed || reader_changed
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ControlFlow<()> {
        if key.kind == KeyEventKind::Release {
            return ControlFlow::Continue(());
        }

        match (key.code, key.modifiers) {
            (KeyCode::Char('q'), KeyModifiers::NONE)
            | (KeyCode::Char('c'), KeyModifiers::CONTROL) => return ControlFlow::Break(()),
            (KeyCode::Tab, KeyModifiers::NONE) => self.focus = self.focus.next(),
            (KeyCode::BackTab, _) | (KeyCode::Tab, KeyModifiers::SHIFT) => {
                self.focus = self.focus.previous();
            }
            (KeyCode::Esc, KeyModifiers::NONE) if self.reader.is_some() => {
                self.reader = None;
                self.focus = Focus::Content;
            }
            (KeyCode::Up, KeyModifiers::NONE) if self.focus == Focus::Navigation => {
                self.navigate(Destination::Dashboard);
            }
            (KeyCode::Down, KeyModifiers::NONE) if self.focus == Focus::Navigation => {
                self.navigate(Destination::Discover);
            }
            (code, KeyModifiers::NONE) if self.focus == Focus::Content => {
                self.handle_content_key(code);
            }
            _ => {}
        }

        ControlFlow::Continue(())
    }

    pub fn draw(&self, frame: &mut Frame) {
        view::draw(frame, self);
    }

    fn navigate(&mut self, destination: Destination) {
        if destination != self.destination {
            self.destination = destination;
            self.reader = None;
        }
    }

    fn handle_content_key(&mut self, key: KeyCode) {
        if let Some(reader) = &mut self.reader {
            match reader.handle_key(key) {
                Some(reader::Action::Save) => {
                    self.dashboard.save(reader.paper.clone(), reader.position);
                }
                Some(reader::Action::PositionChanged) => {
                    self.dashboard
                        .update_position(&reader.paper.id, reader.position);
                }
                Some(reader::Action::Retry) => {
                    *reader = reader::Reader::open(reader.paper.clone(), self.pdf_cache.as_ref());
                }
                None => {}
            }

            return;
        }

        if self.destination == Destination::Dashboard
            && let Some(library::Action::OpenPaper(paper)) = self.dashboard.handle_key(key)
        {
            self.open(paper);
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Destination {
    #[default]
    Dashboard,
    Discover,
}

impl Destination {
    fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Discover => "Discover",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Focus {
    #[default]
    Navigation,
    Content,
    Assistant,
}

impl Focus {
    fn next(self) -> Self {
        match self {
            Self::Navigation => Self::Content,
            Self::Content => Self::Assistant,
            Self::Assistant => Self::Navigation,
        }
    }

    fn previous(self) -> Self {
        match self {
            Self::Navigation => Self::Assistant,
            Self::Content => Self::Navigation,
            Self::Assistant => Self::Content,
        }
    }
}
