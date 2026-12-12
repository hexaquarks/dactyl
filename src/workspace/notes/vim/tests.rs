use super::*;
use crate::workspace::notes::editor_widget;

struct Buffer {
    widget: TextArea<'static>,
    vim: Vim,
}

impl Buffer {
    fn new(text: &str) -> Self {
        let mut widget = editor_widget(text);
        widget.set_max_histories(HISTORY_EDITS);

        Self {
            widget,
            vim: Vim::default(),
        }
    }

    fn keys(&mut self, text: &str) {
        for ch in text.chars() {
            let code = if ch == '\n' {
                KeyCode::Enter
            } else {
                KeyCode::Char(ch)
            };
            self.vim.key(&mut self.widget, KeyEvent::from(code), 10);
        }
    }

    fn control(&mut self, ch: char) {
        let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
        self.vim.key(&mut self.widget, key, 10);
    }

    fn escape(&mut self) {
        assert!(self.vim.escape(&mut self.widget).is_some());
    }

    fn text(&self) -> String {
        self.widget.lines().join("\n")
    }
}

#[test]
fn counts_compose_across_operators_and_keep_the_target_column() {
    let mut buffer = Buffer::new("one two three four five six seven\na\nabcdefg");
    buffer.keys("2d3w");
    assert_eq!(buffer.text(), "seven\na\nabcdefg");

    buffer.keys("4ljj");
    assert_eq!(buffer.widget.cursor(), (2, 4));

    buffer.keys("gg2dd");
    assert_eq!(buffer.text(), "abcdefg");
    buffer.keys("2u");
    assert_eq!(
        buffer.text(),
        "one two three four five six seven\na\nabcdefg"
    );
}

#[test]
fn text_objects_and_repeat_recompute_the_range_and_undo_as_one_change() {
    let mut buffer = Buffer::new("one two three");
    buffer.keys("ciwcolumn");
    buffer.escape();
    buffer.keys("w.");
    assert_eq!(buffer.text(), "column column three");

    buffer.keys("u");
    assert_eq!(buffer.text(), "column two three");
    buffer.control('r');
    assert_eq!(buffer.text(), "column column three");

    buffer.keys("uw");
    buffer.keys("daw");
    assert_eq!(buffer.text(), "column two");
}

#[test]
fn nested_delimiters_quotes_paragraphs_and_failed_commands_are_safe() {
    let mut buffer = Buffer::new("a(b(c)d) \"λγ\"\nlast\n\nnext");
    buffer.keys("fcd2i(");
    assert_eq!(buffer.text(), "a() \"λγ\"\nlast\n\nnext");

    buffer.keys("fλci\"field");
    buffer.escape();
    assert_eq!(buffer.text(), "a() \"field\"\nlast\n\nnext");

    buffer.keys("di[dzdfQ");
    buffer.keys("2d");
    buffer.escape();
    assert_eq!(buffer.text(), "a() \"field\"\nlast\n\nnext");
    buffer.keys("dap");
    assert_eq!(buffer.text(), "next");
}

#[test]
fn visual_ranges_are_inclusive_in_both_directions_and_paste_by_shape() {
    let mut buffer = Buffer::new("abc\ndef\nghi");
    buffer.keys("2lvhy");
    buffer.keys("j0P");
    assert_eq!(buffer.text(), "abc\nbcdef\nghi");

    buffer.keys("VkyGp");
    assert_eq!(buffer.text(), "abc\nbcdef\nghi\nabc\nbcdef");
    buffer.keys("u");
    buffer.keys("gg");
    buffer.control('v');
    buffer.keys("ljd");
    assert_eq!(buffer.text(), "c\ndef\nghi");
    buffer.keys("P");
    assert_eq!(buffer.text(), "abc\nbcdef\nghi");
}

#[test]
fn linewise_delete_and_paste_handle_final_lines_and_trailing_newlines() {
    let mut buffer = Buffer::new("alpha\nbeta");
    buffer.keys("Gdd");
    assert_eq!(buffer.text(), "alpha");
    buffer.keys("p");
    assert_eq!(buffer.text(), "alpha\nbeta");
    buffer.keys("ggyy2P");
    assert_eq!(buffer.text(), "alpha\nalpha\nalpha\nbeta");

    let mut buffer = Buffer::new("one\ntwo\n");
    buffer.keys("2Gdd");
    assert_eq!(buffer.text(), "one\n");
    buffer.keys("P");
    assert_eq!(buffer.text(), "one\ntwo\n");
}

#[test]
fn motions_and_deletes_respect_graphemes_and_word_boundaries() {
    let mut buffer = Buffer::new("e\u{301}λ界, bytes\nnext");
    buffer.keys("x");
    assert_eq!(buffer.text(), "λ界, bytes\nnext");
    buffer.keys("w");
    assert_eq!(buffer.widget.cursor(), (0, 2));
    buffer.keys("Wdw");
    assert_eq!(buffer.text(), "λ界, \nnext");
    buffer.keys("u0cwΩ");
    buffer.escape();
    assert_eq!(buffer.text(), "Ω, bytes\nnext");
}

#[test]
fn searches_wrap_reverse_count_and_cancel_without_inserting_text() {
    let source = "red redder red\ngreen\nred";
    let mut buffer = Buffer::new(source);
    buffer.keys("*");
    assert_eq!(buffer.widget.cursor(), (0, 11));
    buffer.keys("2n");
    assert_eq!(buffer.widget.cursor(), (0, 0));
    buffer.keys("N");
    assert_eq!(buffer.widget.cursor(), (2, 0));
    buffer.keys("?green\n");
    assert_eq!(buffer.widget.cursor(), (1, 0));
    buffer.keys("/red");
    buffer.escape();
    assert_eq!(buffer.widget.cursor(), (1, 0));
    buffer.keys("/missing\n");
    assert_eq!(buffer.vim.status().as_deref(), Some("Pattern not found"));
    assert_eq!(buffer.text(), source);
}

#[test]
fn find_till_and_matching_pairs_work_with_operators() {
    let mut buffer = Buffer::new("a, b, c (x(y)z)");
    buffer.keys("t,;");
    assert_eq!(buffer.widget.cursor(), (0, 3));
    buffer.keys(",");
    assert_eq!(buffer.widget.cursor(), (0, 2));

    buffer.keys("0d2f,");
    assert_eq!(buffer.text(), " c (x(y)z)");
    buffer.keys("f(d%");
    assert_eq!(buffer.text(), " c ");
}

#[test]
fn counted_insert_replace_join_and_open_line_have_grouped_undo() {
    let mut buffer = Buffer::new("one\n  two");
    buffer.keys("3iλ");
    buffer.escape();
    assert_eq!(buffer.text(), "λλλone\n  two");
    buffer.keys("u2rXJ");
    assert_eq!(buffer.text(), "XXe two");

    buffer.keys("oend");
    buffer.escape();
    assert_eq!(buffer.text(), "XXe two\nend");
    buffer.keys("3u");
    assert_eq!(buffer.text(), "one\n  two");
}

#[test]
fn search_input_stays_in_the_prompt_even_with_a_pending_operator() {
    let mut buffer = Buffer::new("one\ntwo\nthree");
    buffer.keys("d/dd\n");
    assert_eq!(buffer.text(), "one\ntwo\nthree");
    buffer.keys("d/two\n");
    assert_eq!(buffer.text(), "two\nthree");

    buffer.keys("d/three");
    buffer.escape();
    buffer.keys("j");
    assert_eq!(buffer.text(), "two\nthree");
}

#[test]
fn shifted_movement_and_redo_cannot_leave_stale_selections() {
    let mut buffer = Buffer::new("one\ntwo");
    buffer.keys("i");
    let shifted_right = KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT);
    buffer.vim.key(&mut buffer.widget, shifted_right, 10);
    buffer.escape();
    buffer.keys("jx");
    assert_eq!(buffer.text(), "one\nwo");

    buffer.keys("uggdduGv");
    buffer.control('r');
    assert!(buffer.vim.selection(&buffer.widget).is_none());
    assert_eq!(buffer.text(), "two");
}

#[test]
fn visual_text_objects_preserve_delimiters_at_empty_and_multiline_boundaries() {
    let mut buffer = Buffer::new("()\n(\nabc\n)");
    buffer.keys("vi(d");
    assert_eq!(buffer.text(), "()\n(\nabc\n)");
    buffer.keys("jvi(d");
    assert_eq!(buffer.text(), "()\n()");
}

#[test]
fn block_change_inserts_the_replacement_on_each_selected_row() {
    let mut buffer = Buffer::new("ab\ncd");
    buffer.control('v');
    buffer.keys("jcX");
    buffer.escape();
    assert_eq!(buffer.text(), "Xb\nXd");
    buffer.keys("u");
    assert_eq!(buffer.text(), "ab\ncd");
}

#[test]
fn a_large_counted_insert_uses_one_undo_group() {
    let mut buffer = Buffer::new("tail");
    buffer.keys("5000iX");
    buffer.escape();
    assert_eq!(buffer.text(), format!("{}tail", "X".repeat(5000)));
    buffer.keys("u");
    assert_eq!(buffer.text(), "tail");
}

#[test]
fn visual_repeat_counts_graphemes_and_paste_preserves_register_shape() {
    let mut buffer = Buffer::new("e\u{301}ab");
    buffer.keys("vd.");
    assert_eq!(buffer.text(), "b");

    let mut buffer = Buffer::new("ab\ncd");
    buffer.keys("yl");
    buffer.control('v');
    buffer.keys("jp");
    assert_eq!(buffer.text(), "ab\nad");
    buffer.keys("u");
    assert_eq!(buffer.text(), "ab\ncd");
}

#[test]
fn case_toggle_moves_past_the_replacement_and_stops_at_the_last_grapheme() {
    let mut buffer = Buffer::new("aß1xy");
    buffer.keys("2~");
    assert_eq!(buffer.text(), "ASS1xy");
    assert_eq!(buffer.widget.cursor(), (0, 3));

    buffer.keys("~");
    assert_eq!(buffer.widget.cursor(), (0, 4));
    buffer.keys("2~");
    assert_eq!(buffer.text(), "ASS1XY");
    assert_eq!(buffer.widget.cursor(), (0, 5));
}
