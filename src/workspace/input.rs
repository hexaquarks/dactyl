use std::ops::ControlFlow;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use zeroize::Zeroize;

use crate::{assistant::CitationKey, paper::Paper, scrollbar::is_wheel};

use super::{
    Destination, Focus, Workspace,
    all_notes::NOTE_KEY,
    confirmation::{Confirmation, ConfirmedAction, DialogAction},
    keybindings::{
        ACTIONS_KEY, ATTACH_EVIDENCE_KEY, CLEAR_SAVED_FILTERS_KEY, EDITOR_ACTIONS_KEY,
        KEYBINDINGS_KEY, OPEN_NOTEBOOK_KEY, OPEN_QUEUE_KEY, PrefixInput, REMOVE_PAPER_KEY,
        SETTINGS_KEY,
    },
    paper_side,
    research::SavedMemberships,
    settings::SettingsDialog,
    shortcut_help::ShortcutHelp,
    view,
};

fn reader_wheel_key(kind: MouseEventKind) -> Option<KeyCode> {
    match kind {
        MouseEventKind::ScrollUp => Some(KeyCode::Up),
        MouseEventKind::ScrollDown => Some(KeyCode::Down),
        MouseEventKind::ScrollLeft => Some(KeyCode::Char('[')),
        MouseEventKind::ScrollRight => Some(KeyCode::Char(']')),
        _ => None,
    }
}

impl Workspace {
    pub fn saving_chat_model(&self) -> bool {
        self.assistant.saving_model()
    }

    pub fn vim_insert_cursor(&self) -> bool {
        if self.notebook_screen() {
            return self.focus.get() == Focus::Content
                && !self.overlay_open()
                && self.notebook.vim_inserting();
        }

        if self.notes_focused() {
            return self.all_notes.editor.vim_inserting();
        }
        self.notes.visible && self.notes.vim_inserting() && self.paper_side_has_focus()
    }

    pub fn accepts_paste(&self) -> bool {
        if self.notes_screen() || self.notebook_screen() || self.notebook.capture.is_some() {
            return true;
        }
        if self.questions.overlay_open() {
            return true;
        }
        if self.project_ui.has_dialog() {
            return true;
        }

        // Bracket pastes on lists too, so clipboard text cannot trigger local shortcuts.
        self.shortcuts.is_some()
            || self.settings.is_some()
            || self.actions.is_some()
            || self.inbox_overlay_open()
            || self.accepts_provider_paste()
            || self.discovery_has_focus()
            || self.confirmation.is_some()
            || self.selected_library_paper().is_some()
            || self.queue_has_focus()
            || (self.focus.get() == Focus::Content
                && self.project_screen()
                && matches!(self.destination, Destination::ProjectPapers(_)))
            || self.library_field_has_focus()
            || self.paper_side_has_focus()
    }

    pub(super) fn discovery_has_focus(&self) -> bool {
        self.browse.is_some() && self.focus.get() == Focus::Content && !self.overlay_open()
    }

    pub fn accepts_provider_paste(&self) -> bool {
        self.confirmation.is_none() && self.assistant.accepts_provider_paste()
    }

    pub fn handle_paste(&mut self, mut text: String) -> bool {
        if let Some(help) = &mut self.shortcuts {
            let handled = help.paste(&text);
            text.zeroize();
            return handled;
        }

        if self.settings.is_some() {
            text.zeroize();
            return false;
        }

        if self.notebook.capture.is_some() {
            return self.notebook.paste(&text);
        }
        if self.notes_focused() && !self.overlay_open() {
            self.prefix.cancel();
            return self.all_notes.paste(&text, self.editor_input_mode());
        }
        if self.notebook_screen() && self.focus.get() == Focus::Content && !self.overlay_open() {
            self.prefix.cancel();
            return self.notebook.paste(&text);
        }
        if self.questions.overlay_open() {
            return self.questions.paste(&text);
        }
        if self.project_ui.has_dialog() {
            return self.project_ui.paste(&text);
        }

        if self.inbox_overlay_open() {
            return self.handle_inbox_overlay(Event::Paste(text));
        }

        if self.accepts_provider_paste() {
            return self.assistant.handle_provider_dialog(Event::Paste(text));
        }

        if self.discovery_has_focus() && self.discovery.handle_paste(&text) {
            return true;
        }

        if self.library_field_has_focus() && self.dashboard.paste(&text) {
            return true;
        }

        if self.paper_side_has_focus() {
            self.cancel_pending_input();
            if self.notes.visible {
                let mode = self.editor_input_mode();
                return self.notes.handle_paste(&text, mode);
            }

            self.assistant.paste_into_draft(&text);

            return true;
        }

        // A queued paste can arrive after its text field has lost ownership.
        text.zeroize();
        false
    }

    fn compact_tree_visible(&self, screen: Rect) -> bool {
        self.focus.get() == Focus::Navigation && !view::fits_wide_panes(screen)
    }

    fn library_field_has_focus(&self) -> bool {
        self.destination == Destination::Saved
            && self.focus.get() == Focus::Content
            && self.browse.is_none()
            && self.reader.is_none()
            && self.dashboard.editing_filter()
            && !self.overlay_open()
    }

    fn paper_side_has_focus(&self) -> bool {
        self.focus.get() == Focus::Assistant
            && self.browse.is_none()
            && !self.overlay_open()
            && self.active_document().is_some()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ControlFlow<()> {
        if key.kind == KeyEventKind::Release {
            return ControlFlow::Continue(());
        }

        self.pane_drag = None;
        self.graphics.get_mut().end_drag();
        self.cancel_list_drags();
        if self.confirmation.is_some() {
            self.handle_confirmation(Event::Key(key), self.screen.get());
            return if self.quit_confirmed {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            };
        }
        if self.questions.overlay_open() {
            self.handle_question_key(key);
            return ControlFlow::Continue(());
        }
        if self.project_ui.has_dialog() {
            self.handle_project_key(key);
            return ControlFlow::Continue(());
        }
        if self.is_quit_shortcut(key) {
            return self.request_quit();
        }
        if self.assistant.handle_provider_dialog(Event::Key(key)) {
            return ControlFlow::Continue(());
        }
        if self.notebook_dialog_key(key) {
            return ControlFlow::Continue(());
        }
        if self.handle_actions(Event::Key(key), self.screen.get()) {
            return ControlFlow::Continue(());
        }

        if let Some(help) = self.shortcuts.as_mut() {
            if help.handle(Event::Key(key), self.screen.get()) {
                self.shortcuts = None;
            }
            return ControlFlow::Continue(());
        }
        if self.handle_settings(Event::Key(key), self.screen.get()) {
            return ControlFlow::Continue(());
        }
        if self.handle_inbox_overlay(Event::Key(key)) {
            return ControlFlow::Continue(());
        }
        match self.prefix.handle(key) {
            PrefixInput::Pending => return ControlFlow::Continue(()),
            PrefixInput::Action(KeyCode::Char('q')) => return self.request_quit(),
            PrefixInput::Action(KeyCode::Char(command)) => {
                self.handle_prefix_action(command, self.screen.get());
                return ControlFlow::Continue(());
            }
            PrefixInput::Action(_) => return ControlFlow::Continue(()),
            PrefixInput::Pass => {}
        }

        // Escape belongs to the visible tree. A hidden Browse draft or reader must stay open.
        if key.code == KeyCode::Esc && self.compact_tree_visible(self.screen.get()) {
            return ControlFlow::Continue(());
        }

        if self.notes_focused() && self.all_notes.typing() {
            self.notes_key(key);
            return ControlFlow::Continue(());
        }

        if (key.code, key.modifiers) == (KeyCode::Char(OPEN_QUEUE_KEY), KeyModifiers::NONE)
            && let Some(id) = self.queue_shortcut_target().cloned()
        {
            self.open_queue_entry(id);
        } else if (key.code, key.modifiers) == (KeyCode::Char('d'), KeyModifiers::CONTROL)
            && !(self.notes.visible
                && self.paper_side_has_focus()
                && self.editor_input_mode() == super::EditorInputMode::Vim)
            && (!self.notebook_screen()
                || (!self.notebook.is_editing() && !self.notebook.sources_open()))
        {
            self.show_discovery();
        } else if (key.code, key.modifiers)
            == (KeyCode::Char(OPEN_NOTEBOOK_KEY), KeyModifiers::CONTROL)
            && self.notebook.appended.is_some()
        {
            self.open_appended_notebook();
        } else if self.browse.is_some() {
            self.handle_browse_key(key);
        } else if self.library_field_has_focus() {
            self.dashboard.handle_key(key);
        } else {
            self.handle_pane_key(key);
        }
        ControlFlow::Continue(())
    }

    fn handle_browse_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Char('t'), KeyModifiers::CONTROL) => self.toggle_treeview(self.screen.get()),
            (KeyCode::Esc, KeyModifiers::NONE) => self.handle_discovery_key(key),
            (code, KeyModifiers::NONE) if self.focus.get() == Focus::Navigation => {
                self.handle_tree_key(code);
            }
            (KeyCode::Char(ACTIONS_KEY), KeyModifiers::NONE) if self.action_target().is_some() => {
                self.open_actions();
            }
            _ if self.focus.get() == Focus::Content => self.handle_discovery_key(key),
            _ => {}
        }
    }

    fn note_shortcut_target(&self) -> Option<&Paper> {
        match self.destination {
            Destination::Saved | Destination::ReadingQueue if self.reader.is_none() => {
                self.action_target().map(|(paper, _)| paper)
            }
            _ => self.paper_row_note(),
        }
    }

    fn handle_pane_key(&mut self, key: KeyEvent) {
        let tab = matches!(key.code, KeyCode::Tab | KeyCode::BackTab);
        if self.notes_focused()
            && !tab
            && key.code != KeyCode::Char('?')
            && !key.modifiers.contains(KeyModifiers::CONTROL)
        {
            self.notes_key(key);
            return;
        }
        if self.focus.get() == Focus::Content
            && (key.code, key.modifiers) == (KeyCode::Char(NOTE_KEY), KeyModifiers::NONE)
            && let Some(paper) = self.note_shortcut_target().cloned()
        {
            self.edit_paper_note(paper);
            return;
        }

        let help = key.code == KeyCode::Char('?') && !self.notebook.is_editing();
        if self.notebook_screen()
            && self.focus.get() == Focus::Content
            && (!tab || self.notebook.is_editing())
            && !help
        {
            self.notebook_key(key);
            return;
        }

        match (key.code, key.modifiers) {
            (KeyCode::Char(ACTIONS_KEY), KeyModifiers::NONE)
                if self.focus.get() == Focus::Content =>
            {
                self.open_actions();
            }
            (KeyCode::Char(EDITOR_ACTIONS_KEY), KeyModifiers::CONTROL)
                if self.paper_side_has_focus() =>
            {
                self.open_actions();
            }
            (KeyCode::Char(ATTACH_EVIDENCE_KEY), KeyModifiers::NONE)
                if self.focus.get() == Focus::Content && self.evidence_target().is_some() =>
            {
                self.begin_evidence_attachment();
            }
            (KeyCode::Char('t'), KeyModifiers::CONTROL) => self.toggle_treeview(self.screen.get()),
            (KeyCode::Char('j'), KeyModifiers::CONTROL) if self.focus.get() != Focus::Assistant => {
                self.focus_pane(Focus::Assistant);
            }
            (KeyCode::Char('r'), KeyModifiers::NONE) if self.can_retry_saved_library() => {
                self.dashboard.retry_load();
            }
            _ if self.focus.get() == Focus::Assistant && self.handle_right_pane_key(key) => {}
            (KeyCode::Char(REMOVE_PAPER_KEY), KeyModifiers::NONE)
                if self.selected_library_paper().is_some() =>
            {
                self.confirm_library_removal();
            }
            (KeyCode::Char('F'), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if self.queue_has_focus() =>
            {
                self.handle_content_key(KeyCode::Char('F'))
            }
            (KeyCode::Tab, KeyModifiers::NONE)
                if self.focus.get() == Focus::Content && self.question_screen() =>
            {
                self.handle_question_key(key);
            }
            (KeyCode::Tab, KeyModifiers::NONE) => self.cycle_pane(false),
            (KeyCode::BackTab, _) | (KeyCode::Tab, KeyModifiers::SHIFT) => self.cycle_pane(true),
            (KeyCode::Char('?'), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                self.open_shortcut_help()
            }
            (KeyCode::Esc, KeyModifiers::NONE) if self.reader.is_some() => self.return_from_paper(),
            (code, KeyModifiers::NONE) if self.focus.get() == Focus::Navigation => {
                self.handle_tree_key(code)
            }
            (KeyCode::Char('+'), KeyModifiers::SHIFT) if self.inbox_has_focus() => {
                self.handle_inbox_key(KeyCode::Char('+'));
            }
            (code, KeyModifiers::NONE) if self.inbox_has_focus() => self.handle_inbox_key(code),
            (KeyCode::Char('+'), KeyModifiers::SHIFT) if self.focus.get() == Focus::Content => {
                self.handle_content_key(KeyCode::Char('+'))
            }
            (code, KeyModifiers::NONE) if self.focus.get() == Focus::Content => {
                self.handle_content_key(code)
            }
            _ => {}
        }
    }

    pub(super) fn can_retry_saved_library(&self) -> bool {
        if self.destination != Destination::Saved
            || self.browse.is_some()
            || self.overlay_open()
            || !self.dashboard.can_retry()
        {
            return false;
        }

        match self.focus.get() {
            Focus::Navigation => true,
            Focus::Content => self.reader.is_none() && !self.dashboard.editing_filter(),
            Focus::Assistant => false,
        }
    }

    pub(super) fn selected_library_paper(&self) -> Option<&Paper> {
        if self.project_screen() || self.question_screen() || self.notebook_screen() {
            return None;
        }
        match self.focus.get() {
            Focus::Content
                if self.destination == Destination::Saved
                    && self.reader.is_none()
                    && !self.dashboard.editing_filter() =>
            {
                self.dashboard.selected_paper()
            }
            _ => None,
        }
        .filter(|paper| self.dashboard.can_remove(&paper.id))
    }

    fn confirm_library_removal(&mut self) {
        if let Some(paper) = self.selected_library_paper() {
            let memberships = SavedMemberships {
                projects: self.project_ui.projects().memberships(&paper.id),
                queued: self.dashboard.queue.contains(&paper.id),
                finished: self.dashboard.queue.is_finished(&paper.id),
            };
            self.confirmation = Some(Confirmation::remove(paper, memberships));
        }
    }

    fn handle_right_pane_key(&mut self, key: KeyEvent) -> bool {
        if self.notes.visible {
            let mode = self.editor_input_mode();
            let handled = self.notes.handle_key(key, mode);
            self.ensure_noted_paper();
            handled
        } else {
            match self.assistant.citation_key(key) {
                CitationKey::Pass => self.handle_assistant_key(key),
                CitationKey::Handled => true,
                CitationKey::Open(page) => {
                    self.follow_chat_citation(page);
                    true
                }
            }
        }
    }

    fn handle_prefix_action(&mut self, command: char, screen: Rect) {
        match command {
            'h' | 'j' | 'k' | 'l' => self.select_directional_pane(command, screen),
            'H' | 'J' | 'K' | 'L' => self.resize_directional_pane(command, screen),
            '=' => self.reset_pane_sizes(),
            'c' => self.cycle_pane(false),
            'm' => self.select_paper_side(self.paper_side_mode().opposite()),
            'p' => self.focus_pane(Focus::Content),
            'n' => self.show_discovery(),
            't' => self.toggle_treeview(screen),
            'r' => self.show_tree(),
            // The wide workspace has one row of work panes, so both commands use the same zoom.
            'z' | 'u' => self.toggle_workspace_expansion(),
            SETTINGS_KEY => self.open_settings(),
            KEYBINDINGS_KEY => self.open_shortcut_help(),
            _ => {}
        }
    }

    fn select_paper_side(&mut self, mode: paper_side::PaperSideMode) {
        if self.browse.is_some() || self.active_document().is_none() {
            return;
        }

        if mode != self.paper_side_mode() {
            self.assistant.clear_citation_focus();
            self.notes.visible = mode == paper_side::PaperSideMode::Notes;
            self.attach_notes();
        }
        self.focus_pane(Focus::Assistant);
    }

    fn handle_tree_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('f')
                if self.sidebar.saved_selected()
                    && self.dashboard.can_filter()
                    && !self.dashboard.editing_filter() =>
            {
                if self.show_saved_papers() {
                    self.dashboard.handle_key(KeyEvent::from(code));
                }
            }
            KeyCode::Char(CLEAR_SAVED_FILTERS_KEY)
                if self.sidebar.saved_selected()
                    && self.reader.is_none()
                    && !self.dashboard.editing_filter() =>
            {
                self.dashboard.handle_key(KeyEvent::from(code));
            }
            _ => {
                let following = self.discovery.followed_subjects();
                if let Some(action) = self.sidebar.handle_key(code, &following) {
                    self.apply_sidebar_action(action);
                }
            }
        }
    }

    fn open_settings(&mut self) {
        self.cancel_pending_input();
        self.graphics.get_mut().set_occluded(true);
        self.settings = Some(SettingsDialog::new(self.editor_input_mode()));
    }

    pub(super) fn open_shortcut_help(&mut self) {
        self.graphics.get_mut().set_occluded(true);
        self.shortcuts = Some(ShortcutHelp::default());
    }

    pub fn cancel_pending_input(&mut self) {
        self.sidebar.hover(None);
        self.hover.get_mut().clear();
        self.prefix.cancel();
        self.pane_drag = None;
        self.graphics.get_mut().end_drag();
        self.cancel_list_drags();
    }

    fn cancel_list_drags(&mut self) {
        self.all_notes.cancel_drag();
        self.sidebar.cancel_scroll_drag();
        self.dashboard.cancel_scroll_drag();
        self.dashboard.queue.cancel_drag();
        self.discovery.cancel_drag();
        self.inbox.view.cancel_drag();
        self.assistant.cancel_list_drag();
        self.notebook.cancel_drag();
        if let Some(help) = &mut self.shortcuts {
            help.cancel_drag();
        }
    }

    /// Use the last drawn pane to follow pointer movement during a swipe.
    pub fn over_reader(&self, mouse: MouseEvent, screen: Rect) -> bool {
        let point = Position::new(mouse.column, mouse.row);

        self.reader.is_some()
            && self.browse.is_none()
            && !self.overlay_open()
            && self.screen.get() == screen
            && self.reader_pane.get().contains(point)
    }

    /// Route mouse events through the topmost dialog before the workspace. Returns whether to redraw.
    pub fn handle_mouse(&mut self, mouse: MouseEvent, screen: Rect) -> bool {
        if mouse.kind == MouseEventKind::Moved {
            return self.update_mouse_hover(mouse, screen);
        }

        // A click or scroll can arrive without hover support, such as from a terminal
        // that reports button events only. Follow non-move events after tracking starts.
        let hover_changed =
            self.hover.get_mut().has_pointer() && self.update_mouse_hover(mouse, screen);

        // Hit-test the status that was displayed before the mouse event clears the prefix.
        let prefix_was_armed = self.prefix.armed;
        let handled = self.handle_mouse_action(mouse, screen);
        self.prefix.cancel();

        handled || hover_changed || prefix_was_armed
    }

    fn update_mouse_hover(&mut self, mouse: MouseEvent, screen: Rect) -> bool {
        let position = Position::new(mouse.column, mouse.row);
        let point = (self.screen.get() == screen && screen.contains(position)).then_some(position);
        let controls_changed = self.hover.get_mut().move_to(point);
        let sidebar_point = if self.overlay_open() { None } else { point };
        let sidebar_changed = self.sidebar.hover(sidebar_point);

        controls_changed || sidebar_changed
    }

    fn handle_mouse_action(&mut self, mouse: MouseEvent, screen: Rect) -> bool {
        // Rebuilding the layout and sidebar for every tick can leave a reversal
        // queued behind several frames of movement in the old direction.
        if mouse.modifiers.is_empty()
            && let Some(key) = reader_wheel_key(mouse.kind)
            && self.over_reader(mouse, screen)
        {
            self.pane_drag = None;
            self.graphics.get_mut().end_drag();

            self.handle_content_key(key);
            return true;
        }

        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            self.sidebar.cancel_scroll_drag();
            self.dashboard.cancel_scroll_drag();
        }

        if self.confirmation.is_some() {
            self.handle_confirmation(Event::Mouse(mouse), screen);
            return true;
        }
        if self.assistant.handle_provider_dialog(Event::Mouse(mouse)) {
            return true;
        }
        if self.questions.overlay_open() {
            return self.handle_question_mouse(mouse, screen);
        }
        if self.project_ui.has_dialog() {
            return self.handle_project_mouse(mouse, screen);
        }
        if self.notebook_dialog_mouse(mouse, screen) {
            return true;
        }
        if self.handle_actions(Event::Mouse(mouse), screen) {
            return true;
        }
        if let Some(help) = self.shortcuts.as_mut() {
            if help.handle(Event::Mouse(mouse), screen) {
                self.shortcuts = None;
            }
            return true;
        }
        if self.handle_settings(Event::Mouse(mouse), screen) {
            return true;
        }
        if self.handle_inbox_overlay(Event::Mouse(mouse)) {
            return true;
        }

        // A status press can replace the entire content pane before its release arrives.
        // Route even drags and releases to the visible tree, never to the previous pane.
        if self.compact_tree_visible(screen) {
            return self.handle_compact_tree_mouse(mouse, screen);
        }

        if self.browse.is_some() && self.discovery.drag_subjects(mouse, screen) {
            self.focus_pane(Focus::Content);
            return true;
        }

        // Browse can route wheel reports from the last frame's hit areas. Rebuilding
        // the pane layout and favorites for each tick delays queued reversals.
        if self.browse.is_some() && is_wheel(mouse) && self.pane_drag.is_none() {
            return self.screen.get() == screen
                && (self.sidebar.wheel(mouse) || self.handle_discovery_mouse(mouse, screen));
        }

        let filter_focused = self.library_field_has_focus();
        if self.notebook_screen() && self.notebook.scrollbar_mouse(mouse) {
            self.focus_pane(Focus::Content);
            return true;
        }

        let mut layout = self.workspace_layout(screen);
        if (!filter_focused || is_wheel(mouse)) && self.handle_list_mouse(mouse, screen, &layout) {
            return true;
        }
        if self.handle_pane_drag(mouse, screen) {
            self.graphics.get_mut().end_drag();
            return true;
        }
        let point = Position::new(mouse.column, mouse.row);
        if self.screen.get() == screen
            && mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && self.handle_status_click(&mut layout, point, screen)
        {
            return true;
        }
        if self.browse.is_some() {
            return self.handle_browse_mouse(mouse, screen, &layout);
        }
        if filter_focused {
            return self.handle_library_field_mouse(mouse, screen, &layout);
        }
        if self.notes_screen() && self.notes_mouse(mouse, layout.paper) {
            return true;
        }
        if self.notebook_screen()
            && matches!(
                mouse.kind,
                MouseEventKind::Down(MouseButton::Left)
                    | MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown
            )
            && layout.paper.contains(point)
        {
            if !is_wheel(mouse) || !self.notebook.sources_open() {
                self.focus_pane(Focus::Content);
            }
            self.notebook_mouse(mouse);
            return true;
        }
        let content = layout.content_pane(layout.paper);
        if self.handle_question_mouse(mouse, content) || self.handle_project_mouse(mouse, content) {
            return true;
        }

        // Activate only on release over the same link so a drag can select text.
        if mouse.kind == MouseEventKind::Drag(MouseButton::Left) {
            self.assistant.clear_citation_focus();
        }
        if mouse.kind == MouseEventKind::Up(MouseButton::Left)
            && let Some(page) = self.assistant.release_citation(point)
            && self.screen.get() == screen
            && layout.chat.contains(point)
            && !self.notes.visible
        {
            self.follow_chat_citation(page);
            return true;
        }

        self.handle_pdf_drag(mouse) || self.handle_workspace_mouse(mouse, &layout)
    }

    fn handle_compact_tree_mouse(&mut self, mouse: MouseEvent, screen: Rect) -> bool {
        if self.screen.get() != screen {
            self.cancel_list_drags();
            return false;
        }

        if self
            .sidebar
            .scroll_mouse(mouse, &self.discovery.followed_subjects())
        {
            return true;
        }

        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return false;
        }

        let point = Position::new(mouse.column, mouse.row);
        let mut layout = self.workspace_layout(screen);
        self.handle_status_click(&mut layout, point, screen)
            || self.handle_workspace_mouse(mouse, &layout)
    }

    fn handle_library_field_mouse(
        &mut self,
        mouse: MouseEvent,
        screen: Rect,
        layout: &view::WorkspaceLayout,
    ) -> bool {
        if self.screen.get() != screen {
            return false;
        }
        if self.dashboard.scroll_mouse(mouse) {
            return true;
        }

        let point = Position::new(mouse.column, mouse.row);
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && self.dashboard.searching()
            && layout.tree.contains(point)
        {
            // Keep the search field focused behind the Browse picker.
            self.handle_sidebar_click(point);
            return true;
        }
        if !layout.paper.contains(point) {
            return false;
        }

        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return false;
        }
        let action = self.dashboard.click(point);
        self.apply_library_action(action);
        true
    }

    fn handle_list_mouse(
        &mut self,
        mouse: MouseEvent,
        screen: Rect,
        layout: &view::WorkspaceLayout,
    ) -> bool {
        if self.screen.get() != screen {
            self.cancel_list_drags();
            return false;
        }

        let wheel = is_wheel(mouse);
        if !layout.tree.is_empty()
            && self
                .sidebar
                .scroll_mouse(mouse, &self.discovery.followed_subjects())
        {
            if !wheel {
                self.focus_pane(Focus::Navigation);
            }
            return true;
        }
        if self.inbox_screen()
            && self.handle_inbox_mouse(
                mouse,
                view::inbox_content(layout.content_pane(layout.paper)),
            )
        {
            return true;
        }
        if self.on_reading_queue() && !layout.paper.is_empty() && self.dashboard.queue.scroll(mouse)
        {
            if !wheel {
                self.focus_pane(Focus::Content);
            }
            return true;
        }
        if self.browse.is_none()
            && self.destination == Destination::Saved
            && self.reader.is_none()
            && !layout.paper.is_empty()
            && self.dashboard.scroll_mouse(mouse)
        {
            if !wheel {
                self.focus_pane(Focus::Content);
            }
            return true;
        }
        if !layout.chat.is_empty() && !self.notes.visible && self.focus.get() == Focus::Assistant {
            return self.assistant.handle_command_mouse(mouse);
        }

        false
    }

    fn handle_pdf_drag(&mut self, mouse: MouseEvent) -> bool {
        let graphics = self.graphics.get_mut();
        let released = match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) => false,
            MouseEventKind::Up(MouseButton::Left) => true,
            _ => {
                graphics.end_drag();
                return false;
            }
        };

        let Some(reader) = &mut self.reader else {
            return false;
        };
        let point = Position::new(mouse.column, mouse.row);
        let position = graphics.drag_to(point);
        if released {
            graphics.end_drag();
        }

        if let Some(position) = position {
            reader.position = position;
            return true;
        }
        false
    }

    fn handle_browse_mouse(
        &mut self,
        mouse: MouseEvent,
        screen: Rect,
        layout: &view::WorkspaceLayout,
    ) -> bool {
        if self.screen.get() != screen {
            return false;
        }

        let point = Position::new(mouse.column, mouse.row);
        if layout.tree.contains(point) {
            return self.handle_workspace_mouse(mouse, layout);
        }
        let clicked_pane =
            layout.paper.contains(point) && mouse.kind == MouseEventKind::Down(MouseButton::Left);
        let focus_changed = clicked_pane && self.focus.get() != Focus::Content;
        if clicked_pane {
            self.focus_pane(Focus::Content);
            if view::browse_has_frame(layout.paper)
                && !view::pane_content(layout.paper).contains(point)
            {
                return true;
            }
        }

        self.handle_discovery_mouse(mouse, screen) || focus_changed
    }

    fn handle_discovery_mouse(&mut self, mouse: MouseEvent, screen: Rect) -> bool {
        let (redraw, action) = self.discovery.handle_mouse(mouse, screen);
        self.apply_discovery_action(action);
        redraw
    }

    fn handle_workspace_mouse(
        &mut self,
        mouse: MouseEvent,
        layout: &view::WorkspaceLayout,
    ) -> bool {
        let point = Position::new(mouse.column, mouse.row);
        let pane = layout
            .panes()
            .into_iter()
            .find(|(_, area)| area.contains(point));

        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && let Some((focus, area)) = pane
        {
            self.handle_pane_click(focus, layout.content_pane(area), point);
            return true;
        }
        if let Some((focus, _)) = pane {
            return self.scroll_pane(focus, mouse);
        }
        false
    }

    fn handle_status_click(
        &mut self,
        layout: &mut view::WorkspaceLayout,
        point: Position,
        screen: Rect,
    ) -> bool {
        let command = view::status_command(layout, self, point);
        if command.is_some() && self.browse.is_none() && self.reader.is_some() {
            if layout.paper.contains(point) {
                self.focus_pane(Focus::Content);
            } else if layout.chat.contains(point) {
                self.focus_pane(Focus::Assistant);
            }
        }

        match command {
            Some(view::StatusCommand::OpenQueue) => {
                self.open_selected_queue_entry();
            }
            Some(view::StatusCommand::RetryNoteMembership) => self.retry_browse_note_membership(),
            Some(view::StatusCommand::Prefix(command)) => {
                self.handle_prefix_action(command, screen)
            }
            Some(view::StatusCommand::Actions) => {
                if self.on_reading_queue() {
                    self.focus_pane(Focus::Content);
                }
                self.open_actions();
            }
            Some(view::StatusCommand::EditorControl(key)) => {
                self.handle_pane_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL));
            }
            Some(view::StatusCommand::FocusPdf) => self.focus_pane(Focus::Content),
            Some(view::StatusCommand::OpenNotebook) => self.open_appended_notebook(),
            Some(view::StatusCommand::AttachEvidence) => {
                self.begin_evidence_attachment();
            }
            Some(view::StatusCommand::CancelEvidence) => self.finish_evidence_page_choice(),
            Some(view::StatusCommand::Key(key)) if self.browse.is_some() => {
                self.focus_pane(Focus::Content);
                self.handle_browse_key(KeyEvent::from(key));
            }
            Some(view::StatusCommand::Key(key)) if self.on_reading_queue() => {
                self.focus_pane(Focus::Content);
                let action = self.dashboard.queue.key(key);
                self.apply_queue_action(action);
            }
            Some(view::StatusCommand::Key(key)) if self.notes_screen() => {
                self.focus_pane(Focus::Content);
                self.notes_key(KeyEvent::from(key));
            }
            Some(view::StatusCommand::Key(KeyCode::Char(NOTE_KEY)))
                if self.paper_row_note().is_some() =>
            {
                self.focus_pane(Focus::Content);
                self.handle_pane_key(KeyCode::Char(NOTE_KEY).into());
            }
            Some(view::StatusCommand::Key(key)) if self.project_screen() => {
                self.focus_pane(Focus::Content);
                self.handle_project_key(KeyEvent::from(key));
            }
            Some(view::StatusCommand::Key(key)) => self.handle_pane_key(KeyEvent::from(key)),
            None => return false,
        }

        true
    }

    fn handle_pane_click(&mut self, focus: Focus, area: Rect, point: Position) {
        self.focus_pane(focus);

        match focus {
            Focus::Navigation => self.handle_sidebar_click(point),
            Focus::Content if self.inbox_screen() => {}
            Focus::Content => {
                let Some(reader) = &self.reader else {
                    if self.on_reading_queue() {
                        if self.dashboard.queue.click(point) {
                            self.open_selected_paper_notes();
                        }
                    } else {
                        let action = self.dashboard.click(point);
                        self.apply_library_action(action);
                    }
                    return;
                };

                match reader.toolbar_key(point) {
                    Some(KeyCode::Esc) => self.return_from_paper(),
                    Some(key) => self.handle_content_key(key),
                    None => {
                        self.graphics.get_mut().begin_drag(point);
                    }
                }
            }
            Focus::Assistant => {
                let heading = view::paper_side_heading(self, area);
                if let Some(mode) = paper_side::mode_at(heading, point) {
                    self.select_paper_side(mode);
                } else if self.notes.visible {
                    if let Some(link) = self.notes.page_link_at(point)
                        && let Some(page) = link.page()
                    {
                        self.follow_page_link(link.paper_id(), page);
                    }
                } else if self.active_document().is_some() {
                    let inner = view::chat_pane_content(self, area);
                    self.assistant.press_citation(point);
                    self.assistant.place_draft_caret(inner, point);
                }
            }
        }
    }

    fn handle_sidebar_click(&mut self, point: Position) {
        let following = self.discovery.followed_subjects();
        if let Some(action) = self.sidebar.click(point, &following) {
            self.apply_sidebar_action(action);
        }
    }

    fn scroll_pane(&mut self, focus: Focus, mouse: MouseEvent) -> bool {
        let down = match mouse.kind {
            MouseEventKind::ScrollUp => false,
            MouseEventKind::ScrollDown => true,
            _ => return false,
        };
        let code = if down { KeyCode::Down } else { KeyCode::Up };
        match focus {
            Focus::Navigation => return false,
            Focus::Content if self.reader.is_some() => {
                if mouse.modifiers.contains(KeyModifiers::CONTROL)
                    && let Some(reader) = &mut self.reader
                {
                    let point = Position::new(mouse.column, mouse.row);
                    return reader.zoom_at(self.graphics.get_mut(), point, !down);
                }

                self.handle_content_key(code);
            }
            Focus::Content => return false,
            Focus::Assistant if self.notes.visible => {
                return self.notes.scroll(mouse, self.editor_input_mode());
            }
            Focus::Assistant => {
                if self.active_document().is_some() {
                    self.assistant.scroll_chat(down);
                }
            }
        }
        true
    }

    fn is_quit_shortcut(&self, key: KeyEvent) -> bool {
        if (key.code, key.modifiers) == (KeyCode::Char('q'), KeyModifiers::CONTROL) {
            return true;
        }
        if self.overlay_open()
            || self.browse.is_some()
            || self.library_field_has_focus()
            || self.focus.get() == Focus::Assistant
            || (self.notes_focused() && self.all_notes.typing())
            || (self.notebook_screen() && self.notebook.is_editing())
        {
            return false;
        }
        matches!(
            (key.code, key.modifiers),
            (KeyCode::Char('q'), KeyModifiers::NONE) | (KeyCode::Char('c'), KeyModifiers::CONTROL)
        ) && !self.prefix.armed
    }

    fn request_quit(&mut self) -> ControlFlow<()> {
        let has_unsaved_chat = self
            .assistant
            .has_unsaved_conversations(|id| self.dashboard.persisted_chat_turns(id));

        if !has_unsaved_chat {
            self.quit_confirmed = self.flush_notes_before_quitting();
            return if self.quit_confirmed {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            };
        }

        self.prefix.cancel();
        self.graphics.get_mut().set_occluded(true);
        self.confirmation = Some(Confirmation::quit());
        ControlFlow::Continue(())
    }

    fn handle_confirmation(&mut self, event: Event, screen: Rect) {
        let dialog = self
            .confirmation
            .as_mut()
            .expect("confirmation owns this event");
        match dialog.handle(event, screen) {
            Some(DialogAction::Cancel) => self.confirmation = None,
            Some(DialogAction::Submit) => {
                let confirmed = self.confirmation.take().expect("confirmation is open");
                match confirmed.into_action() {
                    ConfirmedAction::Quit => {
                        self.quit_confirmed = self.flush_notes_before_quitting();
                    }
                    ConfirmedAction::Remove(id, expected) => self.dashboard.remove(id, expected),
                }
            }
            None => {}
        }
    }

    /// Mouse and keyboard can both confirm a request to leave the event loop.
    pub fn quit_confirmed(&self) -> bool {
        self.quit_confirmed
    }
}

pub(super) fn is_list_navigation(key: KeyCode) -> bool {
    matches!(
        key,
        KeyCode::Up
            | KeyCode::Down
            | KeyCode::Char('j' | 'k')
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End
    )
}

pub(super) fn move_list_selection(
    key: KeyCode,
    selected: usize,
    count: usize,
    page: usize,
) -> usize {
    let last = count.saturating_sub(1);
    let page = page.max(1);
    match key {
        KeyCode::Up | KeyCode::Char('k') => selected.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => selected.saturating_add(1).min(last),
        KeyCode::PageUp => selected.saturating_sub(page),
        KeyCode::PageDown => selected.saturating_add(page).min(last),
        KeyCode::Home => 0,
        KeyCode::End => last,
        _ => selected,
    }
}
