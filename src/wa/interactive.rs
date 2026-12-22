//! Business messages (templates, buttons, lists, native flows): what to show
//! and what to send back. All of it is untrusted, so counts and lengths are
//! capped and anything malformed is dropped.
use wa::message::interactive_message as im;
use waproto::protobuf::MessageField;
use whatsapp_rust::serde_json::{self, Value, json};
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;

use crate::model::{Button, ButtonAction, Interactive, List, ListRow, ReplyPick, Section};

const MAX_BUTTONS: usize = 10;
const MAX_SECTIONS: usize = 10;
const MAX_ROWS: usize = 100;
const MAX_CARDS: usize = 10;
const LABEL: usize = 80;
const LINE: usize = 200;
const BODY: usize = 8 * 1024;
/// Ids and addresses are kept whole or not at all.
const ID: usize = 512;
const URL: usize = 2048;
const JSON: usize = 64 * 1024;

/// Which response message answers this one.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum Flavour {
    #[default]
    Template,
    Buttons,
    List,
    Flow,
}

#[derive(Default, Debug)]
pub(super) struct Business {
    /// The message's own text.
    pub body: Option<String>,
    pub ui: Interactive,
    flavour: Flavour,
}

/// The first `max` characters, or None for blank text.
fn cut(s: Option<&str>, max: usize) -> Option<String> {
    let s = s?.trim();
    (!s.is_empty()).then(|| s.chars().take(max).collect())
}

/// Text that has to survive unchanged.
fn whole(s: Option<&str>, max: usize) -> Option<String> {
    s.filter(|s| !s.is_empty() && s.len() <= max)
        .map(str::to_owned)
}

/// A business message's parts, from an unwrapped message.
pub(super) fn read(base: &wa::Message) -> Option<Business> {
    let mut out = Business::default();
    if let Some(m) = base.template_message.as_option() {
        template(m, &mut out);
    } else if let Some(m) = base
        .highly_structured_message
        .as_option()
        .and_then(|h| h.hydrated_hsm.as_option())
    {
        template(m, &mut out);
    } else if let Some(m) = base.buttons_message.as_option() {
        buttons(m, &mut out);
    } else if let Some(m) = base.list_message.as_option() {
        list(m, &mut out);
    } else {
        interactive(base.interactive_message.as_option()?, &mut out);
    }
    // A title with no text under it reads as the text.
    if out.body.is_none() || out.body == out.ui.header {
        out.body = out.body.take().or_else(|| out.ui.header.clone());
        out.ui.header = None;
    }
    (out.body.is_some() || !out.ui.is_empty() || header_media(base).is_some()).then_some(out)
}

fn template(m: &wa::message::TemplateMessage, out: &mut Business) {
    use wa::message::template_message::Format;
    let hydrated = m.hydrated_template.as_option().or(match &m.format {
        Some(Format::HydratedFourRowTemplate(t)) => Some(t.as_ref()),
        _ => None,
    });
    if let Some(t) = hydrated {
        return hydrated_template(t, out);
    }
    match &m.format {
        Some(Format::InteractiveMessageTemplate(t)) => interactive(t, out),
        // Unfilled templates carry their text only if someone hydrated it.
        Some(Format::FourRowTemplate(t)) => {
            let inner = t
                .content
                .as_option()
                .and_then(|c| c.hydrated_hsm.as_option())
                .and_then(|h| h.hydrated_template.as_option());
            if let Some(inner) = inner {
                hydrated_template(inner, out);
            }
        }
        _ => {}
    }
}

fn hydrated_template(
    t: &wa::message::template_message::HydratedFourRowTemplate,
    out: &mut Business,
) {
    use wa::hydrated_template_button::HydratedButton as B;
    use wa::message::template_message::hydrated_four_row_template::Title;
    out.flavour = Flavour::Template;
    if let Some(Title::HydratedTitleText(s)) = &t.title {
        out.ui.header = cut(Some(s), LINE);
    }
    out.body = cut(t.hydrated_content_text.as_deref(), BODY);
    out.ui.footer = cut(t.hydrated_footer_text.as_deref(), LINE);
    for (at, b) in t.hydrated_buttons.iter().take(MAX_BUTTONS).enumerate() {
        let (label, action) = match &b.hydrated_button {
            Some(B::QuickReplyButton(q)) => (
                q.display_text.as_deref(),
                whole(q.id.as_deref(), ID).map(|id| ButtonAction::Reply {
                    id,
                    index: b.index.unwrap_or(at as u32),
                }),
            ),
            Some(B::UrlButton(u)) => (
                u.display_text.as_deref(),
                whole(u.url.as_deref(), URL).map(ButtonAction::Url),
            ),
            Some(B::CallButton(c)) => (
                c.display_text.as_deref(),
                whole(c.phone_number.as_deref(), LABEL).map(ButtonAction::Call),
            ),
            _ => continue,
        };
        push(out, label, action.unwrap_or(ButtonAction::Other));
    }
}

fn push(out: &mut Business, label: Option<&str>, action: ButtonAction) {
    if out.ui.buttons.len() < MAX_BUTTONS
        && let Some(label) = cut(label, LABEL)
    {
        out.ui.buttons.push(Button { label, action });
    }
}

fn buttons(m: &wa::message::ButtonsMessage, out: &mut Business) {
    use wa::message::buttons_message::Header;
    if let Some(Header::Text(s)) = &m.header {
        out.ui.header = cut(Some(s), LINE);
    }
    out.body = cut(m.content_text.as_deref(), BODY);
    out.ui.footer = cut(m.footer_text.as_deref(), LINE);
    for (at, b) in m.buttons.iter().take(MAX_BUTTONS).enumerate() {
        let label = b
            .button_text
            .as_option()
            .and_then(|t| t.display_text.as_deref());
        match b.native_flow_info.as_option() {
            Some(flow) => native(
                flow.name.as_deref(),
                flow.params_json.as_deref(),
                label,
                at,
                out,
            ),
            None => {
                let action = whole(b.button_id.as_deref(), ID)
                    .map(|id| ButtonAction::Reply {
                        id,
                        index: at as u32,
                    })
                    .unwrap_or(ButtonAction::Other);
                push(out, label, action);
            }
        }
    }
    // Set last: native flows above don't change how it's answered.
    out.flavour = Flavour::Buttons;
}

fn list(m: &wa::message::ListMessage, out: &mut Business) {
    out.flavour = Flavour::List;
    out.ui.header = cut(m.title.as_deref(), LINE);
    out.body = cut(m.description.as_deref(), BODY);
    out.ui.footer = cut(m.footer_text.as_deref(), LINE);
    let sections = capped(m.sections.iter().map(|s| {
        let rows = s.rows.iter().filter_map(|r| {
            row(
                r.row_id.as_deref(),
                r.title.as_deref(),
                r.description.as_deref(),
            )
        });
        (cut(s.title.as_deref(), LABEL), rows)
    }));
    if !sections.is_empty() {
        out.ui.list = Some(List {
            label: cut(m.button_text.as_deref(), LABEL).unwrap_or_else(|| "See options".into()),
            sections,
        });
    }
}

fn row(id: Option<&str>, title: Option<&str>, description: Option<&str>) -> Option<ListRow> {
    Some(ListRow {
        id: whole(id, ID)?,
        title: cut(title, LABEL)?,
        description: cut(description, LINE).unwrap_or_default(),
    })
}

/// At most `MAX_SECTIONS` sections and `MAX_ROWS` rows in all; empty ones go.
fn capped<R: Iterator<Item = ListRow>>(
    sections: impl Iterator<Item = (Option<String>, R)>,
) -> Vec<Section> {
    let mut left = MAX_ROWS;
    let mut out = Vec::new();
    for (title, rows) in sections.take(MAX_SECTIONS) {
        let rows: Vec<_> = rows.take(left).collect();
        left -= rows.len();
        if !rows.is_empty() {
            out.push(Section {
                title: title.unwrap_or_default(),
                rows,
            });
        }
    }
    out
}

fn interactive(m: &wa::message::InteractiveMessage, out: &mut Business) {
    out.flavour = Flavour::Flow;
    let header = m.header.as_option();
    out.ui.header = cut(header.and_then(|h| h.title.as_deref()), LINE);
    out.body = cut(m.body.as_option().and_then(|b| b.text.as_deref()), BODY);
    out.ui.footer = cut(m.footer.as_option().and_then(|f| f.text.as_deref()), LINE);
    match &m.interactive_message {
        Some(im::InteractiveMessage::NativeFlowMessage(flow)) => {
            for (at, b) in flow.buttons.iter().take(MAX_BUTTONS).enumerate() {
                native(
                    b.name.as_deref(),
                    b.button_params_json.as_deref(),
                    None,
                    at,
                    out,
                );
            }
        }
        Some(im::InteractiveMessage::CarouselMessage(c)) => carousel(c, out),
        _ => {}
    }
}

/// Cards as plain text. Their links still work; their reply buttons would
/// need the card's number, so they're left out.
fn carousel(c: &im::CarouselMessage, out: &mut Business) {
    let mut text: Vec<String> = out.body.take().into_iter().collect();
    for card in c.cards.iter().take(MAX_CARDS) {
        let mut inner = Business::default();
        // A card holding cards would recurse for ever.
        if !matches!(
            card.interactive_message,
            Some(im::InteractiveMessage::CarouselMessage(_))
        ) {
            interactive(card, &mut inner);
        }
        let parts: Vec<_> = [inner.ui.header, inner.body]
            .into_iter()
            .flatten()
            .collect();
        if !parts.is_empty() {
            text.push(parts.join("\n"));
        }
        for b in inner.ui.buttons {
            if !matches!(b.action, ButtonAction::Reply { .. }) {
                push(out, Some(&b.label), b.action);
            }
        }
    }
    out.body = cut(Some(&text.join("\n\n")), BODY);
}

/// One native flow button: a name and its parameters as JSON. Bad JSON
/// means no button.
fn native(
    name: Option<&str>,
    params: Option<&str>,
    label: Option<&str>,
    at: usize,
    out: &mut Business,
) {
    let name = name.unwrap_or_default();
    let Some(params) = params
        .filter(|p| p.len() <= JSON)
        .and_then(|p| serde_json::from_str::<Value>(p).ok())
        .filter(Value::is_object)
    else {
        return;
    };
    let get = |key: &str| params.get(key).and_then(Value::as_str);
    let label = get("display_text").or(label);
    let (fallback, action) = match name {
        "single_select" => {
            if out.ui.list.is_none() {
                out.ui.list = flow_list(&params, label);
            }
            return;
        }
        "quick_reply" => (
            None,
            whole(get("id"), ID).map(|id| ButtonAction::Reply {
                id,
                index: at as u32,
            }),
        ),
        "cta_url" => (
            Some("Open link"),
            whole(get("url"), URL).map(ButtonAction::Url),
        ),
        "cta_call" => (
            Some("Call"),
            whole(get("phone_number"), LABEL).map(ButtonAction::Call),
        ),
        "cta_copy" => (
            Some("Copy code"),
            whole(get("copy_code"), ID).map(ButtonAction::Copy),
        ),
        _ => (Some("Open on your phone"), None),
    };
    push(
        out,
        label.or(fallback),
        action.unwrap_or(ButtonAction::Other),
    );
}

fn flow_list(params: &Value, label: Option<&str>) -> Option<List> {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    let items = |v: &Value, key: &str| v.get(key).and_then(Value::as_array).cloned();
    let sections = items(params, "sections")?;
    let sections = capped(sections.iter().map(|s| {
        let rows = items(s, "rows").unwrap_or_default();
        let rows = rows.into_iter().filter_map(move |r| {
            row(
                text(&r, "id").as_deref(),
                text(&r, "title").as_deref(),
                text(&r, "description").as_deref(),
            )
        });
        (cut(text(s, "title").as_deref(), LABEL), rows)
    }));
    let title = params.get("title").and_then(Value::as_str);
    (!sections.is_empty()).then(|| List {
        label: cut(title.or(label), LABEL).unwrap_or_else(|| "See options".into()),
        sections,
    })
}

/// The chosen text of an answer to a business message.
pub(super) fn reply_text(base: &wa::Message) -> Option<String> {
    use wa::message::buttons_response_message::Response;
    let template = base.template_button_reply_message.as_option();
    let buttons = base.buttons_response_message.as_option();
    let list = base.list_response_message.as_option();
    let flow = base.interactive_response_message.as_option();
    cut(
        template.and_then(|r| r.selected_display_text.as_deref()),
        BODY,
    )
    .or_else(|| match &buttons?.response {
        Some(Response::SelectedDisplayText(s)) => cut(Some(s), BODY),
        _ => None,
    })
    .or_else(|| cut(list.and_then(|r| r.title.as_deref()), BODY))
    .or_else(|| {
        cut(
            flow.and_then(|r| r.body.as_option())
                .and_then(|b| b.text.as_deref()),
            BODY,
        )
    })
}

pub(super) fn is_response(m: &wa::Message) -> bool {
    m.template_button_reply_message.is_set()
        || m.buttons_response_message.is_set()
        || m.list_response_message.is_set()
        || m.interactive_response_message.is_set()
}

/// A picture, video or file heading a business message, as a message of its
/// own, so it loads like any other.
pub(super) fn header_media(base: &wa::Message) -> Option<wa::Message> {
    use wa::message::buttons_message::Header as BH;
    use wa::message::interactive_message::header::Media as IM;
    use wa::message::template_message::Format;
    use wa::message::template_message::hydrated_four_row_template::Title as HT;

    let mut out = wa::Message::default();
    let flow_header = |m: &wa::message::InteractiveMessage, out: &mut wa::Message| match m
        .header
        .as_option()
        .and_then(|h| h.media.as_ref())
    {
        Some(IM::ImageMessage(p)) => out.image_message = MessageField::some((**p).clone()),
        Some(IM::VideoMessage(v)) => out.video_message = MessageField::some((**v).clone()),
        Some(IM::DocumentMessage(d)) => out.document_message = MessageField::some((**d).clone()),
        _ => {}
    };
    if let Some(m) = base.template_message.as_option() {
        let hydrated = m.hydrated_template.as_option().or(match &m.format {
            Some(Format::HydratedFourRowTemplate(t)) => Some(t.as_ref()),
            _ => None,
        });
        match (hydrated.and_then(|t| t.title.as_ref()), &m.format) {
            (Some(HT::ImageMessage(p)), _) => out.image_message = MessageField::some((**p).clone()),
            (Some(HT::VideoMessage(v)), _) => out.video_message = MessageField::some((**v).clone()),
            (Some(HT::DocumentMessage(d)), _) => {
                out.document_message = MessageField::some((**d).clone())
            }
            (None, Some(Format::InteractiveMessageTemplate(t))) => flow_header(t, &mut out),
            _ => {}
        }
    } else if let Some(m) = base.buttons_message.as_option() {
        match &m.header {
            Some(BH::ImageMessage(p)) => out.image_message = MessageField::some((**p).clone()),
            Some(BH::VideoMessage(v)) => out.video_message = MessageField::some((**v).clone()),
            Some(BH::DocumentMessage(d)) => {
                out.document_message = MessageField::some((**d).clone())
            }
            _ => {}
        }
    } else if let Some(m) = base.interactive_message.as_option() {
        flow_header(m, &mut out);
    }
    // View-once media is never lifted out to be downloaded.
    let once = out.image_message.as_option().and_then(|p| p.view_once) == Some(true)
        || out.video_message.as_option().and_then(|v| v.view_once) == Some(true);
    let found =
        out.image_message.is_set() || out.video_message.is_set() || out.document_message.is_set();
    (!once && found).then_some(out)
}

/// The label and response message for what was picked, without its quote.
/// None if the original offers no such choice.
pub(super) fn response(original: &wa::Message, pick: ReplyPick) -> Option<(String, wa::Message)> {
    if super::is_once(original) {
        return None;
    }
    let business = read(original.get_base_message())?;
    let (label, id, index, description) = match pick {
        ReplyPick::Button(at) => {
            let button = business.ui.buttons.get(at)?;
            let ButtonAction::Reply { id, index } = &button.action else {
                return None;
            };
            (button.label.clone(), id.clone(), *index, None)
        }
        ReplyPick::Row { section, row } => {
            let row = business
                .ui
                .list
                .as_ref()?
                .sections
                .get(section)?
                .rows
                .get(row)?;
            let description = Some(row.description.clone()).filter(|d| !d.is_empty());
            (row.title.clone(), row.id.clone(), 0, description)
        }
    };
    let row_picked = matches!(pick, ReplyPick::Row { .. });
    let mut out = wa::Message::default();
    match business.flavour {
        Flavour::List if row_picked => {
            use wa::message::list_response_message as lr;
            let mut reply = wa::message::ListResponseMessage::default();
            reply.title = Some(label.clone());
            reply.description = description;
            reply.list_type = Some(lr::ListType::SingleSelect);
            let mut chosen = lr::SingleSelectReply::default();
            chosen.selected_row_id = Some(id);
            reply.single_select_reply = MessageField::some(chosen);
            out.list_response_message = MessageField::some(reply);
        }
        Flavour::Buttons if !row_picked => {
            use wa::message::buttons_response_message as br;
            let mut reply = wa::message::ButtonsResponseMessage::default();
            reply.selected_button_id = Some(id);
            reply.response = Some(br::Response::SelectedDisplayText(label.clone()));
            reply.r#type = Some(br::Type::DisplayText);
            out.buttons_response_message = MessageField::some(reply);
        }
        Flavour::Template if !row_picked => {
            let mut reply = wa::message::TemplateButtonReplyMessage::default();
            reply.selected_id = Some(id);
            reply.selected_display_text = Some(label.clone());
            reply.selected_index = Some(index);
            out.template_button_reply_message = MessageField::some(reply);
        }
        _ => {
            use wa::message::interactive_response_message as ir;
            let mut body = ir::Body::default();
            body.text = Some(label.clone());
            let mut flow = ir::NativeFlowResponseMessage::default();
            flow.name = Some(
                if row_picked {
                    "single_select"
                } else {
                    "quick_reply"
                }
                .into(),
            );
            flow.params_json = Some(json!({ "id": id }).to_string());
            flow.version = Some(1);
            let mut reply = wa::message::InteractiveResponseMessage::default();
            reply.body = MessageField::some(body);
            reply.interactive_response_message = Some(
                ir::InteractiveResponseMessage::NativeFlowResponseMessage(Box::new(flow)),
            );
            out.interactive_response_message = MessageField::some(reply);
        }
    }
    Some((label, out))
}

#[cfg(test)]
#[path = "interactive_tests.rs"]
mod tests;
