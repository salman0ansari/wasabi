//! One-way compatibility check for typed, synthetic display fixtures. This
//! library has no client, wire decoding, persistence, or I/O interface.

#![forbid(unsafe_code)]

use waproto::whatsapp::{MessageText as UpstreamText, message::ContactMessage};

/// UTF-8 byte limit for a single message text fixture.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;
/// UTF-8 byte limit for a single supplied contact label, before trimming.
pub const MAX_NAME_BYTES: usize = 256;

/// Owned display text with no service identifiers or metadata.
#[derive(Debug, PartialEq, Eq)]
pub struct MessageText {
    pub text: String,
}

/// Owned display label, not a contact identity or an address-book record.
#[derive(Debug, PartialEq, Eq)]
pub struct ContactName {
    pub display_name: String,
}

/// These errors do not carry input text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionError {
    Missing,
    Blank,
    TooLong,
    NonPrinting,
}

/// Copy a text-only fixture. Preserve nonblank text, including tabs and LF.
/// Do not take mentions, commands, metadata, or complete message envelopes.
///
/// Full messages (including mixed-kind or wrapped payloads) are deliberately
/// outside this API:
///
/// ```compile_fail
/// let envelope = waproto::whatsapp::Message::default();
/// let _ = wasabi_upstream_contract::project_message(&envelope);
/// ```
pub fn project_message(value: &UpstreamText) -> Result<MessageText, ProjectionError> {
    let text = checked(value.text.as_deref(), MAX_MESSAGE_BYTES, true)?;
    Ok(MessageText { text: text.into() })
}

/// Trim a single-line display label. The vCard and remaining contact
/// metadata are not inspected, used as a fallback, or copied out.
pub fn project_contact(value: &ContactMessage) -> Result<ContactName, ProjectionError> {
    let name = checked(value.display_name.as_deref(), MAX_NAME_BYTES, false)?;
    Ok(ContactName {
        display_name: name.trim().into(),
    })
}

fn checked(value: Option<&str>, limit: usize, allow_layout: bool) -> Result<&str, ProjectionError> {
    let text = value.ok_or(ProjectionError::Missing)?;
    if text.len() > limit {
        return Err(ProjectionError::TooLong);
    }
    if text.chars().any(|ch| {
        (ch.is_control() && !(allow_layout && matches!(ch, '\t' | '\n')))
            || matches!(
                ch,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
            || (!allow_layout && matches!(ch, '\u{2028}' | '\u{2029}'))
    }) {
        return Err(ProjectionError::NonPrinting);
    }
    if text.trim().is_empty() {
        return Err(ProjectionError::Blank);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use waproto::proto;

    #[test]
    fn text_survives_with_original_spacing_unicode_and_newlines() {
        let projected = {
            let input = proto!(UpstreamText {
                text: " café 🎉\nनमस्ते\tعربي 👩‍💻 ",
                mentioned_jid: vec!["synthetic-unused-tag".to_owned()],
            });
            project_message(&input).unwrap()
        };
        assert_eq!(projected.text, " café 🎉\nनमस्ते\tعربي 👩‍💻 ");
    }

    #[test]
    fn text_missing_blank_and_unsafe_controls_have_distinct_errors() {
        assert_eq!(
            project_message(&UpstreamText::default()),
            Err(ProjectionError::Missing)
        );
        let blank = proto!(UpstreamText {
            text: "\t\n\u{2003}"
        });
        assert_eq!(project_message(&blank), Err(ProjectionError::Blank));
        for text in ["NUL\0", "Delete\u{007f}", "Bidi override\u{202e}"] {
            let fixture = proto!(UpstreamText { text: text });
            assert_eq!(project_message(&fixture), Err(ProjectionError::NonPrinting));
        }
    }

    #[test]
    fn message_limit_is_checked_in_utf8_bytes() {
        let at_limit = "é".repeat(MAX_MESSAGE_BYTES / 2);
        let longer = format!("{at_limit}x");
        let ok = proto!(UpstreamText {
            text: at_limit.as_str()
        });
        let rejected = proto!(UpstreamText {
            text: longer.as_str()
        });
        assert_eq!(project_message(&ok).unwrap().text.len(), MAX_MESSAGE_BYTES);
        assert_eq!(project_message(&rejected), Err(ProjectionError::TooLong));
    }

    #[test]
    fn contact_uses_only_the_trimmed_display_name() {
        let input = proto!(ContactMessage {
            display_name: "  Zoë राव  ",
            vcard: "unused synthetic value",
        });
        assert_eq!(project_contact(&input).unwrap().display_name, "Zoë राव");
        let no_name = proto!(ContactMessage {
            vcard: "unused synthetic value"
        });
        assert_eq!(project_contact(&no_name), Err(ProjectionError::Missing));
    }

    #[test]
    fn contact_labels_are_nonblank_and_single_line_within_the_input_limit() {
        let blank = proto!(ContactMessage {
            display_name: " \u{3000} "
        });
        assert_eq!(project_contact(&blank), Err(ProjectionError::Blank));
        for name in ["Name\nMore", "Name\u{2029}More", "Name\u{2067}More"] {
            let fixture = proto!(ContactMessage { display_name: name });
            assert_eq!(project_contact(&fixture), Err(ProjectionError::NonPrinting));
        }
        let at_limit = "é".repeat(MAX_NAME_BYTES / 2);
        let ok = proto!(ContactMessage {
            display_name: at_limit.as_str()
        });
        assert_eq!(
            project_contact(&ok).unwrap().display_name.len(),
            MAX_NAME_BYTES
        );
        let longer = format!(" {at_limit}");
        let rejected = proto!(ContactMessage {
            display_name: longer.as_str()
        });
        assert_eq!(project_contact(&rejected), Err(ProjectionError::TooLong));
    }
}
