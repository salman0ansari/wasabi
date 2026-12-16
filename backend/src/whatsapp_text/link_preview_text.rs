//! Shared, purely lexical presentation rules. This is an intentionally
//! narrow HTTPS subset, not a URL parser, resolver, or trust check.
pub(crate) const HOST_LIMIT: usize = 253;
pub(crate) const TITLE_LIMIT: usize = 160;
pub(crate) const SUMMARY_LIMIT: usize = 320;

pub(crate) fn host_valid(host: &str) -> bool {
    let Some((_, suffix)) = host.rsplit_once('.') else {
        return false;
    };
    if host.len() > HOST_LIMIT
        || !(2..=63).contains(&suffix.len())
        || !suffix.bytes().all(|b| b.is_ascii_lowercase())
        || matches!(
            suffix,
            "arpa" | "local" | "localhost" | "internal" | "invalid" | "onion" | "test" | "example"
        )
        || matches!(host, "wa.me" | "whatsapp.com" | "whatsapp.net")
        || host.ends_with(".whatsapp.com")
        || host.ends_with(".whatsapp.net")
    {
        return false;
    }
    host.split('.').all(|label| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.starts_with("xn--")
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

pub(crate) fn https_host(token: &str) -> Option<&str> {
    if token.len() > 2048
        || !token.bytes().all(|b| {
            b.is_ascii_graphic()
                && !matches!(b, b'\\' | b'"' | b'\'' | b'<' | b'>' | b'\x60' | b'|')
        })
    {
        return None;
    }
    // No credentials, ports, IP literals, IDNA, private pseudo-domains
    // or user-controlled scheme in the value that leaves this parser.
    let host = token
        .strip_prefix("https://")?
        .split(['/', '?', '#'])
        .next()?;
    host_valid(host).then_some(host)
}

pub(crate) fn phrase_valid(text: &str, limit: usize) -> bool {
    (1..=limit).contains(&text.len())
        && text.trim() == text
        && !text.to_ascii_lowercase().contains("www.")
        && !text.chars().any(|ch| {
            ch.is_control()
                || matches!(ch,
                ':' | '/' | '\\' | '@' | '<' | '>' | '%' |
                '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' |
                '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
}

pub(crate) fn body_has_host(body: &str, host: &str) -> bool {
    body.split_ascii_whitespace()
        .any(|token| https_host(token) == Some(host))
}
