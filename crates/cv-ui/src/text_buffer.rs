//! The editing model behind a one-line text field, in plain Rust: the text, the selection and the input method's
//! composition (marked text), with every rule about offsets in one place.
//!
//! Offsets are UTF-8 byte offsets, always on a grapheme boundary for the cursor (so it never stops inside an emoji or
//! an accented letter). The platform's input methods speak UTF-16; the `*_utf16` methods convert, clamping whatever
//! they're given into range, because an input method's offsets are outside input.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

/// The most text a field holds, in characters: inserts beyond it are cut at a grapheme boundary.
pub const DEFAULT_MAX_CHARS: usize = 4096;

/// What a secret field shows for each character of its text.
pub const SECRET_DOT: char = '•';

/// A one-line text being edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextBuffer {
    text: String,
    selection: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    max_chars: usize,
}

impl Default for TextBuffer {
    fn default() -> Self {
        Self::new("", DEFAULT_MAX_CHARS)
    }
}

impl TextBuffer {
    /// A buffer holding `text` (cleaned and cut to `max_chars`), with the cursor at its end.
    #[must_use]
    pub fn new(text: &str, max_chars: usize) -> Self {
        let mut b = Self {
            text: String::new(),
            selection: 0..0,
            reversed: false,
            marked: None,
            max_chars,
        };
        b.insert(text);
        b
    }

    /// The text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replaces the whole text (cleaned and cut), cursor at the end.
    pub fn set_text(&mut self, text: &str) {
        *self = Self::new(text, self.max_chars);
    }

    /// The selected range (start ≤ end). Empty: just the cursor.
    #[must_use]
    pub fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    /// Where the cursor is: the end of the selection it moves, which is the start when selecting backwards.
    #[must_use]
    pub fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    /// The input method's composition, if it's composing.
    #[must_use]
    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    /// The selected text (for copy).
    #[must_use]
    pub fn selected_text(&self) -> &str {
        self.text.get(self.selection.clone()).unwrap_or_default()
    }

    fn prev_boundary(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .take_while(|&i| i < offset)
            .last()
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .find(|&i| i > offset)
            .unwrap_or(self.text.len())
    }

    /// Moves the cursor to `offset` (snapped to a grapheme boundary), extending the selection if `select`.
    pub fn move_to(&mut self, offset: usize, select: bool) {
        let offset = self.snap(offset);
        if select {
            let anchor = if self.reversed {
                self.selection.end
            } else {
                self.selection.start
            };
            self.reversed = offset < anchor;
            self.selection = offset.min(anchor)..offset.max(anchor);
        } else {
            self.selection = offset..offset;
            self.reversed = false;
        }
    }

    /// Left arrow: to the selection's start if one is selected and not extending; else one grapheme back.
    pub fn left(&mut self, select: bool) {
        if !select && !self.selection.is_empty() {
            self.move_to(self.selection.start, false);
        } else {
            self.move_to(self.prev_boundary(self.cursor()), select);
        }
    }

    /// Right arrow: the mirror of [`TextBuffer::left`].
    pub fn right(&mut self, select: bool) {
        if !select && !self.selection.is_empty() {
            self.move_to(self.selection.end, false);
        } else {
            self.move_to(self.next_boundary(self.cursor()), select);
        }
    }

    /// Home.
    pub fn home(&mut self, select: bool) {
        self.move_to(0, select);
    }

    /// End.
    pub fn end(&mut self, select: bool) {
        self.move_to(self.text.len(), select);
    }

    /// Selects everything.
    pub fn select_all(&mut self) {
        self.selection = 0..self.text.len();
        self.reversed = false;
    }

    /// Types or pastes `text` over the selection (or the composition). Line breaks and tabs become spaces, other
    /// control characters are dropped, and the result is cut to fit [`TextBuffer::max_chars`].
    pub fn insert(&mut self, text: &str) {
        let range = self.marked.take().unwrap_or_else(|| self.selection.clone());
        let inserted = self.replace(range, text);
        self.selection = inserted.end..inserted.end;
        self.reversed = false;
    }

    /// Backspace: deletes the selection, or the grapheme before the cursor.
    pub fn backspace(&mut self) {
        if self.selection.is_empty() {
            let cursor = self.cursor();
            self.move_to(self.prev_boundary(cursor), true);
        }
        self.insert("");
    }

    /// Delete: deletes the selection, or the grapheme after the cursor.
    pub fn delete(&mut self) {
        if self.selection.is_empty() {
            let cursor = self.cursor();
            self.move_to(self.next_boundary(cursor), true);
        }
        self.insert("");
    }

    /// The most characters this buffer holds.
    #[must_use]
    pub fn max_chars(&self) -> usize {
        self.max_chars
    }

    /// Replaces `range` with the cleaned `text`, cut to fit; returns where the inserted text now is.
    fn replace(&mut self, range: Range<usize>, text: &str) -> Range<usize> {
        let range = self.snap(range.start)..self.snap(range.end).max(self.snap(range.start));
        let kept = self.text.get(..range.start).unwrap_or_default().chars().count()
            + self.text.get(range.end..).unwrap_or_default().chars().count();
        let room = self.max_chars.saturating_sub(kept);
        let cleaned = clean(text);
        let mut fitted = String::new();
        let mut used = 0;
        for g in cleaned.graphemes(true) {
            let n = g.chars().count();
            if used + n > room {
                break;
            }
            fitted.push_str(g);
            used += n;
        }
        let start = range.start;
        self.text.replace_range(range, &fitted);
        start..start + fitted.len()
    }

    /// Clamps an offset into the text and onto a character boundary.
    fn snap(&self, offset: usize) -> usize {
        let mut o = offset.min(self.text.len());
        while !self.text.is_char_boundary(o) {
            o -= 1;
        }
        o
    }

    // ---- The platform's input methods, in UTF-16 ----

    /// The text's length in UTF-16 code units.
    #[must_use]
    pub fn len_utf16(&self) -> usize {
        self.text.encode_utf16().count()
    }

    /// A UTF-8 offset as UTF-16.
    #[must_use]
    pub fn to_utf16(&self, offset: usize) -> usize {
        self.text
            .get(..self.snap(offset))
            .unwrap_or_default()
            .encode_utf16()
            .count()
    }

    /// A UTF-16 offset as UTF-8, clamped into the text and onto a character boundary.
    #[must_use]
    pub fn from_utf16(&self, offset16: usize) -> usize {
        let mut units = 0;
        for (i, c) in self.text.char_indices() {
            if units >= offset16 {
                return i;
            }
            units += c.len_utf16();
        }
        self.text.len()
    }

    fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        let (a, b) = (self.from_utf16(r.start), self.from_utf16(r.end));
        a.min(b)..a.max(b)
    }

    /// The selection in UTF-16, and whether it was made backwards.
    #[must_use]
    pub fn selection_utf16(&self) -> (Range<usize>, bool) {
        (
            self.to_utf16(self.selection.start)..self.to_utf16(self.selection.end),
            self.reversed,
        )
    }

    /// The composition in UTF-16.
    #[must_use]
    pub fn marked_utf16(&self) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|r| self.to_utf16(r.start)..self.to_utf16(r.end))
    }

    /// The text in a UTF-16 range (clamped), and the range actually used.
    #[must_use]
    pub fn text_for_utf16(&self, r: &Range<usize>) -> (String, Range<usize>) {
        let range = self.range_from_utf16(r);
        let actual = self.to_utf16(range.start)..self.to_utf16(range.end);
        (self.text.get(range).unwrap_or_default().to_owned(), actual)
    }

    /// The input method sets the selection.
    pub fn select_utf16(&mut self, r: &Range<usize>) {
        self.selection = self.range_from_utf16(r);
        self.reversed = false;
    }

    /// The input method commits `text` over `range` (UTF-16), or over the composition, or the selection.
    pub fn replace_utf16(&mut self, range: Option<&Range<usize>>, text: &str) {
        if let Some(r) = range {
            self.marked = None;
            self.selection = self.range_from_utf16(r);
        }
        self.insert(text);
    }

    /// The input method composes `text` over `range` (UTF-16), or over the composition, or the selection; the
    /// composed text is marked, and `selected` (UTF-16, relative to `text`) is where its cursor sits.
    pub fn compose_utf16(&mut self, range: Option<&Range<usize>>, text: &str, selected: Option<&Range<usize>>) {
        let range = range
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked.clone())
            .unwrap_or(self.selection.clone());
        let inserted = self.replace(range, text);
        self.marked = (!inserted.is_empty()).then_some(inserted.clone());
        self.reversed = false;
        self.selection = match selected {
            Some(s) => {
                let base = self.to_utf16(inserted.start);
                let len = self.to_utf16(inserted.end) - base;
                let r = (base + s.start.min(len))..(base + s.end.min(len));
                self.range_from_utf16(&r)
            }
            None => inserted.end..inserted.end,
        };
    }

    /// The input method ends its composition, keeping the text.
    pub fn unmark(&mut self) {
        self.marked = None;
    }

    // ---- What a secret field shows ----

    /// The text as shown: itself, or one [`SECRET_DOT`] per character when `secret`.
    #[must_use]
    pub fn display_text(&self, secret: bool) -> String {
        if secret {
            std::iter::repeat_n(SECRET_DOT, self.text.chars().count()).collect()
        } else {
            self.text.clone()
        }
    }

    /// A text offset as an offset into [`TextBuffer::display_text`].
    #[must_use]
    pub fn to_display(&self, offset: usize, secret: bool) -> usize {
        if secret {
            self.text.get(..self.snap(offset)).unwrap_or_default().chars().count() * SECRET_DOT.len_utf8()
        } else {
            self.snap(offset)
        }
    }

    /// An offset into [`TextBuffer::display_text`] as a text offset.
    #[must_use]
    pub fn from_display(&self, display_offset: usize, secret: bool) -> usize {
        if secret {
            let chars = display_offset / SECRET_DOT.len_utf8();
            self.text.char_indices().nth(chars).map_or(self.text.len(), |(i, _)| i)
        } else {
            self.snap(display_offset)
        }
    }
}

/// One line of text: line breaks and tabs become spaces, other control characters go.
fn clean(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn buf(text: &str) -> TextBuffer {
        TextBuffer::new(text, DEFAULT_MAX_CHARS)
    }

    #[test]
    fn typing_moving_and_deleting() {
        let mut b = buf("");
        b.insert("hello");
        b.left(false);
        b.left(false);
        b.insert("X");
        assert_eq!(b.text(), "helXlo");
        b.backspace();
        b.delete();
        assert_eq!(b.text(), "helo");
        b.home(false);
        b.delete();
        b.end(false);
        b.backspace();
        assert_eq!(b.text(), "el");
    }

    #[test]
    fn the_cursor_never_splits_a_grapheme() {
        // A family emoji (one grapheme, many code points) and an accented letter made of two code points.
        let mut b = buf("a👨‍👩‍👧e\u{301}b");
        b.home(false);
        b.right(false);
        b.right(false);
        assert_eq!(b.cursor(), "a👨‍👩‍👧".len());
        b.right(false);
        assert_eq!(b.cursor(), "a👨‍👩‍👧e\u{301}".len());
        b.backspace();
        assert_eq!(b.text(), "a👨‍👩‍👧b");
        b.backspace();
        assert_eq!(b.text(), "ab");
    }

    #[test]
    fn selecting_with_shift_and_replacing_it() {
        let mut b = buf("abcdef");
        b.left(false);
        b.left(true);
        b.left(true);
        assert_eq!(b.selection(), 3..5);
        assert_eq!(b.cursor(), 3);
        assert_eq!(b.selected_text(), "de");
        b.right(true);
        assert_eq!(b.selection(), 4..5);
        b.insert("Z");
        assert_eq!(b.text(), "abcdZf");
        b.select_all();
        b.backspace();
        assert_eq!(b.text(), "");
    }

    #[test]
    fn an_arrow_without_shift_collapses_the_selection_to_its_side() {
        let mut b = buf("abcdef");
        b.select_all();
        b.left(false);
        assert_eq!((b.selection(), b.cursor()), (0..0, 0));
        b.select_all();
        b.right(false);
        assert_eq!(b.cursor(), 6);
    }

    #[test]
    fn pasted_lines_become_one_line_and_controls_go() {
        let mut b = buf("");
        b.insert("one\ntwo\r\nthree\tfour\u{7}\u{1b}[31m");
        assert_eq!(b.text(), "one two  three four[31m");
    }

    #[test]
    fn inserts_are_cut_to_the_limit_at_a_grapheme_boundary() {
        let mut b = TextBuffer::new("", 5);
        b.insert("abcdefgh");
        assert_eq!(b.text(), "abcde");
        let mut b = TextBuffer::new("ab", 4);
        b.insert("c👨‍👩‍👧");
        // The family emoji is 5 characters: it doesn't fit whole, so none of it goes in.
        assert_eq!(b.text(), "abc");
    }

    #[test]
    fn input_method_composition() {
        // Typing Japanese: "ka" composes as か, then it's committed.
        let mut b = buf("x");
        b.compose_utf16(None, "k", None);
        assert_eq!((b.text(), b.marked()), ("xk", Some(1..2)));
        b.compose_utf16(None, "か", Some(&(1..1)));
        assert_eq!((b.text(), b.marked()), ("xか", Some(1..4)));
        assert_eq!(b.selection(), 4..4);
        b.replace_utf16(None, "か");
        assert_eq!((b.text(), b.marked()), ("xか", None));
        assert_eq!(b.cursor(), 4);
    }

    #[test]
    fn utf16_offsets_convert_and_clamp() {
        let b = buf("a😀b");
        assert_eq!(b.len_utf16(), 4);
        assert_eq!(b.to_utf16(1), 1);
        assert_eq!(b.to_utf16(5), 3);
        assert_eq!(b.from_utf16(3), 5);
        // An offset inside the emoji's surrogate pair, or past the end, lands on a boundary.
        assert_eq!(b.from_utf16(2), 5);
        assert_eq!(b.from_utf16(99), 6);
        assert_eq!(b.text_for_utf16(&(1..99)).0, "😀b");
    }

    #[test]
    fn a_secret_shows_dots_and_maps_offsets_both_ways() {
        let b = buf("pä😀");
        assert_eq!(b.display_text(true), "•••");
        assert_eq!(b.to_display(b.text().len(), true), 9);
        assert_eq!(b.from_display(3, true), 1);
        assert_eq!(b.from_display(6, true), "pä".len());
        assert_eq!(b.from_display(100, true), b.text().len());
        assert_eq!(b.display_text(false), "pä😀");
    }

    proptest! {
        // Whatever sequence of edits, offsets stay on character boundaries and inside the text, the text has no
        // control characters, and it never exceeds its limit.
        #[test]
        fn edits_keep_every_invariant(
            start in "(?s).{0,20}",
            ops in proptest::collection::vec((0u8..12, "(?s).{0,6}", 0usize..40, 0usize..40), 0..40),
        ) {
            let mut b = TextBuffer::new(&start, 30);
            for (op, text, x, y) in ops {
                match op {
                    0 => b.insert(&text),
                    1 => b.backspace(),
                    2 => b.delete(),
                    3 => b.left(x % 2 == 0),
                    4 => b.right(x % 2 == 0),
                    5 => b.move_to(x, y % 2 == 0),
                    6 => b.select_all(),
                    7 => b.compose_utf16(Some(&(x..y)), &text, Some(&(y..x))),
                    8 => b.compose_utf16(None, &text, None),
                    9 => b.replace_utf16(Some(&(x..y)), &text),
                    10 => b.select_utf16(&(x..y)),
                    _ => b.unmark(),
                }
                let t = b.text();
                let sel = b.selection();
                prop_assert!(sel.start <= sel.end && sel.end <= t.len());
                prop_assert!(t.is_char_boundary(sel.start) && t.is_char_boundary(sel.end));
                if let Some(m) = b.marked() {
                    prop_assert!(m.start <= m.end && m.end <= t.len());
                    prop_assert!(t.is_char_boundary(m.start) && t.is_char_boundary(m.end));
                }
                prop_assert!(!t.chars().any(char::is_control));
                prop_assert!(t.chars().count() <= 30);
                let _ = b.display_text(true);
                let _ = b.from_display(x, true);
            }
        }
    }
}
