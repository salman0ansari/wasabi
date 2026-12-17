use Chat::{Direct, Group};
use Receipt::{Delivered, Read};
use wasabi_testkit::*;

#[test]
fn simulated_pairing_is_expiring_and_single_use() {
    let mut m = MockServer::default();
    let code = m.challenge(10);
    m.advance(10);
    assert_eq!(m.approve(1, code), Err(Error::Expired));
    let fresh = m.challenge(10);
    let a = m.approve(1, fresh).unwrap();
    assert_eq!(m.approve(2, fresh), Err(Error::InvalidLink));
    assert!(m.sync(a, 0).unwrap().is_empty());
}

#[test]
fn sessions_never_cross_servers_or_relinks() {
    let mut a = MockServer::default();
    let mut b = MockServer::default();
    let old = a.link(1);
    b.link(1);
    assert_eq!(b.sync(old, 0), Err(Error::InvalidLink));
    a.unlink(1);
    let new = a.link(1);
    assert_eq!(
        a.send(old, Direct(2), 1, "stale".into()),
        Err(Error::InvalidLink)
    );
    assert!(a.sync(new, 0).unwrap().is_empty());
}

#[test]
fn self_chat_has_one_echo() {
    let mut m = MockServer::default();
    let a = m.link(1);
    m.send(a, Direct(1), 4, "memo".into()).unwrap();
    assert_eq!(m.sync(a, 0).unwrap().len(), 1);
}

#[test]
fn offline_recipient_gets_ordered_backlog_and_replay_is_safe() {
    let mut m = MockServer::default();
    let (a, b) = (m.link(1), m.link(2));
    m.set_offline(2, true);
    let k1 = m.send(a, Direct(2), 99, "first".into()).unwrap();
    let k2 = m.send(a, Direct(2), 3, "second".into()).unwrap();
    assert_eq!(m.sync(b, 0), Err(Error::Offline));
    m.set_offline(2, false);
    let batch = m.sync(b, 0).unwrap();
    assert_eq!(
        batch,
        vec![
            Event::Message(k1, "first".into()),
            Event::Message(k2, "second".into())
        ]
    );
    let mut peer = Peer::default();
    peer.replay(batch.clone());
    peer.replay(m.sync(b, 0).unwrap());
    assert_eq!(peer.visible.len(), 2);
    assert_eq!(m.sync(b, batch.len()), Ok(vec![]));
    assert_eq!(m.sync(b, batch.len() + 1), Err(Error::InvalidCursor));
}

#[test]
fn sender_and_peer_receipts_are_separate() {
    let mut m = MockServer::default();
    let (a, b, c) = (m.link(1), m.link(2), m.link(3));
    let key = m.send(a, Direct(2), 4, "ok".into()).unwrap();
    assert_eq!(m.receipt(a, key, Read), Err(Error::Permission));
    assert_eq!(m.receipt(c, key, Delivered), Err(Error::Permission));
    m.receipt(b, key, Read).unwrap();
    m.receipt(b, key, Delivered).unwrap();
    assert_eq!(m.sync(a, 1).unwrap(), vec![Event::Receipt(key, 2, Read)]);
    assert!(m.sync(c, 0).unwrap().is_empty());
}

#[test]
fn lost_response_is_reconciled_by_key() {
    let mut m = MockServer::default();
    let (a, b) = (m.link(1), m.link(2));
    m.fail_next(Fault::AfterCommit);
    assert_eq!(m.send(a, Direct(2), 1, "ok".into()), Err(Error::Unknown));
    let key = MessageKey {
        from: 1,
        to: Direct(2),
        id: 1,
    };
    assert_eq!(
        m.sync(a, 0).unwrap(),
        vec![Event::Message(key, "ok".into())]
    );
    assert_eq!(m.sync(b, 0).unwrap().len(), 1);
}

#[test]
fn safe_pre_dispatch_retry_and_conflicting_payload() {
    let mut m = MockServer::default();
    let a = m.link(1);
    m.fail_next(Fault::BeforeSend);
    assert_eq!(m.send(a, Direct(2), 1, "hey".into()), Err(Error::Offline));
    assert_eq!(m.count(), 0);
    let k = m.send(a, Direct(2), 1, "hey".into()).unwrap();
    assert_eq!(m.send(a, Direct(2), 1, "hey".into()), Ok(k));
    assert_eq!(
        m.send(a, Direct(2), 1, "other".into()),
        Err(Error::Conflict)
    );
    m.send(a, Direct(2), 2, "hey".into()).unwrap();
    assert_eq!(m.count(), 2);
}

#[test]
fn stale_group_post_fails_after_permission_change() {
    let mut m = MockServer::default();
    let (a, b, c) = (m.link(1), m.link(2), m.link(3));
    m.create_group(a, 7, &[2, 3]).unwrap();
    m.set_offline(2, true);
    m.restrict(a, 7, true).unwrap();
    m.set_offline(2, false);
    assert_eq!(
        m.send(b, Group(7), 1, "stale".into()),
        Err(Error::Permission)
    );
    assert_eq!(m.restrict(c, 7, false), Err(Error::Permission));
    m.restrict(a, 7, false).unwrap();
    m.remove(a, 7, 2).unwrap();
    assert_eq!(
        m.send(b, Group(7), 2, "later".into()),
        Err(Error::Permission)
    );
    m.send(c, Group(7), 2, "allowed".into()).unwrap();
    assert!(m.sync(b, 0).unwrap().is_empty());
    assert_eq!(m.sync(a, 0).unwrap().len(), 1);
}

#[test]
fn same_content_id_never_collapses_two_group_senders() {
    let mut m = MockServer::default();
    let (a, b, c) = (m.link(1), m.link(2), m.link(3));
    m.create_group(a, 3, &[2, 3]).unwrap();
    let key = m.send(a, Group(3), 1, "alpha".into()).unwrap();
    let other = m.send(b, Group(3), 1, "beta".into()).unwrap();
    let history = m.sync(c, 0).unwrap();
    assert_eq!(m.revoke(b, key), Err(Error::Permission));
    m.remove(a, 3, 3).unwrap();
    m.revoke(a, key).unwrap();
    let mut view = Peer::default();
    view.replay(m.sync(c, 2).unwrap());
    view.replay(history);
    assert_eq!(view.visible.len(), 1);
    assert_eq!(view.visible[&other], Body::from("beta"));
    assert!(
        !m.sync(c, 0)
            .unwrap()
            .contains(&Event::Message(key, "alpha".into()))
    );
}

#[test]
fn receipt_before_message_never_downgrades() {
    let key = MessageKey {
        from: 1,
        to: Direct(2),
        id: 9,
    };
    let batch = [
        Event::Receipt(key, 2, Read),
        Event::Message(key, "ok".into()),
        Event::Receipt(key, 2, Delivered),
    ];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [2, 0, 1],
        [2, 1, 0],
        [1, 2, 0],
    ] {
        let mut view = Peer::default();
        for i in order {
            view.apply(batch[i].clone());
        }
        assert_eq!(view.receipts[&(key, 2)], Read);
        assert_eq!(view.visible.len(), 1);
    }
}

#[test]
fn offline_revocation_removes_attachment_before_first_sync() {
    let mut m = MockServer::default();
    let (a, b) = (m.link(1), m.link(2));
    m.set_offline(2, true);
    let body = Body::Attachment {
        mime: "application/octet-stream".into(),
        data: vec![1, 2, 3, 4],
    };
    let key = m.send(a, Direct(2), 4, body).unwrap();
    m.revoke(a, key).unwrap();
    m.set_offline(2, false);
    assert!(
        m.sync(b, 0)
            .unwrap()
            .iter()
            .all(|e| matches!(e,Event::Revoked(k) if *k==key))
    );
}
