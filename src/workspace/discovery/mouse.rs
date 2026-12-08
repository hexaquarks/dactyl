use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use crate::{
    paper::PaperId,
    scrollbar::{ListScroll, Scroll},
};

use super::{Pane, findings_view::Viewport, tree::CategoryList};

pub(super) enum Target {
    Cancel,
    Primary,
    TogglePane,
    Feed,
    Date,
    ClearQuery,
    Field(Pane),
    CategoryList(CategoryList),
    Star(usize),
    Choice(Pane, usize),
    Abstract,
    ShowAbstract,
    Findings,
}

#[derive(Default)]
pub(super) struct HitAreas {
    screen: Rect,
    buttons: [Rect; 4],
    pub(super) categories: Panel,
    pub(super) category_tabs: [(Rect, CategoryList); 2],
    pub(super) stars: Vec<(Rect, usize)>,
    pub(super) papers: Panel,
    pub(super) pane_toggle: Rect,
    pub(super) clear_query: Rect,
    pub(super) abstract_body: Rect,
    pub(super) findings: Viewport,
    preview_paper: Option<PaperId>,
    preview_abstract: ListScroll,
}

impl HitAreas {
    pub(super) fn reset(&mut self, screen: Rect, buttons: [Rect; 4]) {
        if self.screen != screen {
            self.findings.end_drag();
            self.preview_abstract.cancel_drag();
        }
        self.screen = screen;
        self.buttons = buttons;
        self.pane_toggle = Rect::default();
        self.clear_query = Rect::default();
        self.abstract_body = Rect::default();
        self.preview_abstract.clear_geometry();
        self.findings.clear_geometry();
        self.categories.clear();
        self.category_tabs = [(Rect::default(), CategoryList::All); 2];
        self.stars.clear();
        self.papers.clear();
    }

    pub(super) fn hover_actions(&self, frame: &mut ratatui::Frame, hover: &crate::theme::Hover) {
        let controls = [
            self.pane_toggle,
            self.clear_query,
            self.papers.feed,
            self.papers.date,
        ];
        let tabs = self.category_tabs.iter().map(|&(area, _)| area);
        let stars = self.stars.iter().map(|&(area, _)| area);

        hover.paint_all(
            frame,
            self.buttons
                .into_iter()
                .chain(controls)
                .chain(tabs)
                .chain(stars),
        );

        let rows = self
            .panels()
            .into_iter()
            .flat_map(|(_, panel)| panel.choices.iter().map(|hit| hit.area));
        hover.paint_rows(frame, rows);
    }

    pub(super) fn target(&self, mouse: MouseEvent, screen: Rect) -> Option<Target> {
        if self.screen != screen {
            return None;
        }

        let position = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => self.click(position),
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if self.abstract_body.contains(position) =>
            {
                Some(Target::Abstract)
            }
            _ => None,
        }
    }

    pub(super) fn wheel(&mut self, mouse: MouseEvent, screen: Rect) -> bool {
        self.screen == screen
            && (self.categories.scroll.wheel(mouse) || self.papers.scroll.wheel(mouse))
    }

    pub(super) fn preview_abstract(&mut self, paper: &PaperId) -> &mut ListScroll {
        if self.preview_paper.as_ref() != Some(paper) {
            self.preview_paper = Some(paper.clone());
            self.preview_abstract = ListScroll::default();
        }

        &mut self.preview_abstract
    }

    pub(super) fn scroll_preview_abstract(&mut self, mouse: MouseEvent, screen: Rect) -> bool {
        self.screen == screen
            && (self.preview_abstract.wheel(mouse) || self.preview_abstract.mouse(mouse).is_some())
    }

    pub(super) fn scrollbar(&mut self, mouse: MouseEvent, screen: Rect) -> Option<(Pane, Scroll)> {
        if self.screen != screen {
            self.cancel_drag();
            return None;
        }

        self.categories
            .scroll
            .mouse(mouse)
            .map(|scroll| (Pane::Categories, scroll))
            .or_else(|| {
                self.papers
                    .scroll
                    .mouse(mouse)
                    .map(|scroll| (Pane::Papers, scroll))
            })
    }

    pub(super) fn cancel_drag(&mut self) {
        self.categories.scroll.cancel_drag();
        self.papers.scroll.cancel_drag();
        self.findings.end_drag();
        self.preview_abstract.cancel_drag();
    }

    pub(super) fn scroll_findings(&mut self, mouse: MouseEvent, screen: Rect) -> bool {
        if self.screen != screen || !self.findings.mouse(mouse) {
            return false;
        }

        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            self.categories.scroll.cancel_drag();
            self.papers.scroll.cancel_drag();
        }

        true
    }

    fn click(&self, position: Position) -> Option<Target> {
        if self.pane_toggle.contains(position) {
            return Some(Target::TogglePane);
        }
        let [cancel, primary, findings, abstract_button] = self.buttons;
        if cancel.contains(position) {
            return Some(Target::Cancel);
        }
        if primary.contains(position) {
            return Some(Target::Primary);
        }
        if findings.contains(position) {
            return Some(Target::Findings);
        }
        if abstract_button.contains(position) {
            return Some(Target::ShowAbstract);
        }

        if self.clear_query.contains(position) {
            return Some(Target::ClearQuery);
        }
        if self.papers.feed.contains(position) {
            return Some(Target::Feed);
        }
        if self.papers.date.contains(position) {
            return Some(Target::Date);
        }

        for (area, list) in self.category_tabs {
            if area.contains(position) {
                return Some(Target::CategoryList(list));
            }
        }
        if let Some(index) = choice_at(&self.stars, position) {
            return Some(Target::Star(index));
        }

        for (pane, panel) in self.panels() {
            if panel.field.contains(position) {
                return Some(Target::Field(pane));
            }
            if let Some(index) = panel.choice_at(position) {
                return Some(Target::Choice(pane, index));
            }
        }

        None
    }

    fn panels(&self) -> [(Pane, &Panel); 2] {
        [
            (Pane::Categories, &self.categories),
            (Pane::Papers, &self.papers),
        ]
    }
}

#[derive(Default)]
pub(super) struct Panel {
    pub(super) field: Rect,
    pub(super) feed: Rect,
    pub(super) date: Rect,
    pub(super) scroll: ListScroll,
    pub(super) choices: Vec<ChoiceHit>,
    pub(super) items: Vec<usize>,
}

impl Panel {
    fn clear(&mut self) {
        self.field = Rect::default();
        self.feed = Rect::default();
        self.date = Rect::default();
        self.choices.clear();
        self.items.clear();
        self.scroll.clear_geometry();
    }

    fn choice_at(&self, position: Position) -> Option<usize> {
        self.choices
            .iter()
            .find(|hit| hit.area.contains(position))
            .map(|hit| hit.index)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ChoiceHit {
    pub(super) area: Rect,
    pub(super) index: usize,
    pub(super) first_line_visible: bool,
}

fn choice_at(choices: &[(Rect, usize)], position: Position) -> Option<usize> {
    choices
        .iter()
        .find(|(area, _)| area.contains(position))
        .map(|&(_, index)| index)
}
