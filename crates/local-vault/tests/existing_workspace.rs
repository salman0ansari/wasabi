use std::{fs, os::unix::fs::PermissionsExt, path::Path};
use wasabi_application::{
    desktop_thread::PageIntent,
    inbound,
    saved_inbox::SavedInboxError,
    session::{LinkOwner, SessionGate},
};
use wasabi_domain::{
    AccountId, ChatId, DirectText, LinkGeneration, Scope,
    inbound::{AuthorId, DirectRoute, OriginalKey, ReceivedDirectText, RemoteMessageId},
};
use wasabi_local_vault::{SelectedWorkspaceOpen, VaultOpenError};
use wasabi_platform::vault::{
    KeyPurpose, KeyReply, KeyValue, SelectedVault, VaultEntryId, VaultUnavailable,
};
use wasabi_store::CipherStore;

const SYNTHETIC_KEY: [u8; 32] = [29; 32];

fn selected(generation: u64) -> SelectedVault {
    SelectedVault {
        account: AccountId::new([1; 16]).unwrap(),
        generation: LinkGeneration::new(generation).unwrap(),
        entry: VaultEntryId::new([2; 16]).unwrap(),
    }
}

fn response(vault: SelectedVault, key: &[u8; 32]) -> KeyReply<'_> {
    KeyReply::Existing {
        vault,
        purpose: KeyPurpose::WorkspaceDatabase,
        value: KeyValue::Binary(key),
    }
}

fn private_fixture() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    tmp
}

fn seed_owned_fixture(path: &Path, selected: SelectedVault) {
    let owner = LinkOwner {
        account: selected.account,
        generation: selected.generation,
    };
    let mut writer =
        CipherStore::create(path, &SYNTHETIC_KEY, owner.account, owner.generation).unwrap();
    // Owned synthetic authority, but the actual SQLCipher writer and row.
    let mut session = SessionGate::new(owner);
    session.unlock();
    let epoch = session.begin_reconnect().unwrap();
    assert!(session.observe_authenticated(&epoch, owner));
    let scope = Scope {
        account: owner.account,
        generation: owner.generation,
        chat: ChatId::new([3; 16]).unwrap(),
    };
    let local = AuthorId::new([4; 16]).unwrap();
    let peer = AuthorId::new([5; 16]).unwrap();
    let route = DirectRoute::new(scope, local, peer).unwrap();
    let key = OriginalKey {
        scope,
        sender: peer,
        recipient: local,
        message: RemoteMessageId::new([6; 16]).unwrap(),
    };
    let event = ReceivedDirectText::new_primary_ordinary(
        key,
        DirectText::new("owned synthetic row".into()).unwrap(),
        100,
    )
    .unwrap();
    assert!(
        inbound::capture(&mut writer, &session, &epoch, route, event)
            .unwrap()
            .matches(key)
    );
}

#[test]
fn exact_selection_transfers_one_recovered_actual_encrypted_workspace() {
    let tmp = private_fixture();
    let path = tmp.path().join("owned-profile.db");
    let target = selected(7);
    seed_owned_fixture(&path, target);
    let mut opening = SelectedWorkspaceOpen::from_owned_selection(path, target);
    let read = opening.begin_explicit().unwrap();
    let mut workspace = opening
        .complete(read.bind_reply(response(target, &SYNTHETIC_KEY)))
        .unwrap();
    assert!(matches!(
        opening.begin_explicit(),
        Err(VaultOpenError::Transferred)
    ));

    // Saved inbox on the actual writer is unavailable without recovery.
    let page = workspace.list_inbox(None).unwrap();
    assert!(workspace.accept_inbox(&page));
    assert_eq!(page.rows().len(), 1);
    assert_eq!(page.rows()[0].last_saved_ms(), Some(100));
    let mounted = workspace
        .open_choice(page.rows()[0].choice().unwrap())
        .unwrap();
    let (ticket, mut visit) = mounted.into_parts();
    assert!(workspace.accepts_mount(&ticket));
    let request = visit.request(PageIntent::Latest).unwrap();
    let response = workspace.load_thread_page(&ticket, request).unwrap();
    let thread = visit.accept(response).unwrap().unwrap();
    assert_eq!(thread.rows.len(), 1);
    assert_eq!(thread.rows[0].body.as_str(), "owned synthetic row");

    workspace.lock();
    assert!(!visit.is_current());
    assert!(!workspace.accept_inbox(&page));
    assert!(!workspace.accepts_mount(&ticket));
    assert!(matches!(
        workspace.list_inbox(None),
        Err(SavedInboxError::StaleAuthority)
    ));
}

#[test]
fn wrong_key_or_generation_missing_file_and_stale_reply_never_supply_authority() {
    let tmp = private_fixture();
    let existing = tmp.path().join("owned-profile.db");
    let absent = tmp.path().join("do-not-create.db");
    let target = selected(7);
    seed_owned_fixture(&existing, target);
    for (file, scope, key) in [
        (absent.clone(), target, SYNTHETIC_KEY),
        (existing.clone(), selected(8), SYNTHETIC_KEY),
        (existing.clone(), target, [30; 32]),
    ] {
        let mut opening = SelectedWorkspaceOpen::from_owned_selection(file, scope);
        let read = opening.begin_explicit().unwrap();
        assert!(matches!(
            opening.complete(read.bind_reply(response(scope, &key))),
            Err(VaultOpenError::Key(VaultUnavailable::StoreRefused))
        ));
    }
    assert!(!absent.exists());

    let mut opening = SelectedWorkspaceOpen::from_owned_selection(existing, target);
    let stale = opening.begin_explicit().unwrap();
    opening.cancel();
    let current = opening.begin_explicit().unwrap();
    assert!(matches!(
        opening.complete(stale.bind_reply(response(target, &SYNTHETIC_KEY))),
        Err(VaultOpenError::Key(VaultUnavailable::StaleRequest))
    ));
    assert!(
        opening
            .complete(current.bind_reply(response(target, &SYNTHETIC_KEY)))
            .is_ok()
    );
}
