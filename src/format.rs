//! WhatsApp text formatting: *bold*, _italic_, ~strike~, `mono` and
//! ```code```, plus links. Markers only count at word edges, the way
//! WhatsApp reads them, so "2*3*4" and snake_case_names stay as typed.

use std::ops::Range;

/// The styles on one stretch of text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub mono: bool,
    pub link: bool,
}

/// Text with its markers removed, the styled stretches, and the links.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Formatted {
    pub text: String,
    /// Sorted, non-overlapping; unstyled text has no run.
    pub runs: Vec<(Range<usize>, Marks)>,
    /// Byte ranges of `text` and where each link goes.
    pub links: Vec<(Range<usize>, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Bold,
    Italic,
    Strike,
    Mono,
}

pub fn parse(input: &str) -> Formatted {
    let mut text = String::with_capacity(input.len());
    let mut spans = Vec::new();
    walk(input, &mut text, &mut spans);
    let links = find_links(&text);
    let runs = flatten(&text, &spans, &links);
    Formatted { text, runs, links }
}

fn marker(b: u8) -> Option<Style> {
    match b {
        b'*' => Some(Style::Bold),
        b'_' => Some(Style::Italic),
        b'~' => Some(Style::Strike),
        b'`' => Some(Style::Mono),
        _ => None,
    }
}

/// A character that can't touch a marker from outside: letters and digits.
fn wordy(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric())
}

fn walk(s: &str, out: &mut String, spans: &mut Vec<(Range<usize>, Style)>) {
    let b = s.as_bytes();
    let mut i = 0;
    let mut literal = 0;
    while i < b.len() {
        // Code blocks: ```...```, across lines, nothing inside them counts.
        // Markers are ASCII, so `i` is a character boundary whenever b[i] is one.
        if b[i] == b'`'
            && s[i..].starts_with("```")
            && let Some(end) = s[i + 3..].find("```")
            && end > 0
        {
            out.push_str(&s[literal..i]);
            let start = out.len();
            out.push_str(&s[i + 3..i + 3 + end]);
            spans.push((start..out.len(), Style::Mono));
            i += 3 + end + 3;
            literal = i;
            continue;
        }
        if let Some(style) = marker(b[i])
            && !wordy(s[..i].chars().next_back())
            && let Some(close) = closer(s, i)
        {
            out.push_str(&s[literal..i]);
            let start = out.len();
            let inner = &s[i + 1..close];
            if style == Style::Mono {
                out.push_str(inner);
            } else {
                walk(inner, out, spans);
            }
            spans.push((start..out.len(), style));
            i = close + 1;
            literal = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&s[literal..]);
}

/// Where the marker opened at `open` closes, on the same line.
fn closer(s: &str, open: usize) -> Option<usize> {
    let b = s.as_bytes();
    let m = b[open];
    let first = s[open + 1..].chars().next()?;
    if first.is_whitespace() || first as u32 == m as u32 {
        return None;
    }
    let mut k = open + 1;
    while k < b.len() {
        match b[k] {
            b'\n' => return None,
            c if c == m => {
                let before = s[..k].chars().next_back();
                let after = s[k + 1..].chars().next();
                if before.is_some_and(|c| !c.is_whitespace()) && !wordy(after) {
                    return Some(k);
                }
            }
            _ => {}
        }
        k += 1;
    }
    None
}

/// Web links: http(s)://… or www.…, starting a word, up to the next space,
/// without trailing punctuation.
fn find_links(text: &str) -> Vec<(Range<usize>, String)> {
    let mut links = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let starts =
            rest.starts_with("https://") || rest.starts_with("http://") || rest.starts_with("www.");
        if starts && !wordy(text[..i].chars().next_back()) {
            let len = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let url = rest[..len].trim_end_matches(['.', ',', '!', '?', ':', ';', ')', '\'', '"']);
            if url.len() > "www.".len() {
                let target = if url.starts_with("www.") {
                    format!("https://{url}")
                } else {
                    url.to_owned()
                };
                links.push((i..i + url.len(), target));
                i += url.len();
                continue;
            }
        }
        i += rest.chars().next().map_or(1, char::len_utf8);
    }
    links
}

/// Cut overlapping styles into stretches that each carry all their styles.
fn flatten(
    text: &str,
    spans: &[(Range<usize>, Style)],
    links: &[(Range<usize>, String)],
) -> Vec<(Range<usize>, Marks)> {
    let mut cuts: Vec<usize> = spans
        .iter()
        .flat_map(|(r, _)| [r.start, r.end])
        .chain(links.iter().flat_map(|(r, _)| [r.start, r.end]))
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut runs: Vec<(Range<usize>, Marks)> = Vec::new();
    for pair in cuts.windows(2) {
        let range = pair[0]..pair[1];
        if range.is_empty() || !text.is_char_boundary(range.start) {
            continue;
        }
        let mut marks = Marks::default();
        for (r, style) in spans {
            if r.start <= range.start && range.end <= r.end {
                match style {
                    Style::Bold => marks.bold = true,
                    Style::Italic => marks.italic = true,
                    Style::Strike => marks.strike = true,
                    Style::Mono => marks.mono = true,
                }
            }
        }
        marks.link = links
            .iter()
            .any(|(r, _)| r.start <= range.start && range.end <= r.end);
        if marks == Marks::default() {
            continue;
        }
        match runs.last_mut() {
            Some((last, m)) if last.end == range.start && *m == marks => last.end = range.end,
            _ => runs.push((range, marks)),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled(input: &str) -> (String, Vec<(String, Marks)>) {
        let f = parse(input);
        let runs = f
            .runs
            .iter()
            .map(|(r, m)| (f.text[r.clone()].to_owned(), *m))
            .collect();
        (f.text, runs)
    }

    const B: Marks = Marks {
        bold: true,
        italic: false,
        strike: false,
        mono: false,
        link: false,
    };

    #[test]
    fn simple_styles_lose_their_markers() {
        let (text, runs) = styled("a *bold* and _it_ and ~gone~ and `code`");
        assert_eq!(text, "a bold and it and gone and code");
        assert_eq!(runs[0], ("bold".to_owned(), B));
        assert!(runs[1].1.italic && runs[2].1.strike && runs[3].1.mono);
    }

    #[test]
    fn markers_inside_words_are_left_alone() {
        for s in [
            "2*3*4",
            "snake_case_name",
            "a * b * c",
            "*nope *",
            "* nope*",
            "**",
        ] {
            assert_eq!(parse(s).text, s, "{s}");
            assert!(parse(s).runs.is_empty(), "{s}");
        }
    }

    #[test]
    fn styles_nest_and_combine() {
        let (text, runs) = styled("*bold _both_*");
        assert_eq!(text, "bold both");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0], ("bold ".to_owned(), B));
        assert!(runs[1].1.bold && runs[1].1.italic);
    }

    #[test]
    fn code_blocks_keep_their_inside() {
        let f = parse("see ```let *x* = 1;\nok``` done");
        assert_eq!(f.text, "see let *x* = 1;\nok done");
        assert_eq!(f.runs.len(), 1);
        assert!(f.runs[0].1.mono);
        // Inline styles don't cross lines.
        assert_eq!(parse("*a\nb*").text, "*a\nb*");
    }

    #[test]
    fn links_are_found_and_trimmed() {
        let f = parse("look: https://example.com/a?b=1, and www.rust-lang.org.");
        let urls: Vec<_> = f.links.iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(
            urls,
            ["https://example.com/a?b=1", "https://www.rust-lang.org"]
        );
        assert_eq!(&f.text[f.links[0].0.clone()], "https://example.com/a?b=1");
        assert!(f.runs.iter().all(|(_, m)| m.link));
        assert!(parse("notawww.thing").links.is_empty());
    }

    #[test]
    fn multibyte_text_is_safe() {
        let f = parse("नमस्ते *दुनिया* 🙂 _ok_");
        assert_eq!(f.text, "नमस्ते दुनिया 🙂 ok");
        assert_eq!(&f.text[f.runs[0].0.clone()], "दुनिया");
    }
}
