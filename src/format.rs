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
    Link,
}

pub fn parse(input: &str) -> Formatted {
    // Plain messages need neither the marker parser nor URL detection.
    if !input
        .bytes()
        .any(|b| matches!(b, b'*' | b'_' | b'~' | b'`' | b':' | b'.' | b'@'))
    {
        return Formatted {
            text: input.to_owned(),
            ..Default::default()
        };
    }
    let mut text = String::with_capacity(input.len());
    let mut spans = Vec::new();
    walk(input, &mut text, &mut spans);
    let links = find_links(&text);
    let runs = flatten(&spans, &links);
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
    // Once a search reaches the end of the line, another opener of
    // that style on the same line cannot find a closer either.
    let mut exhausted = [false; 4];
    while i < b.len() {
        if b[i] == b'\n' {
            exhausted.fill(false);
        }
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
            if s[i..i + 3 + end].contains('\n') {
                exhausted.fill(false);
            }
            i += 3 + end + 3;
            literal = i;
            continue;
        }
        if let Some(style) = marker(b[i])
            && !exhausted[style as usize]
            && !wordy(s[..i].chars().next_back())
            && let Some(close) = closer(s, i, &mut exhausted[style as usize])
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
fn closer(s: &str, open: usize, exhausted: &mut bool) -> Option<usize> {
    let b = s.as_bytes();
    let m = b[open];
    let first = s[open + 1..].chars().next()?;
    if first.is_whitespace() || first as u32 == m as u32 {
        return None;
    }
    let mut k = open + 1;
    while k < b.len() {
        match b[k] {
            b'\n' => break,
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
    *exhausted = true;
    None
}

/// Links: web addresses with a scheme or starting "www.", and email
/// addresses. linkify finds where each one ends, leaving out trailing
/// punctuation and an unmatched closing bracket.
fn find_links(text: &str) -> Vec<(Range<usize>, String)> {
    let mut finder = linkify::LinkFinder::new();
    finder.url_must_have_scheme(false);
    finder
        .links(text)
        .filter_map(|link| {
            let found = link.as_str();
            let target = match link.kind() {
                linkify::LinkKind::Email => format!("mailto:{found}"),
                _ if found.starts_with("www.") => format!("https://{found}"),
                // Only web links: not file.txt, ftp:// or a bare domain.
                _ if found.starts_with("https://") || found.starts_with("http://") => {
                    found.to_owned()
                }
                _ => return None,
            };
            Some((link.start()..link.end(), target))
        })
        .collect()
}

/// Cut overlapping styles into stretches that each carry all their styles.
fn flatten(
    spans: &[(Range<usize>, Style)],
    links: &[(Range<usize>, String)],
) -> Vec<(Range<usize>, Marks)> {
    // Sweep the boundaries once. Checking every span at every boundary
    // made drawing a long, heavily formatted message quadratic.
    let mut edges = Vec::with_capacity(2 * (spans.len() + links.len()));
    let mut add = |range: &Range<usize>, style| {
        if !range.is_empty() {
            edges.push((range.start, style, true));
            edges.push((range.end, style, false));
        }
    };
    for (range, style) in spans {
        add(range, *style);
    }
    for (range, _) in links {
        add(range, Style::Link);
    }
    edges.sort_unstable_by_key(|edge| edge.0);
    let mut active = [0usize; 5];
    let mut runs: Vec<(Range<usize>, Marks)> = Vec::new();
    for pair in edges.windows(2) {
        let (start, style, opening) = pair[0];
        let count = &mut active[style as usize];
        if opening {
            *count += 1;
        } else {
            *count -= 1;
        }
        // All boundaries come from the parser or linkify. Apply all
        // changes at one byte offset before emitting the following run.
        let range = start..pair[1].0;
        if range.is_empty() {
            continue;
        }
        let marks = Marks {
            bold: active[Style::Bold as usize] > 0,
            italic: active[Style::Italic as usize] > 0,
            strike: active[Style::Strike as usize] > 0,
            mono: active[Style::Mono as usize] > 0,
            link: active[Style::Link as usize] > 0,
        };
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
        assert!(parse("see readme.md or ftp://x.org").links.is_empty());
        let f = parse(
            "(https://en.wikipedia.org/wiki/Rust_(programming_language)) mail me@example.com",
        );
        let urls: Vec<_> = f.links.iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                "mailto:me@example.com"
            ]
        );
    }

    #[test]
    fn adjacent_and_overlapping_ranges_preserve_all_active_styles() {
        let spans = [
            (0..4, Style::Bold),
            (2..5, Style::Bold),
            (5..6, Style::Bold),
            (2..4, Style::Italic),
            (3..3, Style::Mono),
        ];
        let links = [(2..5, "url".to_owned())];
        assert_eq!(
            flatten(&spans, &links),
            vec![
                (0..2, B),
                (
                    2..4,
                    Marks {
                        italic: true,
                        link: true,
                        ..B
                    }
                ),
                (4..5, Marks { link: true, ..B }),
                (5..6, B),
            ]
        );
    }

    #[test]
    fn unmatched_markers_do_not_hide_later_lines_or_other_styles() {
        let prefix = "*open ".repeat(4096);
        let result = parse(&format!("{prefix}_yes_\n*ok*"));
        assert_eq!(result.text, format!("{prefix}yes\nok"));
        assert_eq!(result.runs.len(), 2);
        assert!(result.runs[0].1.italic && result.runs[1].1.bold);
        assert_eq!(parse("*bad ```a\nb``` *ok*").text, "*bad a\nb ok");
        assert_eq!(parse("* *valid*").text, "* valid");
    }

    #[test]
    fn multibyte_text_is_safe() {
        let f = parse("नमस्ते *दुनिया* 🙂 _ok_");
        assert_eq!(f.text, "नमस्ते दुनिया 🙂 ok");
        assert_eq!(&f.text[f.runs[0].0.clone()], "दुनिया");
    }
}
