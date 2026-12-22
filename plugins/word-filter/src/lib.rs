//! Word filter: hides new messages from others that contain words or
//! phrases you choose.
//!
//! - Its panel adds a word or phrase, removes one, or clears the list,
//!   which is saved.
//! - Case is ignored and only whole words count, so "ass" doesn't hide
//!   "class". A phrase matches across any spaces or line breaks.
//! - Your own messages and deleted ones are never hidden.
//!
//! Build: `cargo build --release --target wasm32-wasip2`, then copy
//! `target/wasm32-wasip2/release/wasabi_word_filter.wasm` to
//! `~/.config/wasabi/plugins/word-filter/plugin.wasm` beside `plugin.toml`.

wit_bindgen::generate!({ path: "../../wit/wasabi.wit", world: "plugin" });

use std::sync::Mutex;

use wasabi::plugin::host;
use wasabi::plugin::types::{Button, Field, Item, Piece};

const MOST_ENTRIES: usize = 100;
const MOST_CHARS: usize = 100;

/// Whether a character is part of a word. Unlike `is_alphanumeric` this
/// takes in accents and vowel signs written as separate marks. Chinese,
/// Japanese and Thai put no spaces between words, so their characters
/// don't count and a word of theirs matches anywhere.
fn in_word(c: char) -> bool {
    match u32::from(c) {
        // Thai, kana and Han.
        0x0E00..=0x0E7F | 0x3040..=0x30FF | 0x3400..=0x9FFF | 0xF900..=0xFAFF => false,
        0x20000..=0x3FFFF => false,
        // Punctuation among the Indian scripts.
        0x0964 | 0x0965 | 0x0970 => false,
        // The Indian scripts, with their vowel signs and viramas.
        0x0900..=0x0DFF => true,
        // Combining marks and joiners.
        0x0300..=0x036F
        | 0x0483..=0x0489
        | 0x0591..=0x05BD
        | 0x05BF
        | 0x05C1
        | 0x05C2
        | 0x05C4
        | 0x05C5
        | 0x05C7
        | 0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E8
        | 0x06EA..=0x06ED
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x200C
        | 0x200D
        | 0x20D0..=0x20FF
        | 0xFE20..=0xFE2F => true,
        _ => c.is_alphanumeric(),
    }
}

/// Text as it is compared: lower case, one space between words.
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(word.to_lowercase().chars().map(|c| match c {
            'ς' => 'σ',
            '’' => '\'',
            c => c,
        }));
    }
    out
}

/// Whether folded `text` has folded `word` on its own.
fn has_word(text: &str, word: &str) -> bool {
    let (Some(first), Some(last)) = (word.chars().next(), word.chars().next_back()) else {
        return false;
    };
    let mut from = 0;
    while let Some(found) = text[from..].find(word) {
        let start = from + found;
        let joined_before =
            in_word(first) && text[..start].chars().next_back().is_some_and(in_word);
        let joined_after = in_word(last)
            && text[start + word.len()..]
                .chars()
                .next()
                .is_some_and(in_word);
        if !joined_before && !joined_after {
            return true;
        }
        from = start + first.len_utf8();
    }
    false
}

/// The words and phrases to hide, as typed.
#[derive(Default)]
struct Words {
    list: Vec<String>,
    /// The same, folded.
    folded: Vec<String>,
}

impl Words {
    fn add(&mut self, entry: &str) -> Result<(), String> {
        let entry = entry.split_whitespace().collect::<Vec<_>>().join(" ");
        let folded = fold(&entry);
        if folded.is_empty() || self.folded.contains(&folded) {
            return Ok(());
        }
        if entry.chars().count() > MOST_CHARS {
            return Err(format!(
                "Not added: at most {MOST_CHARS} characters for each entry."
            ));
        }
        if self.list.len() >= MOST_ENTRIES {
            return Err(format!(
                "Not added: the list is full at {MOST_ENTRIES} entries."
            ));
        }
        self.list.push(entry);
        self.folded.push(folded);
        Ok(())
    }

    fn remove(&mut self, entry: &str) {
        if let Some(ix) = self.list.iter().position(|w| w == entry) {
            self.list.remove(ix);
            self.folded.remove(ix);
        }
    }

    /// One entry a line.
    fn parse(saved: &str) -> Words {
        let mut words = Words::default();
        for line in saved.lines() {
            let _ = words.add(line);
        }
        words
    }

    fn encode(&self) -> String {
        self.list.join("\n")
    }

    fn found_in(&self, text: &str) -> bool {
        if self.folded.is_empty() {
            return false;
        }
        let text = fold(text);
        self.folded.iter().any(|w| has_word(&text, w))
    }
}

fn hides(words: &Words, from_me: bool, kind: &str, text: Option<&str>) -> bool {
    !from_me && kind != "deleted" && text.is_some_and(|t| words.found_in(t))
}

fn panel_of(words: &Words, notice: Option<String>) -> Panel {
    let mut items = vec![Item::Field(Field {
        id: "new".into(),
        placeholder: "Add a word or phrase".into(),
        value: String::new(),
    })];
    items.extend(notice.map(Item::Text));
    if words.list.is_empty() {
        items.push(Item::Muted("No words yet.".into()));
    }
    for entry in &words.list {
        items.push(Item::Row(vec![
            Piece::Text(entry.clone()),
            Piece::Button(Button {
                // By its words, so an out of date panel can't remove another.
                id: format!("remove:{entry}"),
                label: "Remove".into(),
            }),
        ]));
    }
    if !words.list.is_empty() {
        items.push(Item::Button(Button {
            id: "clear".into(),
            label: "Clear all".into(),
        }));
    }
    items.push(Item::Divider);
    items.push(Item::Muted(
        "New messages from others with these words are hidden behind a line you can open. \
         Their desktop notifications still show."
            .into(),
    ));
    Panel {
        title: "Word filter".into(),
        items,
    }
}

/// The list, once loaded.
static WORDS: Mutex<Option<Words>> = Mutex::new(None);

fn with_words<T>(f: impl FnOnce(&mut Words) -> T) -> T {
    let mut words = WORDS.lock().unwrap();
    f(words.get_or_insert_with(|| match host::saved("words") {
        Ok(saved) => Words::parse(&saved.unwrap_or_default()),
        Err(e) => {
            host::log(&format!("couldn't load the words: {e}"));
            Words::default()
        }
    }))
}

struct WordFilter;

impl Guest for WordFilter {
    fn commands() -> Vec<Command> {
        Vec::new()
    }

    fn run_command(_id: String, _chat: Option<String>) {}

    fn on_message(message: Message) -> Display {
        let hide = with_words(|words| {
            hides(
                words,
                message.from_me,
                &message.kind,
                message.text.as_deref(),
            )
        });
        if hide { Display::Hide } else { Display::Keep }
    }

    fn filter_signal(_signal: Signal) -> bool {
        true
    }

    fn panel(_chat: Option<String>) -> Option<Panel> {
        Some(with_words(|words| panel_of(words, None)))
    }

    fn on_panel_event(event: PanelEvent, _chat: Option<String>) -> Option<Panel> {
        Some(with_words(|words| {
            let before = words.encode();
            let mut notice = None;
            match event {
                PanelEvent::Submit((id, text)) if id == "new" => notice = words.add(&text).err(),
                PanelEvent::Click(id) if id == "clear" => *words = Words::default(),
                PanelEvent::Click(id) => {
                    if let Some(entry) = id.strip_prefix("remove:") {
                        words.remove(entry);
                    }
                }
                _ => {}
            }
            let now = words.encode();
            if now != before
                && let Err(e) = host::save("words", (!now.is_empty()).then_some(now.as_str()))
            {
                host::log(&format!("couldn't save the words: {e}"));
                notice = Some("Couldn't save this: it will be forgotten on restart.".into());
            }
            panel_of(words, notice)
        }))
    }
}

export!(WordFilter);

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Words {
        let mut w = Words::default();
        for entry in list {
            w.add(entry).unwrap();
        }
        w
    }

    fn finds(entry: &str, yes: &[&str], no: &[&str]) {
        let w = words(&[entry]);
        for text in yes {
            assert!(w.found_in(text), "{entry:?} should be in {text:?}");
        }
        for text in no {
            assert!(!w.found_in(text), "{entry:?} shouldn't be in {text:?}");
        }
    }

    #[test]
    fn whole_words_only_in_any_case() {
        finds(
            "ass",
            &["ass", "ASS!", "(Ass)", "what an ass.", "_ass_", "a\nass\n"],
            &["class", "assume", "bass guitar", "ass1", "as s"],
        );
        // A later match counts when an earlier one is part of a word.
        finds("ana", &["banana ana", "anana ana"], &["banana"]);
        finds("a a", &["xa a a"], &["xa a"]);
    }

    #[test]
    fn phrases_cross_any_space() {
        finds(
            "  Free   Money ",
            &["free money", "FREE\n\n money!", "get free\u{a0}money now"],
            &["freemoney", "free moneys", "carefree money", "free, money"],
        );
    }

    #[test]
    fn accents_and_other_scripts() {
        finds("café", &["CAFÉ ok"], &["cafés"]);
        // The accent as a separate mark belongs to its word.
        finds("cafe", &["cafe"], &["cafe\u{301}", "café"]);
        finds("नम", &["नम है", "नम।"], &["नमस्ते", "नमी", "नम्र", "नम\u{93c}"]);
        finds("क", &["क ख"], &["का", "क\u{94d}ष", "कि"]);
        finds("बुरा", &["बहुत बुरा!"], &["बुराई"]);
        finds("привет", &["ПРИВЕТ"], &["приветы"]);
        finds("οδοσ", &["ΟΔΟΣ"], &[]);
        finds("don't", &["Don’t."], &["dont"]);
    }

    #[test]
    fn symbols_and_unspaced_scripts_match_anywhere_they_can() {
        finds("💩", &["haha💩", "💩💩"], &[]);
        finds("c++", &["I like C++.", "c++11"], &["abc++"]);
        finds("赌博", &["网上赌博网站"], &["赌"]);
    }

    #[test]
    fn mine_deleted_and_empty_are_left_alone() {
        let w = words(&["spam"]);
        assert!(hides(&w, false, "text", Some("spam")));
        assert!(hides(&w, false, "image", Some("spam")));
        assert!(!hides(&w, true, "text", Some("spam")));
        assert!(!hides(&w, false, "deleted", Some("spam")));
        assert!(!hides(&w, false, "image", None));
        assert!(!hides(&Words::default(), false, "text", Some("spam")));
    }

    #[test]
    fn entries_are_trimmed_unique_and_limited() {
        let mut w = words(&["  Hello  there ", "", "   ", "hello there"]);
        assert_eq!(w.list, ["Hello there"]);
        assert!(w.add(&"é".repeat(MOST_CHARS)).is_ok());
        assert!(w.add(&"é".repeat(MOST_CHARS + 1)).is_err());
        for n in w.list.len()..MOST_ENTRIES {
            w.add(&format!("w{n}")).unwrap();
        }
        assert!(w.add("one more").is_err());
        // One already there is no complaint.
        assert!(w.add("HELLO THERE").is_ok());
        assert_eq!(w.list.len(), MOST_ENTRIES);
        w.remove("Hello there");
        assert!(!w.found_in("hello there"));
        assert_eq!(w.list.len(), w.folded.len());
    }

    #[test]
    fn the_list_round_trips() {
        let w = words(&["One", "two words"]);
        assert_eq!(Words::parse(&w.encode()).list, w.list);
        assert!(Words::parse("").list.is_empty());
    }

    #[test]
    fn the_panel_lists_entries_and_the_notice() {
        let p = panel_of(&words(&["a b"]), Some("full".into()));
        assert!(
            p.items
                .iter()
                .any(|i| matches!(i, Item::Text(t) if t == "full"))
        );
        assert!(p.items.iter().any(|i| matches!(i, Item::Row(r)
            if matches!(r.as_slice(), [Piece::Text(t), Piece::Button(b)]
                if t == "a b" && b.id == "remove:a b"))));
    }

    #[test]
    fn a_long_message_is_quick() {
        let entries: Vec<String> = (0..MOST_ENTRIES).map(|n| format!("word{n}")).collect();
        let w = words(&entries.iter().map(String::as_str).collect::<Vec<_>>());
        let text = "word ".repeat(13_000);
        let start = std::time::Instant::now();
        assert!(!w.found_in(&text));
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }
}
