//! Fuzzy matching for the palette, emoji and mentions, with nucleo (the
//! matcher Helix uses): "nwgrp" finds "New group", and closer, earlier
//! matches score higher.

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

pub(super) struct Fuzzy {
    matcher: Matcher,
    pattern: Pattern,
    buf: Vec<char>,
}

impl Fuzzy {
    /// Words in `query` must all match; no fzf syntax, so "!" or "^" are
    /// just characters.
    pub(super) fn new(query: &str) -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT),
            pattern: Pattern::new(
                query,
                CaseMatching::Ignore,
                Normalization::Smart,
                AtomKind::Fuzzy,
            ),
            buf: Vec::new(),
        }
    }

    /// How well `text` matches, higher is better; None if it doesn't.
    /// An empty query matches everything equally.
    pub(super) fn score(&mut self, text: &str) -> Option<u32> {
        self.pattern
            .score(Utf32Str::new(text, &mut self.buf), &mut self.matcher)
    }
}

#[cfg(test)]
mod tests {
    use super::Fuzzy;

    #[test]
    fn closer_matches_score_higher() {
        let mut f = Fuzzy::new("arch");
        let archived = f.score("Show archived chats").unwrap();
        let search = f.score("Search messages").unwrap();
        assert!(archived > search, "{archived} vs {search}");
        assert_eq!(f.score("Plugins"), None);
        assert!(Fuzzy::new("nwgrp").score("New group").is_some());
        assert!(Fuzzy::new("NEW").score("new group").is_some());
        assert_eq!(Fuzzy::new("").score("anything"), Some(0));
        assert!(Fuzzy::new("leave grp").score("Leave group").is_some());
    }
}
