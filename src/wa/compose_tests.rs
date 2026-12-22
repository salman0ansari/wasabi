use super::*;
use crate::model::{ButtonAction, ComposedButton, ComposedSection, Kind};
use whatsapp_rust::serde_json;

const CHAT: &str = "15550100@s.whatsapp.net";

fn button(action: ComposedAction, label: &str, target: &str) -> ComposedButton {
    ComposedButton {
        action,
        label: label.into(),
        target: target.into(),
    }
}

fn template() -> Composed {
    Composed {
        kind: ComposeKind::Template,
        header: "Your order".into(),
        body: " It has shipped ".into(),
        footer: "Shop".into(),
        buttons: vec![
            button(ComposedAction::Reply, "Thanks", ""),
            button(ComposedAction::Link, "Track", "https://shop.example/t"),
            button(ComposedAction::Call, "Call us", "+1 (555) 010-0100"),
        ],
        list_label: String::new(),
        sections: Vec::new(),
    }
}

fn buttons() -> Composed {
    Composed {
        kind: ComposeKind::Buttons,
        header: String::new(),
        body: "Coming tonight?".into(),
        footer: String::new(),
        buttons: vec![
            button(ComposedAction::Reply, "Yes", ""),
            button(ComposedAction::Reply, "No", ""),
        ],
        list_label: String::new(),
        sections: Vec::new(),
    }
}

fn list() -> Composed {
    Composed {
        kind: ComposeKind::List,
        header: "Menu".into(),
        body: "What would you like?".into(),
        footer: "Until 9".into(),
        buttons: Vec::new(),
        list_label: "See dishes".into(),
        sections: vec![
            ComposedSection {
                title: "Mains".into(),
                rows: vec![("Dosa".into(), "With chutney".into())],
            },
            ComposedSection {
                title: "Drinks".into(),
                rows: vec![("Chai".into(), String::new())],
            },
        ],
    }
}

#[test]
fn good_drafts_pass() {
    for draft in [template(), buttons(), list()] {
        assert_eq!(check(&draft), Ok(()));
    }
}

#[test]
fn what_is_missing_is_said() {
    let says = |draft: Composed, what: &str| {
        let problem = check(&draft).expect_err(what);
        assert!(problem.contains(what), "{problem}");
        assert!(message(&draft).is_err());
    };
    let with = |mut d: Composed, f: fn(&mut Composed)| {
        f(&mut d);
        d
    };
    says(
        with(buttons(), |d| d.body = "  ".into()),
        "Write the message",
    );
    says(with(buttons(), |d| d.body = "a".repeat(1025)), "1024");
    says(with(buttons(), |d| d.footer = "a".repeat(61)), "footer");
    says(
        with(buttons(), |d| d.buttons.clear()),
        "at least one button",
    );
    says(with(buttons(), |d| d.buttons[1].label.clear()), "Button 2");
    says(
        with(buttons(), |d| d.buttons[1].label = "yes".into()),
        "different",
    );
    says(
        with(buttons(), |d| d.buttons[0].label = "a".repeat(21)),
        "20",
    );
    says(
        with(buttons(), |d| {
            d.buttons = vec![d.buttons[0].clone(); 4];
        }),
        "At most 3",
    );
    says(
        with(buttons(), |d| d.buttons[0].action = ComposedAction::Call),
        "quick replies",
    );
    for bad in [
        "",
        "shop.example",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "https://a b",
    ] {
        let mut d = template();
        d.buttons[1].target = bad.into();
        says(d, "https://");
    }
    for bad in ["", "12345", "call me", "+1234567890123456"] {
        let mut d = template();
        d.buttons[2].target = bad.into();
        says(d, "phone number");
    }
    says(
        with(template(), |d| {
            d.header.clear();
            d.footer.clear();
            d.buttons.clear();
        }),
        "header, a footer or a button",
    );
    says(with(list(), |d| d.list_label.clear()), "Name the button");
    says(with(list(), |d| d.sections.clear()), "at least one row");
    says(with(list(), |d| d.sections[1].title.clear()), "Section 2");
    says(with(list(), |d| d.sections[1].rows[0].0.clear()), "Row 2");
    says(
        with(list(), |d| d.sections[1].rows[0].0 = "dosa".into()),
        "different title",
    );
    says(
        with(list(), |d| d.sections[0].rows[0].1 = "a".repeat(73)),
        "72",
    );
    says(
        with(list(), |d| {
            d.sections[0].rows = (0..10).map(|i| (i.to_string(), String::new())).collect();
        }),
        "At most 10 rows",
    );
}

/// The params of each native-flow button, by name.
fn flow(m: &wa::Message) -> Vec<(String, Value)> {
    let im = m.interactive_message.as_option().expect("interactive");
    let Some(im::InteractiveMessage::NativeFlowMessage(flow)) = &im.interactive_message else {
        panic!("not a native flow");
    };
    assert_eq!(flow.message_version, Some(1));
    flow.buttons
        .iter()
        .map(|b| {
            let params = b.button_params_json.as_deref().unwrap();
            (
                b.name.clone().unwrap(),
                serde_json::from_str(params).unwrap(),
            )
        })
        .collect()
}

#[test]
fn drafts_encode_as_native_flows() {
    let m = message(&template()).unwrap();
    let sent = flow(&m);
    let names: Vec<_> = sent.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["quick_reply", "cta_url", "cta_call"]);
    assert_eq!(sent[0].1["id"], "button-1");
    assert_eq!(sent[1].1["url"], "https://shop.example/t");
    assert_eq!(sent[2].1["phone_number"], "+15550100100");
    assert!(m.template_message.is_unset());

    let m = message(&list()).unwrap();
    let sent = flow(&m);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "single_select");
    assert_eq!(sent[0].1["title"], "See dishes");
    assert_eq!(sent[0].1["sections"][1]["rows"][0]["id"], "row-2");
    assert!(m.list_message.is_unset());

    let m = message(&buttons()).unwrap();
    assert_eq!(flow(&m).len(), 2);
    assert!(m.buttons_message.is_unset());
}

#[test]
fn a_queued_draft_reads_back_and_waits_to_be_sent() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("wasabi.db")).unwrap();
    for (n, draft) in [template(), list(), buttons()].iter().enumerate() {
        queue(&mut store, CHAT, draft, &format!("ID{n}"), 100 + n as i64).unwrap();
    }
    let out = store.write(|w| w.outbox_pending()).unwrap();
    assert_eq!(out.len(), 3);
    for (m, draft) in out.iter().zip([template(), list(), buttons()]) {
        let raw = m.response.as_deref().expect("saved ready to send");
        let ready = super::super::stored_ready(raw).expect("sent as it is");
        assert_eq!(ready, message(&draft).unwrap());
        assert_eq!(m.body, draft.body.trim());

        let details = super::super::details::details(Kind::Text, Some(&m.body), Some(raw));
        let ui = details.interactive.expect("drawn like a received one");
        assert_eq!(
            ui.footer.as_deref(),
            Some(draft.footer.as_str()).filter(|f| !f.is_empty())
        );
        match draft.kind {
            ComposeKind::List => {
                assert_eq!(ui.header.as_deref(), Some("Menu"));
                let list = ui.list.unwrap();
                assert_eq!(list.label, "See dishes");
                assert_eq!(list.sections[0].rows[0].description, "With chutney");
                assert_eq!(list.sections[1].rows[0].title, "Chai");
            }
            _ => {
                assert_eq!(ui.buttons.len(), draft.buttons.len());
                assert!(matches!(ui.buttons[0].action, ButtonAction::Reply { .. }));
            }
        }
    }
}

#[test]
fn channels_status_and_bad_drafts_are_not_queued() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("wasabi.db")).unwrap();
    for chat in ["1@newsletter", "status@broadcast"] {
        assert!(queue(&mut store, chat, &buttons(), "A", 1).is_err());
    }
    let mut empty = buttons();
    empty.body.clear();
    assert!(queue(&mut store, CHAT, &empty, "B", 1).is_err());
    assert!(store.write(|w| w.outbox_pending()).unwrap().is_empty());
}
