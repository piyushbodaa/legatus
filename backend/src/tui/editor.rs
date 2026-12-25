//! The text you are writing.

use crate::tui::text::width;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Default)]
pub struct Editor {
    text: String,
    /// Byte position, always between two graphemes.
    cursor: usize,
}

impl Editor {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.len();
    }

    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    /// Put `text` in place of a stretch of what is there.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        self.cursor = range.start + text.len();
        self.text.replace_range(range, text);
    }

    fn before(&self) -> usize {
        self.text[..self.cursor].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
    }

    fn after(&self) -> usize {
        self.text[self.cursor..].graphemes(true).next().map_or(self.cursor, |g| self.cursor + g.len())
    }

    fn word_before(&self) -> usize {
        let text = self.text[..self.cursor].trim_end();
        text.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8())
    }

    fn word_after(&self) -> usize {
        let rest = &self.text[self.cursor..];
        let start = rest.find(|c: char| !c.is_whitespace()).unwrap_or(rest.len());
        let end = rest[start..].find(char::is_whitespace).map_or(rest.len(), |i| start + i);
        self.cursor + end
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..].find('\n').map_or(self.text.len(), |i| self.cursor + i)
    }

    pub fn left(&mut self) {
        self.cursor = self.before();
    }

    pub fn right(&mut self) {
        self.cursor = self.after();
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_before();
    }

    pub fn word_right(&mut self) {
        self.cursor = self.word_after();
    }

    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }

    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }

    fn cut(&mut self, range: Range<usize>) {
        self.cursor = range.start;
        self.text.replace_range(range, "");
    }

    pub fn backspace(&mut self) {
        self.cut(self.before()..self.cursor);
    }

    pub fn delete(&mut self) {
        let end = self.after();
        self.cut(self.cursor..end);
    }

    pub fn delete_word(&mut self) {
        self.cut(self.word_before()..self.cursor);
    }

    pub fn delete_to_start(&mut self) {
        // At the start of a line it joins the line above, so it can be pressed repeatedly.
        let start = self.line_start();
        self.cut(if start == self.cursor { self.before() } else { start }..self.cursor);
    }

    pub fn delete_to_end(&mut self) {
        let end = self.line_end();
        self.cut(self.cursor..if end == self.cursor { self.after() } else { end });
    }

    /// The stretch of text on each row, when at most `max` columns fit.
    pub fn rows(&self, max: usize) -> Vec<Range<usize>> {
        let max = max.max(4);
        let mut rows = Vec::new();
        let mut start = 0;
        for line in self.text.split('\n') {
            let end = start + line.len();
            let mut row = start;
            let mut used = 0;
            let mut space = None;
            for (i, g) in line.grapheme_indices(true) {
                let at = start + i;
                let gw = width(g);
                if used + gw > max {
                    // After the last space, or anywhere if one word fills the row.
                    if let Some(cut) = space.filter(|s| *s > row) {
                        rows.push(row..cut);
                        row = cut;
                        used = width(&self.text[cut..at]);
                        space = None;
                    }
                    if used + gw > max && at > row {
                        rows.push(row..at);
                        row = at;
                        used = 0;
                        space = None;
                    }
                }
                used += gw;
                if g == " " {
                    space = Some(at + 1);
                }
            }
            rows.push(row..end);
            start = end + 1;
        }
        rows
    }

    /// Row and column of the cursor within `rows`.
    pub fn place(&self, rows: &[Range<usize>]) -> (usize, usize) {
        let row = rows.iter().rposition(|r| r.start <= self.cursor).unwrap_or(0);
        (row, width(&self.text[rows[row].start..self.cursor]))
    }

    /// Move one row up or down. False if there is no such row.
    pub fn vertical(&mut self, max: usize, down: bool) -> bool {
        let rows = self.rows(max);
        let (row, column) = self.place(&rows);
        let target = if down { row + 1 } else { row.wrapping_sub(1) };
        let Some(range) = rows.get(target).cloned() else {
            return false;
        };
        let last = rows.get(target + 1).is_some_and(|next| next.start == range.end);
        let mut used = 0;
        self.cursor = range.start;
        for g in self.text[range.clone()].graphemes(true) {
            let next = self.cursor + g.len();
            // The end of a wrapped row is the start of the next one.
            if used + width(g) > column || (last && next == range.end) {
                break;
            }
            used += width(g);
            self.cursor = next;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(text: &str) -> Editor {
        let mut e = Editor::default();
        e.set(text);
        e
    }

    #[test]
    fn whole_characters_move_and_go_together() {
        let mut e = editor("aé👩‍👩‍👧");
        e.left();
        assert_eq!(e.cursor(), 3);
        e.right();
        e.backspace();
        assert_eq!(e.text(), "aé");
        e.backspace();
        assert_eq!(e.text(), "a");
        e.backspace();
        e.backspace();
        assert!(e.is_empty());
    }

    #[test]
    fn words_and_lines_can_be_cut() {
        let mut e = editor("give the order\nand wait");
        e.delete_word();
        assert_eq!(e.text(), "give the order\nand ");
        e.delete_to_start();
        assert_eq!(e.text(), "give the order\n");
        e.delete_to_start();
        assert_eq!(e.text(), "give the order");
        e.home();
        e.word_right();
        e.delete_to_end();
        assert_eq!(e.text(), "give");
    }

    #[test]
    fn rows_cover_all_of_the_text() {
        let e = editor("one two three\n\nfour");
        let rows: Vec<&str> = e.rows(8).into_iter().map(|r| &e.text[r]).collect();
        assert_eq!(rows, ["one two ", "three", "", "four"]);
        assert_eq!(e.place(&e.rows(8)), (3, 4));
        let e = editor("abcdefghij");
        assert_eq!(e.rows(4), [0..4, 4..8, 8..10]);
    }

    #[test]
    fn up_and_down_follow_what_is_on_screen() {
        let mut e = editor("one two three\nx");
        assert!(e.vertical(8, false));
        assert_eq!(e.place(&e.rows(8)), (1, 1));
        assert!(e.vertical(8, false));
        assert_eq!(e.place(&e.rows(8)), (0, 1));
        assert!(!e.vertical(8, false));
        assert!(e.vertical(8, true));
        assert!(e.vertical(8, true));
        assert!(!e.vertical(8, true));
    }

    #[test]
    fn wide_grapheme_after_space_never_overflows_row() {
        for sample in ["a 漢字漢字", " 1234漢", "a 漢漢漢", "x 👩‍👩‍👧👩‍👩‍👧"] {
            let e = editor(sample);
            for max in [4, 5, 6] {
                let rows = e.rows(max);
                assert!(!rows.is_empty());
                for r in &rows {
                    let piece = &e.text[r.clone()];
                    assert!(!piece.is_empty(), "empty row for {sample:?} at {max}: {rows:?}");
                    assert!(width(piece) <= max, "{piece:?} exceeds {max} for {sample:?}");
                }
            }
        }
    }
}
