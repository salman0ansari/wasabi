//! "Replace text with emoji": a smiley typed by itself becomes its emoji when
//! a space follows, or when the message is sent. Backspace straight after
//! brings the typed text back.
use super::*;

const SMILEYS: [(&str, &str); 17] = [
    (":)", "🙂"),
    (":-)", "🙂"),
    (":D", "😃"),
    (":-D", "😃"),
    (";)", "😉"),
    (";-)", "😉"),
    (":(", "🙁"),
    (":-(", "🙁"),
    (":P", "😛"),
    (":-P", "😛"),
    (":O", "😮"),
    (":-O", "😮"),
    (":/", "😕"),
    (":-/", "😕"),
    (":'(", "😢"),
    (":*", "😘"),
    ("<3", "❤️"),
];

#[derive(Default)]
pub(super) struct Smileys {
    /// The one just replaced: where, what was typed and its emoji.
    last: Option<(usize, &'static str, &'static str)>,
    /// The message up to a smiley that was brought back, so sending it
    /// leaves it alone.
    kept: Option<String>,
}

/// The smiley that `head` ends with, if it stands alone and isn't in code.
fn ending(head: &str) -> Option<(usize, &'static str, &'static str)> {
    let &(typed, emoji) = SMILEYS.iter().find(|(s, _)| head.ends_with(s))?;
    let start = head.len() - typed.len();
    let before = &head[..start];
    let alone = before.chars().next_back().is_none_or(char::is_whitespace);
    (alone && !in_code(before)).then_some((start, typed, emoji))
}

/// Whether text after `before` would be inside ``` or `.
fn in_code(before: &str) -> bool {
    let inside_block = before.split("```").count().is_multiple_of(2);
    let after = before.rsplit("```").next();
    let last_line = after.and_then(|s| s.rsplit('\n').next());
    inside_block || last_line.is_some_and(|line| line.matches('`').count() % 2 == 1)
}

impl Smileys {
    /// A space or new line is about to be typed at the cursor.
    fn replace(&mut self, edit: &mut rune::TextEdit) {
        let (from, to) = edit.range();
        if from != to {
            return;
        }
        let Some((start, typed, emoji)) = ending(&edit.text[..from]) else {
            return;
        };
        edit.set_selection(start, from);
        edit.insert(emoji);
        self.last = Some((start, typed, emoji));
    }

    /// Backspace: undo the replacement if nothing happened since.
    fn restore(&mut self, edit: &mut rune::TextEdit) -> bool {
        let Some((start, typed, emoji)) = self.last.take() else {
            return false;
        };
        let (from, to) = edit.range();
        let after = edit
            .text
            .get(start..from)
            .and_then(|s| s.strip_prefix(emoji));
        if from != to || !after.is_some_and(|s| s == " " || s == "\n") {
            return false;
        }
        edit.set_selection(start, start + emoji.len());
        edit.insert(typed);
        edit.set_caret(from - emoji.len() + typed.len());
        self.kept = Some(edit.text[..start + typed.len()].trim_start().to_owned());
        true
    }

    /// The message about to be sent, with a smiley at its end replaced.
    /// `original` is the text being edited, whose own smileys stay.
    pub(super) fn sending(&mut self, text: String, original: Option<&str>) -> String {
        self.last = None;
        let kept = self.kept.take();
        let Some((start, typed, emoji)) = ending(&text) else {
            return text;
        };
        if kept.as_deref() == Some(&text) || original.is_some_and(|o| o.trim().ends_with(typed)) {
            return text;
        }
        format!("{}{emoji}", &text[..start])
    }
}

impl Wasabi {
    /// Watch keys going to the message box. True if this one was used up.
    pub(super) fn smiley_key(&mut self, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
        let mods = event.mods;
        if !self.settings.emoji_text
            || tx.focused() != Some(self.composer.key)
            || mods.cmd
            || mods.alt
        {
            return false;
        }
        match &event.key {
            rune::Key::Backspace => self.smileys.restore(&mut self.composer.edit),
            key => {
                let space = matches!(key, rune::Key::Text(t) if &**t == " ");
                // Enter only starts a new line with the right Shift or Ctrl (Cmd).
                let line = *key == rune::Key::Enter
                    && (mods.shift || self.settings.ctrl_enter_sends && !mods.cmd);
                // Shift on the way to the next character changes nothing.
                if matches!(key, rune::Key::Text(_) | rune::Key::Enter) {
                    self.smileys.last = None;
                }
                if space || line {
                    self.smileys.replace(&mut self.composer.edit);
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> (Smileys, rune::TextEdit) {
        let mut edit = rune::TextEdit::new(text);
        edit.set_caret(text.len());
        let mut smileys = Smileys::default();
        smileys.replace(&mut edit);
        (smileys, edit)
    }

    #[test]
    fn a_smiley_standing_alone_becomes_its_emoji() {
        for (before, after) in [
            (":)", "🙂"),
            ("hi :D", "hi 😃"),
            ("ok\n;)", "ok\n😉"),
            ("love <3", "love ❤️"),
            ("oh :'(", "oh 😢"),
            ("`a` :P", "`a` 😛"),
            ("```a``` :O", "```a``` 😮"),
        ] {
            let (_, edit) = typed(before);
            assert_eq!(edit.text, after);
            assert_eq!(edit.range(), (after.len(), after.len()));
        }
        for left in [
            "http:/",
            "10:/",
            "a:)",
            "(:)",
            "at 10:30",
            "`x :)",
            "```\ncode :)",
            "x<3",
        ] {
            assert_eq!(typed(left).1.text, left);
        }
    }

    #[test]
    fn the_cursor_stays_after_a_smiley_replaced_mid_text() {
        let mut edit = rune::TextEdit::new("a :) b");
        edit.set_caret(4);
        Smileys::default().replace(&mut edit);
        assert_eq!(edit.text, "a 🙂 b");
        assert_eq!(edit.range(), ("a 🙂".len(), "a 🙂".len()));
    }

    #[test]
    fn backspace_straight_after_brings_the_text_back_and_keeps_it() {
        let (mut smileys, mut edit) = typed("hi :)");
        edit.insert(" ");
        assert!(smileys.restore(&mut edit));
        assert_eq!(edit.text, "hi :) ");
        assert_eq!(edit.range(), (6, 6));
        // Only once, and sending it now leaves it as typed.
        assert!(!smileys.restore(&mut edit));
        assert_eq!(smileys.sending("hi :)".into(), None), "hi :)");
        assert_eq!(smileys.sending("hi :)".into(), None), "hi 🙂");
        // Not once something else has been typed.
        let (mut smileys, mut edit) = typed(":)");
        edit.insert(" x");
        assert!(!smileys.restore(&mut edit));
    }

    #[test]
    fn sending_replaces_the_last_smiley_but_not_one_already_in_an_edit() {
        let mut smileys = Smileys::default();
        assert_eq!(smileys.sending("bye :(".into(), None), "bye 🙁");
        assert_eq!(smileys.sending("see http:/".into(), None), "see http:/");
        assert_eq!(smileys.sending("so :)".into(), Some("so :)")), "so :)");
        assert_eq!(smileys.sending("so :D".into(), Some("so")), "so 😃");
    }
}
