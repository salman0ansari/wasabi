use super::{RenamePanel, RenameVisit, TitleVersions};
use eframe::egui::Context;
use std::num::NonZeroU64;
use wasabi_backend::{
    Store,
    application::LocalApplication,
    local_chat_names::{LocalChatRenameOutcome, RenameLocalChat},
    local_chats::CreateLocalChat,
};

#[test]
fn observed_typed_revision_beats_late_title_and_foreign_numeric_alias() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("active")).unwrap();
    let created = store
        .create_local_chat(CreateLocalChat {
            request_key: [1; 16],
            label: "Before name",
        })
        .unwrap();
    let older = store.local_chat_name(created.id).unwrap().unwrap();
    let LocalChatRenameOutcome::Renamed(newer) = store
        .rename_local_chat(RenameLocalChat {
            expected: older.version,
            label: "Neon nook",
        })
        .unwrap()
    else {
        panic!("fixture rename")
    };
    let mut titles = TitleVersions::default();
    assert!(titles.observe(created.id, &older));
    assert!(titles.observe(created.id, &newer));
    assert!(!titles.observe(created.id, &older));
    assert!(!titles.observe(created.id, &newer));
    assert!(!titles.observe(created.id + 1, &newer));
    let mut foreign = Store::open(&root.path().join("foreign")).unwrap();
    let alias = foreign
        .create_local_chat(CreateLocalChat {
            request_key: [1; 16],
            label: "Foreign name",
        })
        .unwrap();
    assert_eq!(alias.id, created.id);
    let foreign = foreign.local_chat_name(alias.id).unwrap().unwrap();
    assert!(!titles.observe(alias.id, &foreign));
    assert_eq!(titles.0.get(&created.id), Some(&newer.version));
}

#[test]
fn an_old_editor_is_revoked_before_its_read_reaches_a_new_selection_or_window() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("renaming");
    let mut store = Store::open(&path).unwrap();
    let chat = store
        .create_local_chat(CreateLocalChat {
            request_key: [2; 16],
            label: "Selection must own this title",
        })
        .unwrap();
    let app = LocalApplication::start(path).unwrap();
    let ctx = Context::default();
    let visit = RenameVisit {
        owner: NonZeroU64::MIN,
        actor: 97,
        selection: 1,
        chat: chat.id,
    };
    for unauthorized in [
        RenameVisit {
            selection: 2,
            ..visit
        },
        RenameVisit {
            owner: NonZeroU64::new(2).unwrap(),
            ..visit
        },
        RenameVisit { actor: 98, ..visit },
        RenameVisit {
            chat: chat.id + 1,
            ..visit
        },
    ] {
        let mut editor = RenamePanel::default();
        assert!(editor.begin(&app, Some(visit)));
        // Barrier: the original read is now ready on the same actor.
        app.local_chat_name(chat.id).unwrap().wait().unwrap();
        assert!(editor.poll(&app, &ctx, Some(unauthorized)));
        assert!(!editor.is_open());
        assert!(editor.take_title(Some(unauthorized)).is_none());
        assert!(editor.take_title(Some(visit)).is_none());
    }
    assert_eq!(store.local_chat_name(chat.id).unwrap().unwrap().chat, chat);
    app.close().unwrap();
}
