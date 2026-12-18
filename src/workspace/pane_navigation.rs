use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use super::{Focus, PaneSizes, Workspace, view::WorkspaceLayout};

pub(super) const MIN_PANE_WIDTH: u16 = 8;
const MIN_UPPER_HEIGHT: u16 = 3;
const PANE_BORDER_ROWS: u16 = 2;
const READER_FOOTER_ROWS: u16 = 2;
const PANE_BORDER_COLUMNS: u16 = 2;
pub(super) const MIN_CHAT_WIDTH: u16 = super::paper_side::SEGMENTS_WIDTH + PANE_BORDER_COLUMNS;
pub(super) const MIN_CHAT_HEIGHT: u16 = 10;
const PANE_RESIZE_CELLS: i32 = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Divider {
    Sidebar,
    ChatHorizontal,
    ChatVertical,
}

#[derive(Clone, Copy)]
struct Split {
    divider: Divider,
    before: Rect,
    after: Rect,
}

#[derive(Clone, Copy)]
pub(super) struct PaneDrag {
    split: Split,
    pointer_start: u16,
    original_sizes: PaneSizes,
}

impl Workspace {
    pub(super) fn focus_pane(&mut self, focus: Focus) {
        if focus == Focus::Assistant && (self.browse.is_some() || self.active_document().is_none())
        {
            return;
        }

        let previous = self.focus.get();
        if focus == previous {
            return;
        }

        if previous == Focus::Assistant {
            self.assistant.clear_citation_focus();
        }

        if focus == Focus::Navigation {
            self.last_work_pane = previous;
        }

        self.zoom = None;
        self.focus.set(focus);
    }

    pub(super) fn cycle_pane(&mut self, reverse: bool) {
        let neighbor = |focus| {
            if reverse {
                Focus::previous(focus)
            } else {
                Focus::next(focus)
            }
        };
        let mut focus = neighbor(self.focus.get());
        while (focus == Focus::Navigation && !self.wide_tree_visible)
            || (focus == Focus::Assistant
                && (self.browse.is_some() || self.active_document().is_none()))
        {
            focus = neighbor(focus);
        }
        self.focus_pane(focus);
    }

    pub(super) fn show_tree(&mut self) {
        self.wide_tree_visible = true;
        self.focus_pane(Focus::Navigation);
    }

    pub(super) fn toggle_treeview(&mut self, area: Rect) {
        if !super::view::fits_wide_panes(area) {
            let target = if self.focus.get() == Focus::Navigation {
                self.last_work_pane
            } else {
                Focus::Navigation
            };
            self.focus_pane(target);
            return;
        }

        if !self.wide_tree_visible {
            self.show_tree();
        } else {
            self.wide_tree_visible = false;
            if self.focus.get() == Focus::Navigation {
                self.focus_pane(Focus::Content);
            }
        }
    }

    pub(super) fn select_directional_pane(&mut self, direction: char, area: Rect) {
        self.zoom = None;

        // In compact layouts, the library takes the paper's place until focus moves right.
        if self.focus.get() == Focus::Navigation && direction == 'l' {
            self.focus_pane(Focus::Content);
            return;
        }

        let layout = self.workspace_layout(area);
        if let Some(focus) = neighboring_pane(&layout, self.focus.get(), direction) {
            self.focus_pane(focus);
        }
    }

    pub(super) fn toggle_workspace_expansion(&mut self) {
        if self.focus.get() == Focus::Navigation || self.active_document().is_none() {
            return;
        }

        self.zoom = if self.zoom == Some(self.focus.get()) {
            None
        } else {
            Some(self.focus.get())
        };
    }

    pub(super) fn resize_directional_pane(&mut self, direction: char, area: Rect) {
        let horizontal = matches!(direction, 'H' | 'L');
        let forward = matches!(direction, 'L' | 'J');
        let movement = if forward {
            PANE_RESIZE_CELLS
        } else {
            -PANE_RESIZE_CELLS
        };

        if horizontal && self.discovery_has_focus() && self.discovery.resize_subjects(movement) {
            return;
        }

        self.zoom = None;
        let layout = self.workspace_layout(area);
        let current = layout.pane(self.focus.get());

        // As in Texo, move the right/bottom divider first, or the opposite edge at the outside.
        let split = splits(&layout)
            .filter(|split| split.horizontal() == horizontal)
            .filter(|split| current == split.before || current == split.after)
            .min_by_key(|split| split.before != current);
        if let Some(split) = split {
            self.resize_split(split, movement);
            self.dashboard.remember_pane_sizes(self.pane_sizes);
        }
    }

    pub(super) fn handle_pane_drag(&mut self, mouse: MouseEvent, area: Rect) -> bool {
        let position = Position::new(mouse.column, mouse.row);
        if let Some(drag) = self.pane_drag.take()
            && matches!(
                mouse.kind,
                MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
            )
        {
            let pointer = drag.split.pointer(position);
            let movement = i32::from(pointer) - i32::from(drag.pointer_start);
            self.pane_sizes = drag.original_sizes;
            self.resize_split(drag.split, movement);
            self.dashboard.remember_pane_sizes(self.pane_sizes);

            if mouse.kind == MouseEventKind::Drag(MouseButton::Left) {
                self.pane_drag = Some(drag);
            }
            return true;
        }

        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return false;
        }

        let layout = self.workspace_layout(area);
        let Some(split) = splits(&layout).find(|split| split.contains(position)) else {
            return false;
        };

        self.pane_drag = Some(PaneDrag {
            split,
            pointer_start: split.pointer(position),
            original_sizes: self.pane_sizes,
        });
        true
    }

    pub(super) fn reset_pane_sizes(&mut self) {
        self.discovery.subject_width = None;
        self.pane_sizes = PaneSizes::default();
        self.dashboard.remember_pane_sizes(self.pane_sizes);
    }

    pub(super) fn minimum_upper_height(&self) -> u16 {
        if self.focus.get() != Focus::Navigation
            && let Some(reader) = &self.reader
        {
            return PANE_BORDER_ROWS
                + READER_FOOTER_ROWS
                + reader.minimum_compact_height(&self.dashboard);
        }

        MIN_UPPER_HEIGHT
    }

    fn resize_split(&mut self, split: Split, movement: i32) {
        let (before, after, minimum_before, minimum_after) = match split.divider {
            Divider::Sidebar => (
                split.before.width,
                split.after.width,
                MIN_PANE_WIDTH,
                MIN_PANE_WIDTH,
            ),
            Divider::ChatHorizontal => (
                split.before.width,
                split.after.width,
                MIN_PANE_WIDTH,
                MIN_CHAT_WIDTH,
            ),
            Divider::ChatVertical => (
                split.before.height,
                split.after.height,
                self.minimum_upper_height(),
                MIN_CHAT_HEIGHT,
            ),
        };
        let total = before + after;
        let size = clamp_split_size(
            i32::from(before) + movement,
            total,
            minimum_before,
            minimum_after,
        );
        if size == before {
            return;
        }

        match split.divider {
            Divider::Sidebar => self.pane_sizes.sidebar = Some(size),
            Divider::ChatHorizontal => {
                let mut chat = total - size;
                if !self.wide_tree_visible {
                    let visible_content =
                        total - super::view::sidebar_width(total, self.pane_sizes, true);
                    chat = super::view::scale_pane_width(chat, total, visible_content);
                }
                self.pane_sizes.chat = Some(chat);
            }
            Divider::ChatVertical => self.pane_sizes.upper = Some(size),
        }
    }
}

pub(super) fn clamp_split_size(
    requested: i32,
    total: u16,
    minimum_before: u16,
    minimum_after: u16,
) -> u16 {
    let maximum = total - minimum_after;
    let minimum = minimum_before.min(maximum);
    requested.clamp(i32::from(minimum), i32::from(maximum)) as u16
}

impl Split {
    fn horizontal(self) -> bool {
        self.divider != Divider::ChatVertical
    }

    fn pointer(self, position: Position) -> u16 {
        if self.horizontal() {
            position.x
        } else {
            position.y
        }
    }

    fn contains(self, position: Position) -> bool {
        // The two cells adjoining a split are drag handles in Texo.
        if self.horizontal() {
            let boundary = self.after.x;
            position.x >= boundary - 1
                && position.x <= boundary
                && position.y >= self.before.y.max(self.after.y)
                && position.y < self.before.bottom().min(self.after.bottom())
        } else {
            let boundary = self.after.y;
            position.y >= boundary - 1
                && position.y <= boundary
                && position.x >= self.before.x.max(self.after.x)
                && position.x < self.before.right().min(self.after.right())
        }
    }
}

fn splits(layout: &WorkspaceLayout) -> impl Iterator<Item = Split> {
    let tree = layout.tree;
    let paper = layout.paper;
    let chat = layout.chat;
    let workspace = if paper.is_empty() { chat } else { paper };
    let upper = if paper.is_empty() { tree } else { paper };

    [
        Split {
            divider: Divider::Sidebar,
            before: tree,
            after: workspace,
        },
        Split {
            divider: Divider::ChatHorizontal,
            before: paper,
            after: chat,
        },
        Split {
            divider: Divider::ChatVertical,
            before: upper,
            after: chat,
        },
    ]
    .into_iter()
    .filter(|split| {
        let before = split.before;
        let after = split.after;
        if before.is_empty() || after.is_empty() {
            return false;
        }

        if split.horizontal() {
            before.right() == after.x
                && before.y == after.y
                && before.width + after.width >= 2 * MIN_PANE_WIDTH
        } else {
            before.bottom() == after.y
                && before.x == after.x
                && before.height + after.height >= MIN_UPPER_HEIGHT + MIN_CHAT_HEIGHT
        }
    })
}

fn neighboring_pane(layout: &WorkspaceLayout, focus: Focus, direction: char) -> Option<Focus> {
    let current = layout.pane(focus);
    if current.is_empty() {
        return None;
    }

    layout.panes().into_iter().find_map(|(candidate, pane)| {
        if candidate == focus || pane.is_empty() {
            return None;
        }

        let overlaps_rows = pane.y < current.bottom() && current.y < pane.bottom();
        let overlaps_columns = pane.x < current.right() && current.x < pane.right();
        let adjacent = match direction {
            'h' => pane.right() == current.x && overlaps_rows,
            'l' => pane.x == current.right() && overlaps_rows,
            'k' => pane.bottom() == current.y && overlaps_columns,
            'j' => pane.y == current.bottom() && overlaps_columns,
            _ => false,
        };
        adjacent.then_some(candidate)
    })
}
