use super::*;
use waproto::protobuf::Message as _;

fn flow_button(name: &str, params: &str) -> im::native_flow_message::NativeFlowButton {
    let mut b = im::native_flow_message::NativeFlowButton::default();
    b.name = Some(name.into());
    b.button_params_json = Some(params.into());
    b
}

fn flow_message(
    body: &str,
    buttons: Vec<im::native_flow_message::NativeFlowButton>,
) -> wa::message::InteractiveMessage {
    let mut m = wa::message::InteractiveMessage::default();
    let mut b = im::Body::default();
    b.text = Some(body.into());
    m.body = MessageField::some(b);
    let mut flow = im::NativeFlowMessage::default();
    flow.buttons = buttons;
    m.interactive_message = Some(im::InteractiveMessage::NativeFlowMessage(Box::new(flow)));
    m
}

fn flow(buttons: Vec<im::native_flow_message::NativeFlowButton>) -> wa::Message {
    let mut m = wa::Message::default();
    m.interactive_message = MessageField::some(flow_message("Pick", buttons));
    m
}

fn hydrated() -> wa::message::template_message::HydratedFourRowTemplate {
    use wa::hydrated_template_button as hb;
    use wa::hydrated_template_button::HydratedButton as B;
    let mut t = wa::message::template_message::HydratedFourRowTemplate::default();
    t.title = Some(
        wa::message::template_message::hydrated_four_row_template::Title::HydratedTitleText(
            "Your order".into(),
        ),
    );
    t.hydrated_content_text = Some("It has shipped".into());
    t.hydrated_footer_text = Some("Shop Ltd".into());
    let button = |index, kind| {
        let mut b = wa::HydratedTemplateButton::default();
        b.index = Some(index);
        b.hydrated_button = Some(kind);
        b
    };
    let mut reply = hb::HydratedQuickReplyButton::default();
    reply.display_text = Some("Thanks".into());
    reply.id = Some("thanks".into());
    let mut url = hb::HydratedURLButton::default();
    url.display_text = Some("Track".into());
    url.url = Some("https://shop.example/track".into());
    let mut call = hb::HydratedCallButton::default();
    call.display_text = Some("Call us".into());
    call.phone_number = Some("+15550100".into());
    t.hydrated_buttons = vec![
        button(0, B::UrlButton(Box::new(url))),
        button(1, B::CallButton(Box::new(call))),
        button(2, B::QuickReplyButton(Box::new(reply))),
    ];
    t
}

fn template_message() -> wa::Message {
    let mut template = wa::message::TemplateMessage::default();
    template.hydrated_template = MessageField::some(hydrated());
    let mut m = wa::Message::default();
    m.template_message = MessageField::some(template);
    m
}

fn list_message(sections: usize, rows: usize) -> wa::Message {
    use wa::message::list_message as lm;
    let mut list = wa::message::ListMessage::default();
    list.title = Some("Menu".into());
    list.description = Some("Choose a dish".into());
    list.button_text = Some("See menu".into());
    list.sections = (0..sections)
        .map(|s| {
            let mut section = lm::Section::default();
            section.title = Some(format!("Section {s}"));
            section.rows = (0..rows)
                .map(|r| {
                    let mut row = lm::Row::default();
                    row.row_id = Some(format!("{s}-{r}"));
                    row.title = Some(format!("Dish {r}"));
                    row.description = Some("Good".into());
                    row
                })
                .collect();
            section
        })
        .collect();
    let mut m = wa::Message::default();
    m.list_message = MessageField::some(list);
    m
}

fn actions(b: &Business) -> Vec<&ButtonAction> {
    b.ui.buttons.iter().map(|b| &b.action).collect()
}

#[test]
fn templates_keep_title_footer_and_buttons() {
    let b = read(&template_message()).unwrap();
    assert_eq!(b.ui.header.as_deref(), Some("Your order"));
    assert_eq!(b.body.as_deref(), Some("It has shipped"));
    assert_eq!(b.ui.footer.as_deref(), Some("Shop Ltd"));
    assert_eq!(
        actions(&b),
        [
            &ButtonAction::Url("https://shop.example/track".into()),
            &ButtonAction::Call("+15550100".into()),
            &ButtonAction::Reply {
                id: "thanks".into(),
                index: 2
            },
        ]
    );
}

#[test]
fn template_formats_are_read() {
    use wa::message::template_message::Format;
    let mut template = wa::message::TemplateMessage::default();
    template.format = Some(Format::HydratedFourRowTemplate(Box::new(hydrated())));
    let mut m = wa::Message::default();
    m.template_message = MessageField::some(template.clone());
    assert_eq!(read(&m).unwrap().ui.buttons.len(), 3);

    let inner = flow_message(
        "Inside",
        vec![flow_button(
            "quick_reply",
            r#"{"display_text":"Yes","id":"y"}"#,
        )],
    );
    template.format = Some(Format::InteractiveMessageTemplate(Box::new(inner)));
    m.template_message = MessageField::some(template);
    let b = read(&m).unwrap();
    assert_eq!(b.body.as_deref(), Some("Inside"));
    assert_eq!(b.flavour, Flavour::Flow);
}

#[test]
fn button_messages_are_read() {
    let mut button = wa::message::buttons_message::Button::default();
    button.button_id = Some("yes".into());
    let mut text = wa::message::buttons_message::button::ButtonText::default();
    text.display_text = Some("Yes".into());
    button.button_text = MessageField::some(text);
    let mut buttons = wa::message::ButtonsMessage::default();
    buttons.content_text = Some("Sure?".into());
    buttons.buttons = vec![button];
    let mut m = wa::Message::default();
    m.buttons_message = MessageField::some(buttons);
    let b = read(&m).unwrap();
    assert_eq!(b.body.as_deref(), Some("Sure?"));
    assert_eq!(b.ui.buttons[0].label, "Yes");
    let (label, reply) = response(&m, ReplyPick::Button(0)).unwrap();
    assert_eq!(label, "Yes");
    assert_eq!(
        reply.buttons_response_message.selected_button_id.as_deref(),
        Some("yes")
    );
    assert_eq!(reply_text(&reply).as_deref(), Some("Yes"));
}

#[test]
fn list_messages_have_sections_and_answer_with_the_row() {
    let m = list_message(2, 2);
    let b = read(&m).unwrap();
    assert_eq!(b.ui.header.as_deref(), Some("Menu"));
    let list = b.ui.list.unwrap();
    assert_eq!(list.label, "See menu");
    assert_eq!(list.sections[1].rows[1].id, "1-1");
    let pick = ReplyPick::Row { section: 1, row: 0 };
    let (label, reply) = response(&m, pick).unwrap();
    assert_eq!(label, "Dish 0");
    let chosen = &reply.list_response_message.single_select_reply;
    assert_eq!(chosen.selected_row_id.as_deref(), Some("1-0"));
    assert!(response(&m, ReplyPick::Row { section: 2, row: 0 }).is_none());
    assert!(response(&m, ReplyPick::Button(0)).is_none());
}

#[test]
fn lists_are_limited() {
    let list = read(&list_message(30, 30)).unwrap().ui.list.unwrap();
    assert!(list.sections.len() <= MAX_SECTIONS);
    let rows: usize = list.sections.iter().map(|s| s.rows.len()).sum();
    assert_eq!(rows, MAX_ROWS);
}

#[test]
fn native_flow_buttons_are_read() {
    let m = flow(vec![
        flow_button("quick_reply", r#"{"display_text":"Yes","id":"y"}"#),
        flow_button(
            "cta_url",
            r#"{"display_text":"Site","url":"https://a.example"}"#,
        ),
        flow_button(
            "cta_call",
            r#"{"display_text":"Ring","phone_number":"123"}"#,
        ),
        flow_button("cta_copy", r#"{"display_text":"Copy","copy_code":"AB12"}"#),
        flow_button("review_and_pay", r#"{"currency":"INR"}"#),
        flow_button(
            "single_select",
            r#"{"title":"Sizes","sections":[{"title":"S","rows":[{"id":"1","title":"Small"}]}]}"#,
        ),
    ]);
    let b = read(&m).unwrap();
    assert_eq!(
        actions(&b)[1..],
        [
            &ButtonAction::Url("https://a.example".into()),
            &ButtonAction::Call("123".into()),
            &ButtonAction::Copy("AB12".into()),
            &ButtonAction::Other,
        ]
    );
    assert_eq!(b.ui.list.unwrap().label, "Sizes");
    let (_, reply) = response(&m, ReplyPick::Row { section: 0, row: 0 }).unwrap();
    assert!(reply.interactive_response_message.is_set());
    let (_, reply) = response(&m, ReplyPick::Button(0)).unwrap();
    assert_eq!(reply_text(&reply).as_deref(), Some("Yes"));
    // Only reply buttons answer.
    assert!(response(&m, ReplyPick::Button(1)).is_none());
}

#[test]
fn bad_json_means_no_button() {
    let long = format!(r#"{{"display_text":"x","id":"{}"}}"#, "a".repeat(JSON));
    let deep = "[".repeat(5000);
    let m = flow(vec![
        flow_button("quick_reply", "{not json"),
        flow_button("cta_url", "[1,2]"),
        flow_button("cta_copy", &long),
        flow_button("single_select", &deep),
        flow_button("single_select", r#"{"sections":"no"}"#),
        flow_button("single_select", r#"{"sections":[{"rows":[{"id":5}]}]}"#),
    ]);
    let b = read(&m).unwrap();
    assert!(b.ui.buttons.is_empty() && b.ui.list.is_none());
    assert_eq!(b.body.as_deref(), Some("Pick"));
}

#[test]
fn long_text_and_many_buttons_are_capped() {
    let params = format!(r#"{{"display_text":"{}","id":"y"}}"#, "é".repeat(500));
    let m = flow(vec![flow_button("quick_reply", &params); 40]);
    let b = read(&m).unwrap();
    assert_eq!(b.ui.buttons.len(), MAX_BUTTONS);
    assert_eq!(b.ui.buttons[0].label.chars().count(), LABEL);
}

#[test]
fn carousels_show_their_cards() {
    let card = flow_message(
        "Red shoe",
        vec![flow_button(
            "cta_url",
            r#"{"display_text":"Buy","url":"https://a.example"}"#,
        )],
    );
    let mut carousel = im::CarouselMessage::default();
    carousel.cards = vec![card];
    let mut top = flow_message("Our shoes", Vec::new());
    top.interactive_message = Some(im::InteractiveMessage::CarouselMessage(Box::new(carousel)));
    let mut m = wa::Message::default();
    m.interactive_message = MessageField::some(top);
    let b = read(&m).unwrap();
    assert_eq!(b.body.as_deref(), Some("Our shoes\n\nRed shoe"));
    assert_eq!(b.ui.buttons[0].label, "Buy");
}

#[test]
fn a_picture_header_is_shown_as_a_photo() {
    let mut inner = flow_message("Look", Vec::new());
    let mut header = im::Header::default();
    header.media = Some(im::header::Media::ImageMessage(Box::default()));
    inner.header = MessageField::some(header);
    let mut m = wa::Message::default();
    m.interactive_message = MessageField::some(inner);
    assert!(header_media(&m).unwrap().image_message.is_set());
    assert!(header_media(&flow(Vec::new())).is_none());
}

#[test]
fn old_stored_messages_are_read_back_through_wrappers() {
    let mut wrapper = wa::message::FutureProofMessage::default();
    wrapper.message = MessageField::some(template_message());
    let mut m = wa::Message::default();
    m.ephemeral_message = MessageField::some(wrapper);
    let raw = m.encode_to_vec();
    let details = super::super::details::details(crate::model::Kind::Text, None, Some(&raw));
    assert_eq!(details.interactive.unwrap().buttons.len(), 3);
    assert_eq!(
        super::super::business_body(&raw).as_deref(),
        Some("It has shipped")
    );
    assert!(super::super::business_body(b"\xff\xff").is_none());
}
