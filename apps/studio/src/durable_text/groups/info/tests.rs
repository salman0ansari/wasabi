use super::{
    DESCRIPTION_BYTES, Draft, Editor, GroupDescription, GroupTitle, Owner, Read, Stage,
    TitleChange, Titles, can_edit, checked_line, plain_title, projection, read, submit_edit,
};
use eframe::egui::Context;
use std::num::NonZeroU64;
use wasabi_backend::{
    Store,
    application::LocalApplication,
    group_info::{GroupInfoPatch, SetGroupInfoOutcome},
    groups::{FixtureActorId, FixtureGroupChange, FixtureRole},
};

fn slot(id: u32) -> FixtureActorId {
    FixtureActorId::new(id).unwrap()
}

fn owner() -> Owner {
    Owner {
        window: NonZeroU64::MIN,
        actor: (1_u128 << 92) | 39,
    }
}

#[test]
fn field_patch_keeps_historical_title_and_requires_explicit_description_clear() {
    let root = tempfile::tempdir().unwrap();
    let mut db = Store::open(&root.path().join("bounds")).unwrap();
    let group = db
        .create_allocated_fixture_group("A valid group", slot(1))
        .unwrap()
        .conversation();
    let mut info = db.fixture_group_info(group, slot(1)).unwrap();
    info.title = "  Preserved\tlegacy title  ".into();
    info.description = Some("Private details".into());
    let mut draft = Draft::new(info);
    assert_eq!(
        plain_title(&draft.title.value),
        "  Preserved legacy title  "
    );
    assert!(!draft.changed());
    draft.description.value.clear();
    assert!(draft.patch().is_none());
    draft.clear_description = true;
    let patch = draft.patch().unwrap();
    assert!(matches!(patch.title, GroupTitle::Keep));
    assert!(matches!(patch.description, GroupDescription::Clear));
    draft.clear_description = false;
    draft.description.value = "é".repeat(DESCRIPTION_BYTES / 2 + 1);
    assert!(draft.patch().is_none());
    assert_eq!(
        checked_line("  Exact value  ", DESCRIPTION_BYTES),
        Some("Exact value")
    );
    assert_eq!(checked_line("line\nbreak", DESCRIPTION_BYTES), None);
}

#[test]
fn older_title_cannot_repaint_after_verified_newer_or_unknown_projection() {
    let root = tempfile::tempdir().unwrap();
    let mut db = Store::open(&root.path().join("typed")).unwrap();
    let group = db
        .create_allocated_fixture_group("Earlier title", slot(1))
        .unwrap()
        .conversation();
    let earlier = db.fixture_group_info(group, slot(1)).unwrap();
    let SetGroupInfoOutcome::Applied(newer) = db
        .set_fixture_group_info(
            slot(1),
            earlier.edit.unwrap(),
            GroupInfoPatch {
                title: GroupTitle::Set("Current title"),
                description: GroupDescription::Set("Never a global label"),
            },
        )
        .unwrap()
    else {
        panic!("fixture edit");
    };
    let mut titles = Titles::default();
    assert!(titles.observe(projection(group, &earlier, true)));
    assert!(titles.observe(projection(group, &newer, false)));
    assert!(!titles.observe(projection(group, &earlier, true)));
    assert!(!titles.observe(TitleChange::Unavailable {
        group,
        floor: Some(earlier.stamp)
    }));
    assert_eq!(titles.name(group), Some("Current title"));
    assert!(titles.observe(TitleChange::Unavailable {
        group,
        floor: Some(newer.stamp)
    }));
    assert_eq!(titles.name(group), None);
    assert!(!titles.observe(projection(group, &earlier, true)));
    assert!(titles.observe(projection(group, &newer, true)));
    assert_eq!(titles.name(group), Some("Current title"));
}

#[test]
fn accepted_close_retires_write_then_verifies_only_the_current_title() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("retired");
    let mut db = Store::open(&path).unwrap();
    let group = db
        .create_allocated_fixture_group("Before close", slot(1))
        .unwrap()
        .conversation();
    let app = LocalApplication::start(path).unwrap();
    let ctx = Context::default();
    let owner = owner();
    let mut editor = Editor::default();
    let mut titles = Titles::default();
    assert!(editor.open(&app, &ctx, owner, group, slot(1)));
    let before = app
        .fixture_group_info(group, slot(1))
        .unwrap()
        .wait()
        .unwrap();
    assert!(
        titles.observe(
            editor
                .poll(&app, &ctx, Some((owner, group)), Some(owner), slot(1))
                .unwrap()
        )
    );
    let mut draft = Draft::new(before);
    draft.title.value = "After accepted close".into();
    draft.description.value = "Private durable description".into();
    let session = editor.session.as_mut().unwrap();
    session.enter(&ctx, Stage::Edit(draft));
    editor.dirty = submit_edit(&app, &ctx, session, slot(1));
    assert!(editor.writing());
    editor.close(&ctx);
    assert!(!editor.can_open());
    assert!(editor.writing());
    assert_eq!(titles.name(group), Some("Before close"));
    let stored = app
        .fixture_group_info(group, slot(1))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(
        stored.description.as_deref(),
        Some("Private durable description")
    );
    assert!(
        editor
            .poll(&app, &ctx, None, Some(owner), slot(1))
            .is_none()
    );
    assert!(!editor.can_open());
    app.fixture_group_info(group, slot(1))
        .unwrap()
        .wait()
        .unwrap();
    assert!(titles.observe(editor.poll(&app, &ctx, None, Some(owner), slot(1)).unwrap()));
    assert!(editor.can_open());
    assert_eq!(titles.name(group), Some("After accepted close"));
    app.close().unwrap();
}

#[test]
fn fresh_edit_denies_demoted_slot_and_recycled_owner_cannot_adopt_old_read() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("revoke");
    let mut db = Store::open(&path).unwrap();
    let first = slot(1);
    let peer = slot(2);
    let group = db
        .create_allocated_fixture_group("Enrolled local group", first)
        .unwrap()
        .conversation();
    let revision = db.fixture_group(group, first).unwrap().revision;
    db.change_fixture_group(first, revision, FixtureGroupChange::Add(peer))
        .unwrap();
    let revision = db.fixture_group(group, first).unwrap().revision;
    db.change_fixture_group(
        first,
        revision,
        FixtureGroupChange::SetRole {
            member: peer,
            role: FixtureRole::Owner,
        },
    )
    .unwrap();
    let before = db.fixture_group_info(group, first).unwrap();
    let app = LocalApplication::start(path).unwrap();
    let ctx = Context::default();
    let owner = owner();
    let mut editor = Editor::default();
    assert!(editor.open(&app, &ctx, owner, group, first));
    app.fixture_group_info(group, first)
        .unwrap()
        .wait()
        .unwrap();
    assert!(
        editor
            .poll(
                &app,
                &ctx,
                Some((Owner { actor: 39, ..owner }, group)),
                Some(owner),
                first
            )
            .is_none()
    );
    assert!(editor.can_open());
    assert!(editor.open(&app, &ctx, owner, group, first));
    app.fixture_group_info(group, first)
        .unwrap()
        .wait()
        .unwrap();
    editor
        .poll(&app, &ctx, Some((owner, group)), Some(owner), first)
        .unwrap();
    let revision = db.fixture_group(group, peer).unwrap().revision;
    db.change_fixture_group(
        peer,
        revision,
        FixtureGroupChange::SetRole {
            member: first,
            role: FixtureRole::Member,
        },
    )
    .unwrap();
    let session = editor.session.as_mut().unwrap();
    session.enter(
        &ctx,
        read(&app, session.visit, first, Read::Edit(before.stamp)),
    );
    app.fixture_group_info(group, first)
        .unwrap()
        .wait()
        .unwrap();
    editor
        .poll(&app, &ctx, Some((owner, group)), Some(owner), first)
        .unwrap();
    assert!(matches!(
        &editor.session.as_ref().unwrap().stage,
        Stage::View(info, _) if !can_edit(info) && info.role == FixtureRole::Member
    ));
    app.close().unwrap();
}
