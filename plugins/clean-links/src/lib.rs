//! Clean links: shows links without their tracking parameters.
//!
//! - utm_*, fbclid, gclid and the like are removed from any http or https
//!   link; `si` on YouTube and Spotify links; `s` and `t` on X links.
//! - Everything else stays exactly as it was. When in doubt, a parameter
//!   is kept: cleaning must never eat text or break a link.
//! - Only what is shown here changes, not the message.
//!
//! Build: `cargo build --release --target wasm32-wasip2`, then copy
//! `target/wasm32-wasip2/release/wasabi_clean_links.wasm` to
//! `~/.config/wasabi/plugins/clean-links/plugin.wasm` beside `plugin.toml`.

wit_bindgen::generate!({ path: "../../wit/wasabi.wit", world: "plugin" });

/// Tracking parameters on any site, besides `utm_*`.
const ANYWHERE: [&str; 15] = [
    "fbclid", "gclid", "dclid", "gbraid", "wbraid", "msclkid", "igsh", "igshid", "mc_cid",
    "mc_eid", "_hsenc", "_hsmi", "yclid", "twclid", "ttclid",
];

fn tracking(name: &str, host: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("utm_") || ANYWHERE.contains(&lower.as_str()) {
        return true;
    }
    let on = |site: &str| {
        host.strip_suffix(site)
            .is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
    };
    match name {
        "si" => on("youtube.com") || on("youtu.be") || host == "open.spotify.com",
        "s" | "t" => on("x.com") || on("twitter.com"),
        _ => false,
    }
}

/// The length of `http://` or `https://` at the start, in any case.
fn scheme(bytes: &[u8]) -> Option<usize> {
    [&b"https://"[..], b"http://"]
        .iter()
        .find(|s| {
            bytes
                .get(..s.len())
                .is_some_and(|b| b.eq_ignore_ascii_case(s))
        })
        .map(|s| s.len())
}

fn ends_link(c: char) -> bool {
    c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '`')
}

/// Punctuation that closes the sentence or formatting around a link rather
/// than the link itself.
fn trailing(c: char, underscore: bool) -> bool {
    if c.is_ascii() {
        matches!(
            c,
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | ')' | ']' | '}' | '*' | '~' | '|'
        ) || (underscore && c == '_')
    } else {
        !c.is_alphanumeric()
    }
}

/// Whether the parameter that ends a link is plainly all link. Anything
/// else may be text typed against it, so it is left alone.
fn plain(param: &str) -> bool {
    param
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.~%+=".contains(&b))
}

/// One link, without trailing punctuation, cleaned. None if unchanged.
fn clean_link(link: &str) -> Option<String> {
    let after = &link[scheme(link.as_bytes())?..];
    let authority = &after[..after.find(['/', '?', '#']).unwrap_or(after.len())];
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }

    let (before_fragment, fragment) = link.split_at(link.find('#').unwrap_or(link.len()));
    let (base, query) = before_fragment.split_once('?')?;

    let mut out = String::with_capacity(link.len());
    out.push_str(base);
    let mut removed = false;
    let mut kept_any = false;
    let mut separator = "?";
    let mut rest = query;
    loop {
        let (param, next) = match rest.find('&') {
            Some(at) => {
                let sep = if rest[at..].starts_with("&amp;") {
                    "&amp;"
                } else {
                    "&"
                };
                (&rest[..at], Some((sep, &rest[at + sep.len()..])))
            }
            None => (rest, None),
        };
        let name = param.split('=').next().unwrap_or_default();
        let last = next.is_none() && fragment.is_empty();
        if tracking(name, &host) && (!last || plain(param)) {
            removed = true;
        } else if kept_any || !param.is_empty() {
            out.push_str(if kept_any { separator } else { "?" });
            out.push_str(param);
            kept_any = true;
        }
        let Some((sep, after)) = next else { break };
        separator = sep;
        rest = after;
    }
    if !removed {
        return None;
    }
    out.push_str(fragment);
    Some(out)
}

/// The text with every link cleaned, or None if there was nothing to remove.
/// One pass, however long the text.
fn clean(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = String::new();
    // How much of the text is already in `out`.
    let mut copied = 0;
    let mut at = 0;
    // Whether this line has a `_` outside links, so that one after a link
    // closes italics.
    let mut underscore = false;
    while at < bytes.len() {
        if scheme(&bytes[at..]).is_none() {
            match bytes[at] {
                b'_' => underscore = true,
                b'\n' => underscore = false,
                _ => {}
            }
            at += 1;
            continue;
        }
        // A link starts on an ASCII letter, so `at` is a character boundary.
        let rest = &text[at..];
        let end = rest.find(ends_link).unwrap_or(rest.len());
        let link = rest[..end].trim_end_matches(|c| trailing(c, underscore));
        if let Some(cleaned) = clean_link(link) {
            out.push_str(&text[copied..at]);
            out.push_str(&cleaned);
            copied = at + link.len();
        }
        at += end;
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

struct CleanLinks;

impl Guest for CleanLinks {
    fn commands() -> Vec<Command> {
        Vec::new()
    }

    fn run_command(_id: String, _chat: Option<String>) {}

    fn on_message(message: Message) -> Display {
        if message.kind == "deleted" {
            return Display::Keep;
        }
        match message.text.as_deref().and_then(clean) {
            Some(text) => Display::Replace(text),
            None => Display::Keep,
        }
    }

    fn filter_signal(_signal: Signal) -> bool {
        true
    }

    fn panel(_chat: Option<String>) -> Option<Panel> {
        None
    }

    fn on_panel_event(_event: PanelEvent, _chat: Option<String>) -> Option<Panel> {
        None
    }
}

export!(CleanLinks);

#[cfg(test)]
mod tests {
    use super::*;

    fn check(cases: &[(&str, &str)]) {
        for (from, to) in cases {
            assert_eq!(clean(from).as_deref(), Some(*to), "{from}");
            assert_eq!(clean(to), None, "cleaning {to} again");
        }
    }

    fn unchanged(cases: &[&str]) {
        for text in cases {
            assert_eq!(clean(text), None, "{text}");
        }
    }

    #[test]
    fn removes_the_listed_parameters() {
        for name in ANYWHERE
            .iter()
            .chain(&["utm_source", "utm_medium", "utm_x"])
        {
            check(&[(&format!("https://a.com/p?{name}=1"), "https://a.com/p")]);
        }
        check(&[
            ("https://a.com/?UTM_Source=x&FBCLID=y", "https://a.com/"),
            ("https://a.com/?fbclid", "https://a.com/"),
            ("https://a.com/?fbclid=", "https://a.com/"),
        ]);
    }

    #[test]
    fn keeps_others_in_their_order_and_encoding() {
        check(&[
            (
                "https://a.com/?z=%20a+b&utm_source=n&a=&flag&fbclid=1&q=%e2%9c%93",
                "https://a.com/?z=%20a+b&a=&flag&q=%e2%9c%93",
            ),
            ("https://a.com/?utm_a=1&b=2", "https://a.com/?b=2"),
            ("https://a.com/?b=2&utm_a=1", "https://a.com/?b=2"),
            ("https://a.com/?utm_a=1&utm_b=2", "https://a.com/"),
            ("https://a.com/?&utm_a=1", "https://a.com/"),
            ("https://a.com/?utm_a=1&", "https://a.com/"),
            ("https://a.com/?q=1&&utm_a=1", "https://a.com/?q=1&"),
        ]);
        unchanged(&[
            "https://a.com/?q=1&page=2",
            "https://a.com/utm_source=1",
            "https://a.com/?utm=1&gclidx=2&xfbclid=3",
            "https://a.com/?",
        ]);
    }

    #[test]
    fn site_only_parameters() {
        check(&[
            (
                "https://youtu.be/abc?si=XyZ&t=42",
                "https://youtu.be/abc?t=42",
            ),
            (
                "https://www.youtube.com/watch?v=1&t=42s&si=q",
                "https://www.youtube.com/watch?v=1&t=42s",
            ),
            (
                "https://open.spotify.com/track/1?si=abc",
                "https://open.spotify.com/track/1",
            ),
            (
                "https://x.com/u/status/1?s=20&t=ab-C_d",
                "https://x.com/u/status/1",
            ),
            (
                "HTTPS://Mobile.Twitter.COM:443/u?s=46",
                "HTTPS://Mobile.Twitter.COM:443/u",
            ),
        ]);
        unchanged(&[
            "https://www.youtube.com/watch?v=1&t=42",
            "https://youtube.com/results?s=x",
            "https://a.com/?si=1&s=2&t=3",
            "https://notx.com/?s=1",
            "https://x.com.evil.org/?s=1&t=2",
            "https://a.com@evil.org/?si=1",
            "https://youtu.be@evil.org/?si=1",
            "https://spotify.com/?si=1",
        ]);
    }

    #[test]
    fn text_around_links_is_left_byte_for_byte() {
        check(&[
            (
                "see https://a.com/?utm_a=1.\nया https://b.com/x?id=2&fbclid=3, ठीक?",
                "see https://a.com/.\nया https://b.com/x?id=2, ठीक?",
            ),
            (
                "(https://a.com/?gclid=1) [https://a.com/?gclid=1]. <https://a.com/?gclid=1>",
                "(https://a.com/) [https://a.com/]. <https://a.com/>",
            ),
            ("https://a.com/?utm_a=1?", "https://a.com/?"),
            ("\"https://a.com/?utm_a=1\"!!", "\"https://a.com/\"!!"),
            (
                "[x](https://a.com/?utm_a=1) done",
                "[x](https://a.com/) done",
            ),
            (
                "*https://a.com/?utm_a=1* ~https://a.com/?utm_a=1~",
                "*https://a.com/* ~https://a.com/~",
            ),
            ("_see https://a.com/?utm_a=1_", "_see https://a.com/_"),
            ("https://a.com/?fbclid=ab_", "https://a.com/"),
            ("देखो:https://a.com/?utm_a=1…", "देखो:https://a.com/…"),
            ("https://a.com/?utm_a=1🙂🙂", "https://a.com/🙂🙂"),
            (
                "https://a.com/café?q=né&utm_a=día&z=1",
                "https://a.com/café?q=né&z=1",
            ),
            (
                "a\r\n\thttps://a.com/?utm_a=1\r\nb  ",
                "a\r\n\thttps://a.com/\r\nb  ",
            ),
        ]);
    }

    #[test]
    fn text_glued_to_a_link_is_never_eaten() {
        unchanged(&[
            "https://youtu.be/abc?si=xyz看看",
            "https://a.com/?fbclid=abc,thanks",
            "(https://a.com/?fbclid=abc)thanks",
            "https://a.com/?utm_a=1,https://b.com/",
            "https://a.com/?utm_a=1。好",
        ]);
    }

    #[test]
    fn several_links_hosts_and_fragments() {
        check(&[
            (
                "https://a.com/?utm_a=1 http://b.com/?fbclid=2\nhttps://c.com/?k=1",
                "https://a.com/ http://b.com/\nhttps://c.com/?k=1",
            ),
            ("HtTp://A.COM/?utm_a=1", "HtTp://A.COM/"),
            (
                "https://bücher.example:8080/x?utm_a=1",
                "https://bücher.example:8080/x",
            ),
            (
                "https://xn--bcher-kva.example/?utm_a=1",
                "https://xn--bcher-kva.example/",
            ),
            ("http://[::1]:80/?utm_a=1", "http://[::1]:80/"),
            (
                "https://a.com/?utm_a=1#sec?fbclid=2&utm_b=3",
                "https://a.com/#sec?fbclid=2&utm_b=3",
            ),
            (
                "https://a.com/?a=1&amp;utm_a=2&amp;b=3",
                "https://a.com/?a=1&amp;b=3",
            ),
            (
                "https://a.com/?utm_a=1&amp;b=3&amp;fbclid=4",
                "https://a.com/?b=3",
            ),
        ]);
        unchanged(&[
            "",
            "https://",
            "https:// ",
            "https://?utm_a=1",
            "see https://.",
            "https://a.com/#x?utm_a=1",
            "ftp://a.com/?utm_a=1",
            "a.com/?utm_a=1",
            "www.a.com/?utm_a=1",
            "utm_source=1 & fbclid=2",
        ]);
    }

    #[test]
    fn long_input_is_quick() {
        let start = std::time::Instant::now();
        let many = "https://a.com/?q=1&utm_a=2 ".repeat(20_000);
        assert_eq!(clean(&many).unwrap(), "https://a.com/?q=1 ".repeat(20_000));
        unchanged(&[
            &"https://".repeat(100_000),
            &format!("https://a.com/?{}", "&".repeat(500_000)),
            &format!("https://a.com/{}", ".".repeat(500_000)),
            &"h".repeat(1_000_000),
            &"_ https://a.com/x_ ".repeat(20_000),
        ]);
        let params = format!("https://a.com/?{}z=1", "utm_a=1&".repeat(100_000));
        assert_eq!(clean(&params).unwrap(), "https://a.com/?z=1");
        // Generous: a quadratic pass would take minutes.
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }
}
