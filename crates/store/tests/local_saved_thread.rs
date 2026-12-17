use std::{fs, os::unix::fs::PermissionsExt};

use wasabi_application::{
    desktop_thread::{PageIntent, SavedThreadVisit, load_page},
    inbound::{CaptureError, capture},
    session::{LinkOwner, SessionGate, Status},
};
use wasabi_domain::{
    AccountId, ChatId, DirectText, LinkGeneration, Scope,
    inbound::{AuthorId, DirectRoute, OriginalKey, ReceivedDirectText, RemoteMessageId},
};
use wasabi_store::CipherStore;

#[test]
fn unlocked_pause_reads_the_exact_saved_route_but_vault_lock_retires_its_reply() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let owner = LinkOwner {
        account: AccountId::new([1; 16]).unwrap(),
        generation: LinkGeneration::new(3).unwrap(),
    };
    let scope = Scope {
        account: owner.account,
        generation: owner.generation,
        chat: ChatId::new([2; 16]).unwrap(),
    };
    let peer = AuthorId::new([3; 16]).unwrap();
    let local = AuthorId::new([4; 16]).unwrap();
    let exact = DirectRoute::new(scope, local, peer).unwrap();
    let wrong = DirectRoute::new(scope, local, AuthorId::new([9; 16]).unwrap()).unwrap();
    let mut store = CipherStore::create(
        &dir.path().join("owned-fixture.sqlite"),
        &[0x4b; 32],
        owner.account,
        owner.generation,
    )
    .unwrap();
    let mut session = SessionGate::new(owner);
    session.unlock();
    let online = session.begin_reconnect().unwrap();
    assert!(session.observe_authenticated(&online, owner));
    let message = ReceivedDirectText::new_primary_ordinary(
        OriginalKey {
            scope,
            sender: peer,
            recipient: local,
            message: RemoteMessageId::new([10; 16]).unwrap(),
        },
        DirectText::new("owned saved fixture".into()).unwrap(),
        1000,
    )
    .unwrap();
    capture(&mut store, &session, &online, exact, message).unwrap();
    assert!(session.observe_disconnected(&online));
    assert_eq!(session.status(), Status::Paused);

    let mut wrong = SavedThreadVisit::open(&session, wrong).unwrap();
    let request = wrong.request(PageIntent::Latest).unwrap();
    assert_eq!(
        wrong
            .accept(load_page(&mut store, &session, request))
            .unwrap(),
        Err(CaptureError::StaleAuthority),
    );

    let mut view = SavedThreadVisit::open(&session, exact).unwrap();
    let request = view.request(PageIntent::Latest).unwrap();
    let page = view
        .accept(load_page(&mut store, &session, request))
        .unwrap()
        .unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].body.as_str(), "owned saved fixture");

    let request = view.request(PageIntent::Latest).unwrap();
    let late = load_page(&mut store, &session, request);
    session.lock();
    session.unlock();
    assert!(!view.is_current());
    assert!(view.accept(late).is_none());
}
