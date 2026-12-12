use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_textarea::{DataCursor, TextArea};

use super::{
    Count, Direction, Edit, Find, InsertAt, Motion, Object, Operator, Pending, SearchPrompt,
    Selection, SelectionSize, Target, Vim, Visual, VisualKind, jump, motion, retreat,
};

impl Vim {
    pub(super) fn normal_key(
        &mut self,
        widget: &mut TextArea<'_>,
        key: KeyEvent,
        page_rows: usize,
    ) -> bool {
        let plain = matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT);
        let control = key.modifiers == KeyModifiers::CONTROL;
        if !plain && !control {
            self.cancel_command();
            return false;
        }

        let char_key = match key.code {
            KeyCode::Char(ch) if plain => Some(ch),
            _ => None,
        };
        let pending = std::mem::take(&mut self.pending);
        if !matches!(pending, Pending::None) {
            return self.continued_command(widget, pending, char_key);
        }

        if let Some(digit) = char_key.and_then(|ch| ch.to_digit(10))
            && (digit != 0 || self.count.0 != 0)
        {
            self.count.append(digit as usize);
            return false;
        }
        if let Some(motion) = self.motion_key(key, page_rows) {
            return self.apply_motion(widget, motion);
        }

        if control && key.code == KeyCode::Char('v') && self.operator.is_none() {
            self.toggle_visual(widget, VisualKind::Block);
            return false;
        }
        if control && key.code == KeyCode::Char('r') && self.operator.is_none() {
            let count = std::mem::take(&mut self.count);
            return self.rewind(widget, count, true);
        }

        let Some(ch) = char_key else {
            self.cancel_command();
            return false;
        };
        self.character_command(widget, ch)
    }

    fn motion_key(&self, key: KeyEvent, page_rows: usize) -> Option<Motion> {
        if key.modifiers == KeyModifiers::CONTROL {
            let half = (page_rows / 2).max(1) as isize;
            let page = page_rows.max(1) as isize;
            return Some(Motion::Screen(match key.code {
                KeyCode::Char('u') => -half,
                KeyCode::Char('d') => half,
                KeyCode::Char('b') => -page,
                KeyCode::Char('f') => page,
                _ => return None,
            }));
        }

        Some(match key.code {
            KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => Motion::Left,
            KeyCode::Char('l' | ' ') | KeyCode::Right => Motion::Right,
            KeyCode::Char('j') => Motion::Logical(1),
            KeyCode::Char('k') => Motion::Logical(-1),
            KeyCode::Down => Motion::Screen(1),
            KeyCode::Up => Motion::Screen(-1),
            KeyCode::PageDown => Motion::Screen(page_rows.max(1) as isize),
            KeyCode::PageUp => Motion::Screen(-(page_rows.max(1) as isize)),
            KeyCode::Char('0') | KeyCode::Home => Motion::LineStart,
            KeyCode::Char('^') => Motion::FirstNonblank,
            KeyCode::Char('$') | KeyCode::End => Motion::LineEnd,
            KeyCode::Char('G') => Motion::LastLine,
            KeyCode::Char(ch @ ('w' | 'W')) => Motion::WordStart(ch == 'W'),
            KeyCode::Char(ch @ ('e' | 'E')) => Motion::WordEnd(ch == 'E'),
            KeyCode::Char(ch @ ('b' | 'B')) => Motion::WordBack(ch == 'B'),
            KeyCode::Char('}') => Motion::Paragraph(Direction::Forward),
            KeyCode::Char('{') => Motion::Paragraph(Direction::Backward),
            KeyCode::Char('%') => Motion::MatchPair,
            KeyCode::Char('n') => Motion::Search(self.search.as_ref()?.direction),
            KeyCode::Char('N') => Motion::Search(self.search.as_ref()?.direction.reversed()),
            KeyCode::Char(ch @ (';' | ',')) => {
                let mut find = self.last_find?;
                find.repeat = true;
                if ch == ',' {
                    find.direction = find.direction.reversed();
                }

                Motion::Find(find)
            }
            _ => return None,
        })
    }

    fn character_command(&mut self, widget: &mut TextArea<'_>, ch: char) -> bool {
        if let Some((operator, _)) = self.operator
            && matches!(
                (operator, ch),
                (Operator::Lowercase, 'u')
                    | (Operator::Uppercase, 'U')
                    | (Operator::ToggleCase, '~')
            )
        {
            return self.begin_operator(widget, operator);
        }

        if let Some(operator) = Operator::from_key(ch) {
            return self.begin_operator(widget, operator);
        }

        let selecting = self.visual.is_some();
        match ch {
            'g' => self.pending = Pending::G,
            'f' => self.pending = Pending::Find(Direction::Forward, false),
            'F' => self.pending = Pending::Find(Direction::Backward, false),
            't' => self.pending = Pending::Find(Direction::Forward, true),
            'T' => self.pending = Pending::Find(Direction::Backward, true),
            'i' | 'a' if selecting || self.operator.is_some() => {
                self.pending = Pending::Object(ch == 'a');
            }
            '/' | '?' => {
                let direction = if ch == '/' {
                    Direction::Forward
                } else {
                    Direction::Backward
                };
                self.prompt = Some(SearchPrompt {
                    direction,
                    query: String::new(),
                });
            }
            _ if self.operator.is_some() => self.cancel_command(),
            'v' => self.toggle_visual(widget, VisualKind::Characters),
            'V' => self.toggle_visual(widget, VisualKind::Lines),
            '*' | '#' => self.search_word(widget, ch),
            'r' if !selecting => self.pending = Pending::Replace,
            'o' if selecting => self.swap_visual_end(widget),
            _ => {
                let count = std::mem::take(&mut self.count);
                return self.immediate_command(widget, ch, count);
            }
        }

        false
    }

    fn continued_command(
        &mut self,
        widget: &mut TextArea<'_>,
        pending: Pending,
        ch: Option<char>,
    ) -> bool {
        match (pending, ch) {
            (Pending::G, Some('g')) => self.apply_motion(widget, Motion::FirstLine),
            (Pending::G, Some('j')) => self.apply_motion(widget, Motion::Screen(1)),
            (Pending::G, Some('k')) => self.apply_motion(widget, Motion::Screen(-1)),
            (Pending::G, Some('J')) if self.operator.is_none() && self.visual.is_none() => {
                let count = std::mem::take(&mut self.count);
                self.run_edit(widget, Edit::Join(false), count)
            }
            (Pending::G, Some(ch @ ('u' | 'U' | '~'))) => {
                let operator = match ch {
                    'u' => Operator::Lowercase,
                    'U' => Operator::Uppercase,
                    _ => Operator::ToggleCase,
                };
                self.begin_operator(widget, operator)
            }
            (Pending::Object(around), Some(ch)) => self.apply_object(widget, ch, around),
            (Pending::Find(direction, till), Some(needle)) => {
                let find = Find {
                    direction,
                    till,
                    needle,
                    repeat: false,
                };
                self.last_find = Some(find);
                self.apply_motion(widget, Motion::Find(find))
            }
            (Pending::Replace, Some(ch)) => {
                let count = std::mem::take(&mut self.count);
                self.run_edit(widget, Edit::Replace(ch), count)
            }
            _ => {
                self.cancel_command();
                false
            }
        }
    }

    fn immediate_command(&mut self, widget: &mut TextArea<'_>, ch: char, count: Count) -> bool {
        if let Some(selection) = self.selection(widget) {
            let size = SelectionSize::of(&selection, widget.lines());
            let target = Target::Visual(size);
            let edit = match ch {
                'x' | 'D' => Edit::Operate(Operator::Delete, target),
                's' | 'C' => Edit::Operate(Operator::Change, target),
                'Y' => Edit::Operate(Operator::Yank, target),
                'u' => Edit::Operate(Operator::Lowercase, target),
                'U' => Edit::Operate(Operator::Uppercase, target),
                '~' => Edit::Operate(Operator::ToggleCase, target),
                'p' | 'P' => Edit::PasteOver(size, ch == 'p'),
                _ => return false,
            };
            return self.run_edit(widget, edit, count);
        }

        let edit = match ch {
            'i' => Edit::Insert(InsertAt::Here),
            'I' => Edit::Insert(InsertAt::FirstNonblank),
            'a' => Edit::Insert(InsertAt::After),
            'A' => Edit::Insert(InsertAt::End),
            'o' => Edit::Insert(InsertAt::Below),
            'O' => Edit::Insert(InsertAt::Above),
            'x' => Edit::Operate(Operator::Delete, Target::CharactersRight),
            'X' => Edit::Operate(Operator::Delete, Target::CharactersLeft),
            's' => Edit::Operate(Operator::Change, Target::CharactersRight),
            'S' => Edit::Operate(Operator::Change, Target::Lines),
            'D' => Edit::Operate(Operator::Delete, Target::Motion(Motion::LineEnd)),
            'C' => Edit::Operate(Operator::Change, Target::Motion(Motion::LineEnd)),
            'Y' => Edit::Operate(Operator::Yank, Target::Lines),
            '~' => Edit::Operate(Operator::ToggleCase, Target::CharactersRight),
            'p' | 'P' => Edit::Paste(ch == 'p'),
            'J' => Edit::Join(true),
            'u' => return self.rewind(widget, count, false),
            '.' => return self.repeat_change(widget, count),
            _ => return false,
        };

        self.run_edit(widget, edit, count)
    }

    fn begin_operator(&mut self, widget: &mut TextArea<'_>, operator: Operator) -> bool {
        let count = std::mem::take(&mut self.count);
        if let Some(selection) = self.selection(widget) {
            let target = Target::Visual(SelectionSize::of(&selection, widget.lines()));
            return self.run_edit(widget, Edit::Operate(operator, target), count);
        }

        if let Some((previous, outer)) = self.operator.take() {
            if operator == previous {
                return self.run_edit(
                    widget,
                    Edit::Operate(operator, Target::Lines),
                    outer.combine(count),
                );
            }
        } else {
            self.operator = Some((operator, count));
        }

        false
    }

    pub(super) fn apply_motion(&mut self, widget: &mut TextArea<'_>, motion: Motion) -> bool {
        let count = std::mem::take(&mut self.count);
        if let Some((operator, outer)) = self.operator.take() {
            let edit = Edit::Operate(operator, Target::Motion(motion));
            return self.run_edit(widget, edit, outer.combine(count));
        }

        self.move_for(widget, motion, count);
        false
    }

    fn apply_object(&mut self, widget: &mut TextArea<'_>, ch: char, around: bool) -> bool {
        let count = std::mem::take(&mut self.count);
        let Some(object) = Object::from_key(ch) else {
            self.cancel_command();
            return false;
        };
        if let Some((operator, outer)) = self.operator.take() {
            let edit = Edit::Operate(operator, Target::Object(object, around));
            return self.run_edit(widget, edit, outer.combine(count));
        }

        let Some(selection) =
            motion::object_selection(widget.lines(), widget.cursor(), object, around, count.get())
        else {
            return false;
        };
        match selection {
            Selection::Characters(range) => {
                let exclusive_end = range.is_empty() || range.end.1 == 0;
                let line = &widget.lines()[range.end.0];
                let col = if exclusive_end {
                    range.end.1
                } else {
                    retreat(line, range.end.1, 1)
                };
                if jump(widget, DataCursor(range.end.0, col)) {
                    self.visual = Some(Visual {
                        kind: VisualKind::Characters,
                        anchor: range.start,
                        exclusive_end,
                    });
                }
            }
            Selection::Lines(rows) => {
                self.visual = Some(Visual {
                    kind: VisualKind::Lines,
                    anchor: DataCursor(rows.start, 0),
                    exclusive_end: false,
                });
                jump(widget, DataCursor(rows.end - 1, 0));
            }
            Selection::Block { .. } => {}
        }

        false
    }

    fn toggle_visual(&mut self, widget: &TextArea<'_>, kind: VisualKind) {
        self.cancel_command();
        self.visual = match self.visual {
            Some(visual) if visual.kind == kind => None,
            Some(visual) => Some(Visual { kind, ..visual }),
            None => Some(Visual {
                kind,
                anchor: widget.cursor(),
                exclusive_end: false,
            }),
        };
    }

    fn swap_visual_end(&mut self, widget: &mut TextArea<'_>) {
        if let Some(visual) = &mut self.visual {
            let previous = widget.cursor();
            if jump(widget, visual.anchor) {
                visual.anchor = previous;
            }
        }
    }
}
