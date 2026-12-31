//! Text with a cursor, a selection and undo, without anything that is drawn. All places are byte
//! offsets, except where input methods count in UTF-16.

use std::ops::Range;

const MAX_UNDO: usize = 100;

#[derive(Default)]
pub(super) struct Editor {
    text: String,
    cursor: usize,
    /// The other end of the selection, if there is one.
    anchor: Option<usize>,
    /// Part of the text still being composed by an input method.
    marked: Option<Range<usize>>,
    /// Texts with their cursors.
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    /// The last change was typing, which is undone at once with what is typed next.
    typing: bool,
    /// Its words tell nothing, as they would say something about a password.
    pub(super) secret: bool,
    pub(super) several_lines: bool,
}

impl Editor {
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn cursor(&self) -> usize {
        self.cursor
    }

    /// Starts over with another text.
    pub(super) fn set_text(&mut self, text: String) {
        let Self { secret, several_lines, .. } = *self;
        *self = Self { cursor: text.len(), text, secret, several_lines, ..Self::default() };
    }

    pub(super) fn selection(&self) -> Range<usize> {
        let anchor = self.anchor.unwrap_or(self.cursor);
        anchor.min(self.cursor)..anchor.max(self.cursor)
    }

    /// Whether the cursor is at the start of the selection.
    pub(super) fn is_reversed(&self) -> bool {
        self.anchor.is_some_and(|anchor| anchor > self.cursor)
    }

    pub(super) fn select(&mut self, range: Range<usize>) {
        (self.anchor, self.cursor) = (Some(range.start), range.end);
    }

    pub(super) fn select_all(&mut self) {
        self.select(0..self.text.len());
    }

    pub(super) fn select_word(&mut self, at: usize) {
        let start = self.text[..at].trim_end_matches(char::is_alphanumeric).len();
        let rest = self.text[at..].trim_start_matches(char::is_alphanumeric);
        self.select(start..self.text.len() - rest.len());
    }

    pub(super) fn move_to(&mut self, to: usize, select: bool) {
        self.marked = None;
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = to;
        self.typing = false;
    }

    pub(super) fn previous(&self) -> usize {
        self.text[..self.cursor].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    pub(super) fn next(&self) -> usize {
        self.text[self.cursor..].chars().next().map_or(self.cursor, |c| self.cursor + c.len_utf8())
    }

    /// The start of the word before the cursor.
    pub(super) fn word_before(&self) -> usize {
        if self.secret {
            return 0;
        }
        let text = self.text[..self.cursor].trim_end_matches(|c: char| !c.is_alphanumeric());
        text.trim_end_matches(char::is_alphanumeric).len()
    }

    /// The end of the word after the cursor.
    pub(super) fn word_after(&self) -> usize {
        if self.secret {
            return self.text.len();
        }
        let text = self.text[self.cursor..].trim_start_matches(|c: char| !c.is_alphanumeric());
        self.text.len() - text.trim_start_matches(char::is_alphanumeric).len()
    }

    pub(super) fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    pub(super) fn line_end(&self) -> usize {
        self.text[self.cursor..].find('\n').map_or(self.text.len(), |i| self.cursor + i)
    }

    /// Keeps the text to come back to. `typing` joins a change with the one before.
    fn remember(&mut self, typing: bool) {
        if !(typing && self.typing) {
            self.undo.push((self.text.clone(), self.cursor));
            if self.undo.len() > MAX_UNDO {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.typing = typing;
    }

    /// What is typed next can be undone alone.
    pub(super) fn end_typing(&mut self) {
        self.typing = false;
    }

    /// Returns whether there was something to undo, as all changes here return whether the text
    /// is another one.
    pub(super) fn undo(&mut self) -> bool {
        let last = self.undo.pop();
        let Some(now) = self.go_back_to(last) else { return false };
        self.redo.push(now);
        true
    }

    pub(super) fn redo(&mut self) -> bool {
        let next = self.redo.pop();
        let Some(now) = self.go_back_to(next) else { return false };
        self.undo.push(now);
        true
    }

    fn go_back_to(&mut self, state: Option<(String, usize)>) -> Option<(String, usize)> {
        let (text, cursor) = state?;
        let now = (std::mem::replace(&mut self.text, text), self.cursor);
        self.cursor = cursor;
        (self.anchor, self.marked, self.typing) = (None, None, false);
        Some(now)
    }

    pub(super) fn remove(&mut self, range: Range<usize>) -> bool {
        if range.is_empty() {
            return false;
        }
        self.remember(false);
        self.cursor = range.start;
        self.text.replace_range(range, "");
        (self.anchor, self.marked) = (None, None);
        true
    }

    /// Replaces a range, or else the composed text, or else the selection. Returns where the new
    /// text is, or `None` if nothing has changed.
    pub(super) fn replace(
        &mut self,
        range: Option<Range<usize>>,
        new: &str,
    ) -> Option<Range<usize>> {
        let new = self.fitting(new);
        let range = range.or(self.marked.take()).unwrap_or_else(|| self.selection());
        if new.is_empty() && range.is_empty() {
            return None;
        }
        self.remember(range.is_empty() && new.chars().count() == 1 && new != " ");
        self.text.replace_range(range.clone(), &new);
        self.cursor = range.start + new.len();
        (self.anchor, self.marked) = (None, None);
        Some(range.start..self.cursor)
    }

    /// Without what does not belong into such a text.
    fn fitting(&self, new: &str) -> String {
        let new = if self.several_lines {
            new.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            new.trim_end_matches(['\r', '\n']).replace(['\r', '\n'], " ")
        };
        let keep = |c: &char| !c.is_control() || *c == '\n' || *c == '\t' && self.several_lines;
        new.chars().filter(keep).collect()
    }

    pub(super) fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub(super) fn mark(&mut self, range: Option<Range<usize>>) {
        self.marked = range.filter(|range| !range.is_empty());
    }

    pub(super) fn utf16_of_bytes(&self, range: Range<usize>) -> Range<usize> {
        let count = |offset: usize| self.text[..offset].encode_utf16().count();
        count(range.start)..count(range.end)
    }

    /// Offsets past the end or inside of a character mean the next place there is.
    pub(super) fn bytes_of_utf16(&self, range: Range<usize>) -> Range<usize> {
        self.byte_offset(range.start)..self.byte_offset(range.end)
    }

    fn byte_offset(&self, offset: usize) -> usize {
        let mut units = 0;
        for (i, c) in self.text.char_indices() {
            if units >= offset {
                return i;
            }
            units += c.len_utf16();
        }
        self.text.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(text: &str) -> Editor {
        let mut editor = Editor::default();
        editor.set_text(text.into());
        editor
    }

    fn type_text(editor: &mut Editor, text: &str) {
        for c in text.chars() {
            editor.replace(None, c.encode_utf8(&mut [0; 4]));
        }
    }

    #[test]
    fn moves_by_characters_words_and_lines() {
        let mut e = editor("žluť.conf\nweb-1");
        assert_eq!((e.previous(), e.next()), (16, 17));
        assert_eq!((e.word_before(), e.line_start()), (16, 12));
        e.move_to(0, false);
        assert_eq!((e.previous(), e.next()), (0, 2), "ž takes two bytes");
        assert_eq!((e.word_before(), e.word_after(), e.line_end()), (0, 6, 11));
        e.move_to(6, false);
        assert_eq!(e.word_after(), 11);
        e.secret = true;
        assert_eq!((e.word_before(), e.word_after()), (0, 17));
    }

    #[test]
    fn selects_and_replaces() {
        let mut e = editor("one two");
        e.move_to(4, false);
        e.move_to(1, true);
        assert_eq!((e.selection(), e.is_reversed()), (1..4, true));
        assert_eq!(e.replace(None, "x"), Some(1..2));
        assert_eq!((e.text(), e.selection()), ("oxtwo", 2..2));
        e.select_word(1);
        assert_eq!((e.selection(), e.is_reversed()), (0..5, false));
        assert!(e.remove(e.selection()) && !e.remove(0..0));
        assert_eq!(e.replace(None, ""), None);
        assert_eq!(e.text(), "");
    }

    #[test]
    fn undoes_typing_word_by_word() {
        let mut e = editor("");
        type_text(&mut e, "ab cd");
        assert!(e.undo());
        assert_eq!(e.text(), "ab ");
        assert!(e.undo() && e.undo());
        assert!(!e.undo());
        assert_eq!(e.text(), "");
        assert!(e.redo());
        assert_eq!((e.text(), e.cursor()), ("ab", 2));
        type_text(&mut e, "x");
        assert!(!e.redo(), "another change was made since");
        // A paste is a step of its own.
        e.end_typing();
        e.replace(None, "pasted");
        assert!(e.undo());
        assert_eq!(e.text(), "abx");
    }

    #[test]
    fn forgets_the_oldest_steps() {
        let mut e = editor("");
        for _ in 0..MAX_UNDO + 5 {
            e.replace(None, "ab");
        }
        while e.undo() {}
        assert_eq!(e.text(), "ab".repeat(5));
    }

    #[test]
    fn takes_only_text_that_fits() {
        let mut e = editor("");
        e.replace(None, "one\r\ntwo\t\u{1b}three\n");
        assert_eq!(e.text(), "one  twothree");
        let mut e = Editor { several_lines: true, ..Editor::default() };
        e.replace(None, "one\r\ntwo\tx\u{7}\r");
        assert_eq!(e.text(), "one\ntwo\tx\n");
    }

    #[test]
    fn composes_in_place() {
        let mut e = editor("ab");
        let range = e.replace(None, "´");
        e.mark(range);
        assert_eq!(e.marked(), Some(2..4));
        assert_eq!(e.replace(None, "é"), Some(2..4));
        assert_eq!((e.text(), e.marked()), ("abé", None));
        e.mark(Some(1..1));
        assert_eq!(e.marked(), None);
    }

    #[test]
    fn counts_like_input_methods() {
        // One, two and four bytes; the last takes two units.
        let e = editor("až😀b");
        assert_eq!(e.utf16_of_bytes(1..7), 1..4);
        assert_eq!(e.bytes_of_utf16(1..4), 1..7);
        assert_eq!(e.bytes_of_utf16(3..99), 7..8);
    }
}
