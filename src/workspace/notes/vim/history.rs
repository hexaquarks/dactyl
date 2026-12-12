use std::collections::VecDeque;

use ratatui_textarea::{DataCursor, TextArea};

use super::{HISTORY_EDITS, jump};

// TextArea records each primitive edit separately. Store only the boundaries
// and cursor positions needed to undo or redo one complete Vim command.
#[derive(Clone, Copy)]
pub(super) struct UndoGroup {
    pub(super) before: DataCursor,
    pub(super) after: DataCursor,
    pub(super) steps: usize,
}

#[derive(Default)]
pub(super) struct History {
    undo: VecDeque<UndoGroup>,
    redo: Vec<UndoGroup>,
    undo_steps: usize,
}

impl History {
    pub(super) fn record(&mut self, group: UndoGroup) {
        if group.steps == 0 {
            return;
        }

        self.redo.clear();
        self.push(group);
    }

    fn push(&mut self, mut group: UndoGroup) {
        group.steps = group.steps.min(HISTORY_EDITS);
        self.undo_steps += group.steps;
        self.undo.push_back(group);

        while self.undo_steps > HISTORY_EDITS {
            let oldest = self
                .undo
                .pop_front()
                .expect("history contains the new group");
            self.undo_steps -= oldest.steps;
        }
    }

    pub(super) fn step(&mut self, widget: &mut TextArea<'_>, redo: bool) -> bool {
        let group = if redo {
            self.redo.pop()
        } else {
            self.undo
                .pop_back()
                .inspect(|group| self.undo_steps -= group.steps)
        };

        let operation = |widget: &mut TextArea<'_>| {
            if redo { widget.redo() } else { widget.undo() }
        };

        let Some(group) = group else {
            // Keep the order when undo crosses the boundary into Standard edits.
            let cursor = widget.cursor();
            if !operation(widget) {
                return false;
            }
            if !redo {
                self.redo.push(UndoGroup {
                    before: widget.cursor(),
                    after: cursor,
                    steps: 1,
                });
            }
            return true;
        };

        let mut applied = 0;
        while applied < group.steps && operation(widget) {
            applied += 1;
        }

        if redo {
            jump(widget, group.after);
            self.push(group);
        } else {
            jump(widget, group.before);
            self.redo.push(group);
        }

        applied > 0
    }
}
