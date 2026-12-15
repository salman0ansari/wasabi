use std::{sync::mpsc::sync_channel, time::Duration};

use super::*;
use crate::{
    Error as StoreError,
    application::{CAPACITY, Error},
    local_chats::CreateLocalChat,
};

#[test]
fn paused_fifo_known_queue_full_lost_ack_and_cold_exact_read() {
    use ClosedFixtureStep::{First, Second};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("actor");
    let app = LocalApplication::start(path.clone()).unwrap();
    let chat = app
        .create_local_chat(CreateLocalChat {
            request_key: [1; 16],
            label: "Closed actor only",
        })
        .unwrap()
        .wait()
        .unwrap()
        .id;
    let route = app.closed_inbound_route(chat).unwrap().wait().unwrap();
    assert!(matches!(
        app.closed_inbound_receipt(route, Second).unwrap().wait(),
        Err(Error::Local(StoreError::InboundGap {
            expected: 1,
            found: 2
        }))
    ));
    let (release, hold) = sync_channel(1);
    let (reached, entered) = sync_channel(1);
    app.commands
        .as_ref()
        .unwrap()
        .send(Command::Hold(hold, reached))
        .unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    let accepted = app.apply_closed_inbound(route, First).unwrap();
    assert!(accepted.poll().is_none());
    drop(accepted);
    let observed = app.closed_inbound_receipt(route, First).unwrap();
    for _ in 2..CAPACITY {
        drop(app.closed_inbound_cursor(route).unwrap());
    }
    assert!(matches!(
        app.apply_closed_inbound(route, Second),
        Err(Error::QueueFull)
    ));
    release.send(()).unwrap();
    let ClosedInboundReceipt::Stored(id) = observed.wait().unwrap() else {
        panic!("accepted write lost behind receipt");
    };
    app.close().unwrap();

    let cold = LocalApplication::start(path).unwrap();
    let reattested = cold.closed_inbound_route(chat).unwrap().wait().unwrap();
    assert_eq!(
        cold.closed_inbound_cursor(reattested)
            .unwrap()
            .wait()
            .unwrap(),
        1
    );
    assert_eq!(
        cold.closed_inbound_receipt(reattested, First)
            .unwrap()
            .wait()
            .unwrap(),
        ClosedInboundReceipt::Stored(id)
    );
    assert_eq!(
        cold.closed_inbound_receipt(reattested, Second)
            .unwrap()
            .wait()
            .unwrap(),
        ClosedInboundReceipt::Missing
    );
    assert_eq!(
        cold.apply_closed_inbound(reattested, First)
            .unwrap()
            .wait()
            .unwrap(),
        InboundReceipt::Replayed(id)
    );
    cold.close().unwrap();
}
