use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

pub(super) const REMOVE_PAPER_KEY: char = 'x';
pub(super) const REMOVE_PAPER_HINT: &str = "x";
pub(super) const CLEAR_SAVED_FILTERS_KEY: char = 'c';
pub(super) const CLEAR_SAVED_FILTERS_HINT: &str = "c";
pub(super) const OPEN_QUEUE_KEY: char = 'o';
pub(super) const OPEN_QUEUE_HINT: &str = "o";
pub(super) const ACTIONS_KEY: char = 'a';
pub(super) const ACTIONS_HINT: &str = "a";
pub(super) const EDITOR_ACTIONS_KEY: char = 'g';
pub(super) const EDITOR_ACTIONS_HINT: &str = "Ctrl-g";
pub(super) const ABSTRACT_KEY: char = 'b';
pub(super) const ABSTRACT_HINT: &str = "b";
pub(super) const ADD_PAPERS_KEY: char = '+';
pub(super) const ADD_PAPERS_HINT: &str = "+";
pub(super) const ATTACH_EVIDENCE_KEY: char = 'e';
pub(super) const ATTACH_EVIDENCE_HINT: &str = "e";
pub(super) const EDITOR_SAVE_HINT: &str = "Ctrl-s";
pub(super) const NOTEBOOK_SOURCES_KEY: char = 't';
pub(super) const NOTEBOOK_SOURCES_HINT: &str = "Ctrl-t";
pub(super) const EDITOR_PREVIEW_KEY: char = 'l';
pub(super) const EDITOR_PREVIEW_HINT: &str = "Ctrl-l";
pub(super) const EDITOR_RECOVERY_KEY: char = 'z';
pub(super) const EDITOR_RECOVERY_HINT: &str = "Ctrl-z";
pub(super) const SETTINGS_KEY: char = 's';
pub(super) const KEYBINDINGS_KEY: char = '?';
pub(super) const OPEN_NOTEBOOK_KEY: char = 'o';
pub(super) const OPEN_NOTEBOOK_HINT: &str = "Ctrl-o";

// Match Texo's tmux-style repeat window for uppercase resize commands.
const RESIZE_REPEAT_WINDOW: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Prefix {
    pub(super) armed: bool,
    resize_repeat_until: Option<Instant>,
}

pub(super) enum PrefixInput {
    Pass,
    Pending,
    Action(KeyCode),
}

impl Prefix {
    pub(super) const LABEL: &str = "Ctrl-x";

    pub(super) fn handle(&mut self, event: KeyEvent) -> PrefixInput {
        self.handle_at(event, Instant::now())
    }

    pub(super) fn cancel(&mut self) {
        self.armed = false;
        self.resize_repeat_until = None;
    }

    fn handle_at(&mut self, event: KeyEvent, now: Instant) -> PrefixInput {
        if event.kind == KeyEventKind::Release {
            return PrefixInput::Pending;
        }

        if self.armed {
            if event.kind == KeyEventKind::Repeat {
                return PrefixInput::Pending;
            }

            self.armed = false;
            // Enhanced keyboard protocols retain Shift on uppercase keys and '?'.
            let shifted_action = event.modifiers == KeyModifiers::SHIFT
                && matches!(event.code, KeyCode::Char('A'..='Z' | '?'));
            let action_modifiers = event.modifiers.is_empty() || shifted_action;

            return if action_modifiers && event.code != KeyCode::Esc {
                self.record_resize_repeat(event, now);
                PrefixInput::Action(event.code)
            } else {
                self.resize_repeat_until = None;
                PrefixInput::Pending
            };
        }

        if event.code == KeyCode::Char('x') && event.modifiers == KeyModifiers::CONTROL {
            self.armed = true;
            self.resize_repeat_until = None;
            return PrefixInput::Pending;
        }

        let can_repeat_resize = self
            .resize_repeat_until
            .is_some_and(|deadline| now < deadline);
        if can_repeat_resize && is_resize_key(event) {
            self.record_resize_repeat(event, now);
            return PrefixInput::Action(event.code);
        }

        self.resize_repeat_until = None;
        PrefixInput::Pass
    }

    fn record_resize_repeat(&mut self, event: KeyEvent, now: Instant) {
        self.resize_repeat_until = is_resize_key(event).then_some(now + RESIZE_REPEAT_WINDOW);
    }
}

fn is_resize_key(event: KeyEvent) -> bool {
    matches!(event.code, KeyCode::Char('H' | 'J' | 'K' | 'L'))
        && (event.modifiers.is_empty() || event.modifiers == KeyModifiers::SHIFT)
}
