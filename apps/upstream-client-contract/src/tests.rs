use super::*;
use whatsapp_rust::{
    types::{
        events::{
            Connected, CoreEventBus, Disconnected, InboundMessage, MessageBatch,
            OfflineSyncCompleted,
        },
        message::{MessageInfo, MessageSource},
    },
    wacore::net::DisconnectReason,
    wacore_binary::jid::Jid,
    waproto::{proto, whatsapp as wa},
};

fn fixture_info() -> MessageInfo {
    MessageInfo {
        source: MessageSource {
            chat: Jid::pn("fixture-author"),
            sender: Jid::pn("fixture-author"),
            ..Default::default()
        },
        push_name: "not-copied-display-label".into(),
        ..Default::default()
    }
}

fn item(message: wa::Message, info: MessageInfo) -> InboundMessage {
    InboundMessage::builder()
        .message(Arc::new(message))
        .info(Arc::new(info))
        .build()
}

fn batch(origin: BatchOrigin, messages: Vec<InboundMessage>) -> Event {
    Event::Messages(
        MessageBatch::builder()
            .messages(Arc::<[InboundMessage]>::from(messages))
            .origin(origin)
            .build(),
    )
}

fn text(value: &str) -> Event {
    batch(
        BatchOrigin::Live,
        vec![item(
            proto!(wa::Message {
                conversation: value
            }),
            fixture_info(),
        )],
    )
}

fn connected() -> Event {
    Event::Connected(Connected::builder().build())
}

fn disconnected() -> Event {
    Event::Disconnected(
        Disconnected::builder()
            .reason(DisconnectReason::ReadError(
                "not-copied-failure-detail".into(),
            ))
            .build(),
    )
}

fn noninterest() -> Event {
    Event::OfflineSyncCompleted(OfflineSyncCompleted::builder().count(1).build())
}

fn observe(bus: &CoreEventBus, capacity: usize) -> Result<FixtureEventTap, InvalidCapacity> {
    FixtureEventTap::register(capacity, |interest, handler| {
        bus.subscribe(interest, handler)
    })
}

#[test]
fn real_local_event_bus_filters_delivers_counts_overflow_and_unregisters() {
    let bus = CoreEventBus::new();
    assert!(matches!(observe(&bus, 0), Err(InvalidCapacity)));
    assert!(matches!(
        observe(&bus, MAX_FIXTURE_EVENT_CAPACITY + 1),
        Err(InvalidCapacity)
    ));
    assert!(!bus.has_handlers());
    let tap = observe(&bus, 2).unwrap();
    for kind in [
        EventKind::Connected,
        EventKind::Disconnected,
        EventKind::Messages,
    ] {
        assert!(bus.has_handler_for(kind));
    }
    assert!(!bus.has_handler_for(noninterest().kind()));
    bus.dispatch(noninterest());
    bus.dispatch(connected());
    bus.dispatch(text("Fixture café\nनमस्ते"));
    bus.dispatch(disconnected());
    assert_eq!(
        tap.try_recv(),
        Ok(FixtureEvent::Connection(ConnectionObservation::Connected))
    );
    assert_eq!(
        tap.try_recv(),
        Ok(FixtureEvent::Text(IncomingFixtureText {
            text: "Fixture café\nनमस्ते".into()
        }))
    );
    assert_eq!(tap.try_recv(), Err(TryRecvError::Empty));
    let overflow = tap.counts();
    assert_eq!(
        (overflow.enqueued, overflow.overflowed, overflow.skipped),
        (2, 1, 0)
    );
    bus.dispatch(disconnected());
    assert_eq!(
        tap.try_recv(),
        Ok(FixtureEvent::Connection(
            ConnectionObservation::Disconnected
        ))
    );
    assert!(!format!("{:?}", project_fixture_event(&disconnected())).contains("failure-detail"));
    bus.dispatch(text("\0"));
    assert_eq!(tap.counts().rejected, 1);
    drop(tap);
    assert!(!bus.has_handlers());
    assert!(!bus.has_handler_for(EventKind::Messages));
}

#[test]
fn skips_other_direction_non_plain_and_unbounded_batch_shapes() {
    assert_eq!(
        project_fixture_event(&noninterest()),
        FixtureProjection::Skipped(Skip::UnobservedKind)
    );
    for origin in [BatchOrigin::Live, BatchOrigin::OfflineDrain] {
        assert_eq!(
            project_fixture_event(&batch(origin, Vec::new())),
            FixtureProjection::Skipped(Skip::UnsupportedBatch)
        );
    }
    let ordinary = || {
        item(
            proto!(wa::Message {
                conversation: "fixture"
            }),
            fixture_info(),
        )
    };
    for shape in [
        batch(BatchOrigin::Live, vec![ordinary(), ordinary()]),
        batch(BatchOrigin::OfflineDrain, vec![ordinary()]),
        Event::Messages(
            MessageBatch::builder()
                .messages(Arc::<[InboundMessage]>::from(vec![ordinary()]))
                .origin(BatchOrigin::Live)
                .hook_committed(true)
                .build(),
        ),
    ] {
        assert_eq!(
            project_fixture_event(&shape),
            FixtureProjection::Skipped(Skip::UnsupportedBatch)
        );
    }

    let mut own = fixture_info();
    own.source.is_from_me = true;
    let mut offline = fixture_info();
    offline.is_offline = true;
    let mut group = fixture_info();
    group.source.is_group = true;
    let recovered = MessageInfo {
        unavailable_request_id: Some("synthetic-recovery-id".into()),
        ..fixture_info()
    };
    for info in [own, offline, group, recovered] {
        let event = batch(
            BatchOrigin::Live,
            vec![item(
                proto!(wa::Message {
                    conversation: "fixture"
                }),
                info,
            )],
        );
        assert_eq!(
            project_fixture_event(&event),
            FixtureProjection::Skipped(Skip::NotOrdinaryInbound)
        );
    }
    let empty_image = proto!(wa::Message {
        conversation: "Mixed empty image",
        image_message: wa::message::ImageMessage::default(),
    });
    assert!(empty_image.image_message.is_set());
    let populated_image = proto!(wa::Message {
        conversation: "Mixed populated image",
        image_message: proto!(wa::message::ImageMessage {
            caption: "Synthetic caption"
        }),
    });
    assert!(populated_image.image_message.is_set());
    assert_eq!(
        populated_image
            .image_message
            .as_option()
            .unwrap()
            .caption
            .as_deref(),
        Some("Synthetic caption")
    );
    let with_opaque_context = proto!(wa::Message {
        conversation: "Mixed attached metadata",
        message_context_info: wa::MessageContextInfo::default(),
    });
    assert!(with_opaque_context.message_context_info.is_set());
    for message in [
        wa::Message::default(),
        empty_image,
        populated_image,
        with_opaque_context,
    ] {
        let event = batch(BatchOrigin::Live, vec![item(message, fixture_info())]);
        assert_eq!(
            project_fixture_event(&event),
            FixtureProjection::Skipped(Skip::NotPlainText)
        );
    }
}

#[test]
fn utf8_boundary_unsafe_controls_and_redacted_diagnostics() {
    let body = "é".repeat(MAX_FIXTURE_TEXT_BYTES / 2);
    let projected = project_fixture_event(&text(&body));
    assert_eq!(
        projected,
        FixtureProjection::Event(FixtureEvent::Text(IncomingFixtureText {
            text: body.clone()
        }))
    );
    assert!(!format!("{projected:?}").contains(&body));
    for (value, reason) in [
        (format!("{body}x"), Rejection::TooLong),
        (" \t\n".into(), Rejection::Blank),
        ("bidi \u{202e}".into(), Rejection::UnsafeControl),
    ] {
        assert_eq!(
            project_fixture_event(&text(&value)),
            FixtureProjection::Rejected(reason)
        );
    }
}

#[test]
fn actual_client_method_is_part_of_the_compiled_contract() {
    let binding: fn(&Client, usize) -> Result<FixtureEventTap, InvalidCapacity> =
        FixtureEventTap::attach;
    std::hint::black_box(binding);
}
