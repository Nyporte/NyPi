//! The message editor: a char buffer with a cursor, newlines, and history of sent messages.
//! Widths come from unicode-width, so CJK text wraps and places the cursor correctly, and what the
//! user sees as one character (an emoji with its modifiers, a flag, a letter with its accents) is
//! moved over, deleted, and wrapped whole (decision D136).

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The columns one character, as the user sees it, takes on the screen. A control character takes
/// none: ratatui does not draw it.
pub(super) fn columns(cluster: &str) -> usize {
    if cluster.contains(char::is_control) { 0 } else { cluster.width() }
}

#[derive(Default)]
pub struct Input {
    chars: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    /// Position while browsing history, and the draft it replaced.
    browsing: Option<(usize, String)>,
}

impl Input {
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn insert(&mut self, c: char) {
        self.chars.insert(self.cursor, c);
        self.cursor += 1;
        self.browsing = None;
    }

    pub fn insert_str(&mut self, text: &str) {
        // Pasted CRLF arrives as two characters; one newline is what the user means.
        for c in text.replace("\r\n", "\n").replace('\r', "\n").chars() {
            self.insert(c);
        }
    }

    /// Where the line the char at `index` is in begins and ends (the newline left out).
    fn line_at(&self, index: usize) -> (usize, usize) {
        let start = self.chars[..index].iter().rposition(|c| *c == '\n').map_or(0, |newline| newline + 1);
        let end =
            self.chars[index..].iter().position(|c| *c == '\n').map_or(self.chars.len(), |newline| index + newline);
        (start, end)
    }

    /// The user's characters of the cursor's line, each as where it begins and ends in `chars`. A
    /// newline is always one of its own, so only the line is looked at, however long the text.
    fn clusters(&self) -> Vec<(usize, usize)> {
        let (start, end) = self.line_at(self.cursor);
        let line: String = self.chars[start..end].iter().collect();
        let mut at = start;
        let ends = line.graphemes(true).map(|cluster| {
            let from = at;
            at += cluster.chars().count();
            (from, at)
        });
        ends.collect()
    }

    /// Where the character before the cursor begins (one the cursor is inside of, after a joiner
    /// was typed in front of it, counts as before it).
    fn before(&self) -> usize {
        let found = self.clusters().into_iter().rev().find(|(from, _)| *from < self.cursor);
        found.map_or(self.cursor.saturating_sub(1), |(from, _)| from)
    }

    /// Where the character after the cursor ends.
    fn after(&self) -> usize {
        let found = self.clusters().into_iter().find(|(_, to)| *to > self.cursor);
        found.map_or((self.cursor + 1).min(self.chars.len()), |(_, to)| to)
    }

    pub fn backspace(&mut self) {
        let from = self.before();
        self.chars.drain(from..self.cursor);
        self.cursor = from;
    }

    pub fn delete(&mut self) {
        let to = self.after();
        self.chars.drain(self.cursor..to);
    }

    pub fn left(&mut self) {
        self.cursor = self.before();
    }

    pub fn right(&mut self) {
        self.cursor = self.after();
    }

    /// Start of the current line.
    pub fn home(&mut self) {
        while self.cursor > 0 && self.chars[self.cursor - 1] != '\n' {
            self.cursor -= 1;
        }
    }

    /// End of the current line.
    pub fn end(&mut self) {
        while self.cursor < self.chars.len() && self.chars[self.cursor] != '\n' {
            self.cursor += 1;
        }
    }

    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
        self.browsing = None;
    }

    /// Delete the word before the cursor (Ctrl-W).
    pub fn delete_word(&mut self) {
        let mut from = self.cursor;
        while from > 0 && self.chars[from - 1].is_whitespace() {
            from -= 1;
        }
        while from > 0 && !self.chars[from - 1].is_whitespace() {
            from -= 1;
        }
        self.chars.drain(from..self.cursor);
        self.cursor = from;
    }

    /// Take the text for sending; non-empty messages go into history.
    pub fn take(&mut self) -> String {
        let text = self.text();
        if !text.trim().is_empty() && self.history.last() != Some(&text) {
            self.history.push(text.clone());
        }
        self.clear();
        text
    }

    pub fn history_prev(&mut self) {
        let index = match &self.browsing {
            Some((index, _)) if *index == 0 => return,
            Some((index, _)) => index - 1,
            None if self.history.is_empty() => return,
            None => {
                self.browsing = Some((self.history.len(), self.text()));
                self.history.len() - 1
            }
        };
        self.load(index);
    }

    pub fn history_next(&mut self) {
        let Some((index, draft)) = self.browsing.clone() else { return };
        if index + 1 >= self.history.len() {
            self.chars = draft.chars().collect();
            self.cursor = self.chars.len();
            self.browsing = None;
        } else {
            self.load(index + 1);
        }
    }

    fn load(&mut self, index: usize) {
        let draft = self.browsing.take().map(|(_, d)| d).unwrap_or_default();
        self.chars = self.history[index].chars().collect();
        self.cursor = self.chars.len();
        self.browsing = Some((index, draft));
    }

    /// The text wrapped to `width` columns, and the cursor's (column, row) in it.
    pub fn layout(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let width = width.max(1);
        let mut rows = vec![String::new()];
        let (mut column, mut cursor) = (0usize, (0usize, 0usize));
        let text = self.text();
        let mut next = 0;
        for cluster in text.graphemes(true) {
            let index = next;
            next += cluster.chars().count();
            // The cursor is never shown inside a character.
            let here = (index..next).contains(&self.cursor);
            if here {
                cursor = (column, rows.len() - 1);
            }
            if cluster == "\n" {
                rows.push(String::new());
                column = 0;
                continue;
            }
            let w = columns(cluster);
            if column + w > width {
                rows.push(String::new());
                column = 0;
                if here {
                    cursor = (0, rows.len() - 1);
                }
            }
            rows.last_mut().expect("at least one row").push_str(cluster);
            column += w;
        }
        if self.cursor == self.chars.len() {
            cursor = if column >= width { (0, rows.len()) } else { (column, rows.len() - 1) };
            if column >= width {
                rows.push(String::new());
            }
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_and_history() {
        let mut input = Input::default();
        input.insert_str("hello world");
        input.delete_word();
        assert_eq!(input.text(), "hello ");
        input.home();
        input.insert('>');
        assert_eq!(input.text(), ">hello ");
        assert_eq!(input.take(), ">hello ");
        input.insert_str("draft");
        input.history_prev();
        assert_eq!(input.text(), ">hello ");
        input.history_next();
        assert_eq!(input.text(), "draft");
    }

    /// Decision D136: what is seen as one character is moved over, measured, and deleted as one.
    #[test]
    fn a_character_of_several_code_points_is_edited_whole() {
        // A letter and its accent, a skin tone, a family, a variation selector, a flag, a keycap.
        let seen = ["e\u{301}", "👍🏽", "👩\u{200d}👩\u{200d}👧", "❤\u{fe0f}", "🇨🇳", "1\u{fe0f}\u{20e3}", "你"];
        for one in seen {
            let mut input = Input::default();
            input.insert_str(&format!("a{one}b"));
            let width = columns(one);
            assert_eq!(input.layout(20).1, (2 + width, 0), "{one}");
            input.left();
            assert_eq!(input.layout(20).1, (1 + width, 0), "{one}");
            input.left();
            assert_eq!(input.layout(20).1, (1, 0), "{one}");
            input.right();
            input.backspace();
            assert_eq!(input.text(), "ab", "{one}");
            input.insert_str(one);
            input.left();
            input.delete();
            assert_eq!(input.text(), "ab", "{one}");
            // It never wraps in its middle.
            input.insert_str(one);
            assert_eq!(input.layout(width).0.iter().filter(|row| row.contains(one)).count(), 1, "{one}");
        }
        // Two flags are two characters, and a newline ends one.
        let mut input = Input::default();
        input.insert_str("🇨🇳🇫🇷\n\u{301}x");
        input.home();
        input.backspace();
        input.backspace();
        assert_eq!(input.text(), "🇨🇳\u{301}x");
        // Nothing to delete at either end.
        let mut empty = Input::default();
        empty.backspace();
        empty.delete();
        empty.left();
        empty.right();
        empty.delete_word();
        assert_eq!((empty.text().as_str(), empty.layout(4).1), ("", (0, 0)));
    }

    #[test]
    fn layout_wraps_wide_characters_and_places_the_cursor() {
        let mut input = Input::default();
        input.insert_str("你好世界ab\ncd");
        let (rows, cursor) = input.layout(6);
        assert_eq!(rows, ["你好世", "界ab", "cd"]);
        assert_eq!(cursor, (2, 2));
        input.home();
        assert_eq!(input.layout(6).1, (0, 2));
        input.insert_str("\r\n");
        assert_eq!(input.text(), "你好世界ab\n\ncd");
    }
}
