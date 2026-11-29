mod discovery;
mod library;
mod library_worker;
mod pdf_loads;
mod reader;
mod view;

#[cfg(test)]
mod graphics_tests;

use std::cell::RefCell;
use std::io::{self, Write};
use std::ops::ControlFlow;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use directories::ProjectDirs;
use ratatui::Frame;

use crate::arxiv::{Completion, Request};
use crate::library::{Library, ReadingPosition};
use crate::page_graphics::PageGraphics;
use crate::paper::Paper;
use crate::pdf::{PdfCache, PdfDocument};
use pdf_loads::{LoadMode, PdfLoads};

#[derive(Default)]
pub struct Workspace {
    destination: Destination,
    focus: Focus,
    dashboard: library::Dashboard,
    discovery: discovery::Discovery,
    reader: Option<reader::Reader>,
    pdf_loads: Option<PdfLoads>,
    graphics: RefCell<PageGraphics>,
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
            pdf_loads: Some(PdfLoads::new(PdfCache::new(cache_dir))),
            ..Self::default()
        })
    }

    /// Detect PDF graphics before entering the terminal event loop.
    pub fn detect_pdf_graphics(&mut self) {
        *self.graphics.get_mut() = PageGraphics::detect();
    }

    pub fn pdf_graphics_pending(&self) -> bool {
        self.graphics.borrow().is_pending()
    }

    pub fn flush_pdf_graphics(&mut self, writer: &mut impl Write) -> io::Result<()> {
        self.graphics.get_mut().flush_retired(writer)
    }

    pub fn stop_pdf_graphics(&mut self, writer: &mut impl Write) -> io::Result<()> {
        self.graphics.get_mut().shutdown(writer)
    }

    /// Open a selected paper in the center pane. Escape returns to the current destination.
    pub fn open(&mut self, paper: Paper) {
        self.graphics.get_mut().clear();
        let mut reader = reader::Reader::new(paper);
        if let Some(loads) = &mut self.pdf_loads {
            loads.request(&reader.paper, LoadMode::Open);
        } else {
            let error = io::Error::other("PDF cache is unavailable.");
            reader.finish_open(Err(error), ReadingPosition::default());
        }

        self.reader = Some(reader);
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
        let graphics_changed = self.graphics.get_mut().poll();
        // Wait for the saved position before presenting the document.
        if self.dashboard.is_loading() {
            return dashboard_changed || graphics_changed;
        }

        let reader = self.reader.as_mut().filter(|reader| reader.is_loading());
        let selected = reader.as_ref().map(|reader| &reader.paper.id);
        let outcome = self
            .pdf_loads
            .as_mut()
            .and_then(|loads| loads.poll(selected));

        if let (Some(reader), Some(outcome)) = (reader, outcome) {
            let resume = self.dashboard.position(&reader.paper.id);
            reader.finish_open(outcome, resume);
            return true;
        }

        dashboard_changed || graphics_changed
    }

    pub fn take_discovery_update(&mut self) -> Option<Request> {
        self.discovery.take_update()
    }

    pub fn finish_discovery(&mut self, completion: Completion) -> bool {
        self.discovery.finish(completion)
    }

    pub fn selected_paper(&self) -> Option<&Paper> {
        if self.destination == Destination::Discover {
            return self.discovery.selected_paper();
        }

        None
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ControlFlow<()> {
        if key.kind == KeyEventKind::Release {
            return ControlFlow::Continue(());
        }

        if (key.code, key.modifiers) == (KeyCode::Char('c'), KeyModifiers::CONTROL) {
            return ControlFlow::Break(());
        }

        let discovering = self.destination == Destination::Discover && self.reader.is_none();
        if discovering && self.discovery.handle_input(key) {
            return ControlFlow::Continue(());
        }

        match (key.code, key.modifiers) {
            (KeyCode::Char('q'), KeyModifiers::NONE) => return ControlFlow::Break(()),
            (KeyCode::Tab, KeyModifiers::NONE) => self.focus = self.focus.next(),
            (KeyCode::BackTab, _) | (KeyCode::Tab, KeyModifiers::SHIFT) => {
                self.focus = self.focus.previous();
            }
            (KeyCode::Esc, KeyModifiers::NONE) if self.reader.is_some() => {
                self.close_reader();
                self.focus = Focus::Content;
            }
            (code, KeyModifiers::NONE | KeyModifiers::SHIFT) if discovering => {
                self.handle_discovery_key(code);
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
            self.close_reader();
        }
    }

    fn close_reader(&mut self) {
        self.reader = None;
        self.graphics.get_mut().clear();
        if let Some(loads) = &mut self.pdf_loads {
            loads.cancel_queued();
        }
    }

    fn handle_discovery_key(&mut self, key: KeyCode) {
        match self.discovery.handle_key(key, &mut self.focus) {
            Some(discovery::Action::ShowDashboard) => self.navigate(Destination::Dashboard),
            Some(discovery::Action::OpenPaper(paper)) => self.open(paper),
            None => {}
        }
    }

    fn handle_content_key(&mut self, key: KeyCode) {
        if let Some(reader) = &mut self.reader {
            match reader.handle_key(key, self.graphics.get_mut()) {
                Some(reader::Action::Save) => {
                    self.dashboard.save(reader.paper.clone(), reader.position);
                }
                Some(reader::Action::PositionChanged) => {
                    self.dashboard
                        .update_position(&reader.paper.id, reader.position);
                }
                Some(reader::Action::Retry) => {
                    if let Some(loads) = &mut self.pdf_loads {
                        loads.request(&reader.paper, LoadMode::Retry);
                        reader.begin_retry();
                    }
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
