use std::{sync::mpsc::sync_channel, time::Duration};

use super::*;
use crate::{
    application::{CAPACITY, DraftOutcome, Error},
    closed_outbound::{ClosedOutboundSlot::*, ClosedOutboundState::*},
    drafts::EnqueueDraft,
    local_chats::CreateLocalChat,
};

fn create(app: &LocalApplication, key: u8) -> ConversationId {
    app.create_local_chat(CreateLocalChat {
        request_key: [key; 16],
        label: "Only a synthetic Direct",
    })
    .unwrap()
    .wait()
    .unwrap()
    .id
}

fn compose(
    app: &LocalApplication,
    chat: ConversationId,
    slot: ClosedOutboundSlot,
    quote: Option<MessageId>,
    serial: i64,
) -> MessageId {
    let cleared = app.draft(chat).unwrap().wait().unwrap();
    let DraftOutcome::Applied(saved) = app
        .save_draft(cleared.version, slot.text(), quote)
        .unwrap()
        .wait()
        .unwrap()
    else {
        panic!("fixture draft was not saved");
    };
    let key = format!("{:032x}:{serial:016x}", 42);
    let DraftOutcome::Applied(id) = app
        .enqueue_draft(EnqueueDraft {
            version: saved.version,
            request_key: &key,
            now_ms: serial,
        })
        .unwrap()
        .wait()
        .unwrap()
    else {
        panic!("fixture draft was not queued");
    };
    id
}

#[test]
fn admitted_ticket_drop_does_not_abort_and_readback_orders_after_it_across_cold_reopen() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("actor");
    let app = LocalApplication::start(path.clone()).unwrap();
    let a = create(&app, 1);
    let b = create(&app, 2);
    let hr = app.closed_outbound_route(a).unwrap().wait().unwrap();
    let ir = app.closed_outbound_route(b).unwrap().wait().unwrap();
    let h = compose(&app, a, Head, None, 1);
    let f = compose(&app, a, Follower, Some(h), 2);
    let i = compose(&app, b, Independent, None, 3);
    let ih = app
        .closed_outbound_row(hr, Head, h)
        .unwrap()
        .wait()
        .unwrap();
    let ifo = app
        .closed_outbound_row(hr, Follower, f)
        .unwrap()
        .wait()
        .unwrap();
    let ii = app
        .closed_outbound_row(ir, Independent, i)
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(
        app.apply_closed_outbound(ih).unwrap().wait().unwrap(),
        ClosedOutboundApply::Applied(ClosedOutboundSnapshot {
            message: h,
            state: Uncertain
        })
    );
    assert_eq!(
        app.apply_closed_outbound(ifo).unwrap().wait().unwrap(),
        ClosedOutboundApply::Blocked
    );
    let (release, hold) = sync_channel(1);
    let (reached, entered) = sync_channel(1);
    app.commands
        .as_ref()
        .unwrap()
        .send(Command::Hold(hold, reached))
        .unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    let accepted = app.apply_closed_outbound(ii).unwrap();
    assert!(accepted.poll().is_none());
    drop(accepted);
    let observed = app.closed_outbound_status(ii).unwrap();
    for _ in 2..CAPACITY {
        drop(app.closed_outbound_status(ifo).unwrap());
    }
    assert!(matches!(
        app.apply_closed_outbound(ii),
        Err(Error::QueueFull)
    ));
    release.send(()).unwrap();
    assert_eq!(
        observed.wait().unwrap(),
        ClosedOutboundSnapshot {
            message: i,
            state: FixtureAccepted
        }
    );
    app.close().unwrap();

    let cold = LocalApplication::start(path).unwrap();
    for (intent, message, state) in [
        (ih, h, Uncertain),
        (ifo, f, Queued),
        (ii, i, FixtureAccepted),
    ] {
        assert_eq!(
            cold.closed_outbound_status(intent).unwrap().wait().unwrap(),
            ClosedOutboundSnapshot { message, state }
        );
    }
    cold.close().unwrap();
}
