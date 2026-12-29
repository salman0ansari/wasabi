//! Business messages written in wasabi: what's still missing, and the message
//! that goes out.
//!
//! All three kinds are sent as an interactive message with native-flow
//! buttons. It's the one form whatsapp-rust adds the `<biz>` stanza node for;
//! it adds none for `templateMessage`, `buttonsMessage` or `listMessage`.
use wa::message::interactive_message as im;
use waproto::protobuf::MessageField;
use whatsapp_rust::serde_json::{Value, json};
use whatsapp_rust::waproto::whatsapp as wa;

use crate::model::{ComposeKind, Composed, ComposedAction, Kind};
use crate::store::Store;

pub const MAX_BUTTONS: usize = 3;
pub const MAX_ROWS: usize = 10;

/// WhatsApp's limits, in characters, as its Business Platform documents them.
const BODY: usize = 1024;
const HEADER: usize = 60;
const FOOTER: usize = 60;
const BUTTON: usize = 20;
const SECTION: usize = 24;
const ROW: usize = 24;
const DESCRIPTION: usize = 72;
const LINK: usize = 2000;

fn fits(text: &str, max: usize, what: &str) -> Result<(), String> {
    if text.trim().chars().count() > max {
        return Err(format!("{what} can be at most {max} characters."));
    }
    Ok(())
}

fn needed(text: &str, max: usize, what: &str, missing: String) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err(missing);
    }
    fits(text, max, what)
}

/// A web address, http or https only.
fn link(typed: &str) -> Option<String> {
    let typed = typed.trim();
    let url = url::Url::parse(typed).ok()?;
    (typed.len() <= LINK
        && !typed.contains(char::is_whitespace)
        && matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some())
    .then(|| typed.to_owned())
}

/// A phone number as digits, with its `+` if typed.
fn phone(typed: &str) -> Option<String> {
    let number: String = typed
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '(' | ')'))
        .collect();
    let digits = number.strip_prefix('+').unwrap_or(&number);
    ((7..=15).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()))
        .then_some(number)
}

/// The first thing wrong with the draft, in words for the person writing it.
pub fn check(draft: &Composed) -> Result<(), String> {
    needed(
        &draft.body,
        BODY,
        "The message",
        "Write the message.".into(),
    )?;
    fits(&draft.footer, FOOTER, "The footer")?;
    match draft.kind {
        ComposeKind::Template => {
            fits(&draft.header, HEADER, "The header")?;
            // With none of these it would be an ordinary message.
            if draft.header.trim().is_empty()
                && draft.footer.trim().is_empty()
                && draft.buttons.is_empty()
            {
                return Err("Add a header, a footer or a button.".into());
            }
            check_buttons(draft)
        }
        ComposeKind::Buttons => {
            if draft.buttons.is_empty() {
                return Err("Add at least one button.".into());
            }
            if draft
                .buttons
                .iter()
                .any(|b| b.action != ComposedAction::Reply)
            {
                return Err("These buttons can only be quick replies.".into());
            }
            check_buttons(draft)
        }
        ComposeKind::List => check_list(draft),
    }
}

fn check_buttons(draft: &Composed) -> Result<(), String> {
    if draft.buttons.len() > MAX_BUTTONS {
        return Err(format!("At most {MAX_BUTTONS} buttons."));
    }
    let mut seen = std::collections::HashSet::new();
    for (at, b) in draft.buttons.iter().enumerate() {
        let n = at + 1;
        needed(
            &b.label,
            BUTTON,
            &format!("Button {n}'s text"),
            format!("Button {n} needs text."),
        )?;
        if !seen.insert(b.label.trim().to_lowercase()) {
            return Err("Each button needs different text.".into());
        }
        match b.action {
            ComposedAction::Link if link(&b.target).is_none() => {
                return Err(format!(
                    "Button {n} needs a link starting with https:// or http://."
                ));
            }
            ComposedAction::Call if phone(&b.target).is_none() => {
                return Err(format!(
                    "Button {n} needs a phone number, with the country code."
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn check_list(draft: &Composed) -> Result<(), String> {
    fits(&draft.header, HEADER, "The title")?;
    needed(
        &draft.list_label,
        BUTTON,
        "The list button's text",
        "Name the button that opens the list.".into(),
    )?;
    let rows: usize = draft.sections.iter().map(|s| s.rows.len()).sum();
    if rows == 0 {
        return Err("Add at least one row.".into());
    }
    if rows > MAX_ROWS {
        return Err(format!("At most {MAX_ROWS} rows."));
    }
    let mut seen = std::collections::HashSet::new();
    let mut n = 0;
    for (at, section) in draft.sections.iter().enumerate() {
        let s = at + 1;
        if section.rows.is_empty() {
            return Err(format!("Section {s} needs a row."));
        }
        // Several sections are told apart by their titles.
        if draft.sections.len() > 1 && section.title.trim().is_empty() {
            return Err(format!("Section {s} needs a title."));
        }
        fits(&section.title, SECTION, &format!("Section {s}'s title"))?;
        for (title, description) in &section.rows {
            n += 1;
            needed(
                title,
                ROW,
                &format!("Row {n}'s title"),
                format!("Row {n} needs a title."),
            )?;
            if !seen.insert(title.trim().to_lowercase()) {
                return Err("Each row needs a different title.".into());
            }
            fits(description, DESCRIPTION, &format!("Row {n}'s description"))?;
        }
    }
    Ok(())
}

fn flow_button(name: &str, params: Value) -> im::native_flow_message::NativeFlowButton {
    let mut b = im::native_flow_message::NativeFlowButton::default();
    b.name = Some(name.into());
    b.button_params_json = Some(params.to_string());
    b
}

/// The buttons as native-flow ones. Ids are numbered here, so they can't
/// repeat.
fn flow_buttons(draft: &Composed) -> Vec<im::native_flow_message::NativeFlowButton> {
    if draft.kind == ComposeKind::List {
        let mut n = 0;
        let sections: Vec<Value> = draft
            .sections
            .iter()
            .map(|s| {
                let rows: Vec<Value> = s
                    .rows
                    .iter()
                    .map(|(title, description)| {
                        n += 1;
                        json!({
                            "id": format!("row-{n}"),
                            "title": title.trim(),
                            "description": description.trim(),
                        })
                    })
                    .collect();
                json!({ "title": s.title.trim(), "rows": rows })
            })
            .collect();
        let params = json!({ "title": draft.list_label.trim(), "sections": sections });
        return vec![flow_button("single_select", params)];
    }
    draft
        .buttons
        .iter()
        .enumerate()
        .map(|(at, b)| {
            let label = b.label.trim();
            match b.action {
                ComposedAction::Reply => flow_button(
                    "quick_reply",
                    json!({ "display_text": label, "id": format!("button-{}", at + 1) }),
                ),
                ComposedAction::Link => {
                    let url = link(&b.target).unwrap_or_default();
                    flow_button(
                        "cta_url",
                        json!({ "display_text": label, "url": url, "merchant_url": url }),
                    )
                }
                ComposedAction::Call => flow_button(
                    "cta_call",
                    json!({
                        "display_text": label,
                        "phone_number": phone(&b.target).unwrap_or_default(),
                    }),
                ),
            }
        })
        .collect()
}

/// The message to send, once the draft passes [`check`].
fn message(draft: &Composed) -> Result<wa::Message, String> {
    check(draft)?;
    let text = |s: &str| Some(s.trim().to_owned()).filter(|s| !s.is_empty());
    let mut out = wa::message::InteractiveMessage::default();
    if draft.kind != ComposeKind::Buttons
        && let Some(title) = text(&draft.header)
    {
        let mut header = im::Header::default();
        header.title = Some(title);
        header.has_media_attachment = Some(false);
        out.header = MessageField::some(header);
    }
    let mut body = im::Body::default();
    body.text = text(&draft.body);
    out.body = MessageField::some(body);
    if let Some(note) = text(&draft.footer) {
        let mut footer = im::Footer::default();
        footer.text = Some(note);
        out.footer = MessageField::some(footer);
    }
    let mut flow = im::NativeFlowMessage::default();
    flow.buttons = flow_buttons(draft);
    flow.message_version = Some(1);
    out.interactive_message = Some(im::InteractiveMessage::NativeFlowMessage(Box::new(flow)));
    let mut message = wa::Message::default();
    message.interactive_message = MessageField::some(out);
    Ok(message)
}

/// Put the draft in the outbox for `chat`, or say why not.
pub(super) fn queue(
    store: &mut Store,
    chat: &str,
    draft: &Composed,
    id: &str,
    now: i64,
) -> Result<(), String> {
    if chat.ends_with("@newsletter") || chat == crate::store::STATUS {
        return Err("This kind of message can only go to a chat or group.".into());
    }
    let message = message(draft)?;
    let bytes = waproto::protobuf::Message::encode_to_vec(&message);
    store
        .write(|w| w.queue_composed(chat, id, Kind::Text, draft.body.trim(), now, &bytes))
        .map_err(|e| {
            log::warn!("could not queue a composed message: {e:#}");
            "Couldn't save the message. Try again.".to_owned()
        })
}

#[cfg(test)]
#[path = "compose_tests.rs"]
mod tests;
