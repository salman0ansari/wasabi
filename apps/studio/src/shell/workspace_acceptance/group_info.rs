//! Real offline Workspace frames; only synthetic, throwaway local profiles.
use super::{
    Area, DRAFT, Event, Key, Modifiers, Store, Studio, ThemeChoice, Window, minimal_png, receive,
};
use crate::{shell::selection_generation, timeline};
use eframe::egui::{DroppedFile, Id, text_edit::TextEditState};
use std::path::Path;
use wasabi_backend::{
    group_info::{GroupDescription, GroupInfoPatch, GroupTitle, SetGroupInfoOutcome},
    group_polls::{FixtureOptionId, FixturePollMode, FixtureVoteOutcome, NewFixturePoll},
    groups::{FixtureActorId, FixtureGroupChange, FixtureRole},
    inbox_state::Filter,
    local_chats::CreateLocalChat,
    search::SearchText,
};

const GROUP: &str = "Saturday studio";
const RENAMED: &str = "Sunday studio";
const OLD_NOTE: &str = "Initial local details";
const SAVED_NOTE: &str = "Honeysuckle rehearsal";
const DIRECT: &str = "Existing work conversation";
const INFO: Area = Area::GroupDialog;
const REJECTED: &str = "The group or your permission changed. Check current group info.";

fn actor(slot: u32) -> FixtureActorId {
    FixtureActorId::new(slot).unwrap()
}

fn init(path: &Path) -> Store {
    assert!(!path.exists());
    let mut empty = Window::open(path, ThemeChoice::Light);
    empty.wait_label("No chats yet", Area::Workspace);
    empty.wait_label("Offline workspace · Delivery off", Area::Any);
    assert!(empty.app.model.chats.is_empty());
    empty.clean_close();
    Store::open(path).unwrap()
}

fn set_info(db: &mut Store, chat: i64, slot: FixtureActorId, patch: GroupInfoPatch<'_>) {
    let reviewed = db.fixture_group_info(chat, slot).unwrap();
    assert!(matches!(
        db.set_fixture_group_info(slot, reviewed.edit.unwrap(), patch),
        Ok(SetGroupInfoOutcome::Applied(_))
    ));
}

fn choose_role(db: &mut Store, chat: i64, owner: FixtureActorId, role: FixtureRole) {
    let roster = db.fixture_group(chat, owner).unwrap();
    db.change_fixture_group(
        owner,
        roster.revision,
        FixtureGroupChange::SetRole {
            member: actor(1),
            role,
        },
    )
    .unwrap();
}

fn open_roster(window: &mut Window, title: &str) {
    window.click("Local groups", Area::Sidebar);
    window.click(title, INFO);
    window.wait_label("Slot 1 · You", INFO);
}

fn open_info(window: &mut Window) {
    window.click("Group info", INFO);
    window.wait_label("Back to roster", INFO);
}

fn begin_edit(window: &mut Window) -> Id {
    window.click("Edit group info", INFO);
    window.wait_label("Group title", INFO);
    window.wait_label("Description", INFO);
    window.wait_label("Save group info", INFO);
    focused_text_editor(window)
}

fn focused_text_editor(window: &Window) -> Id {
    let focused = window
        .ctx
        .memory(|memory| memory.focused())
        .expect("the Group info editor should own keyboard focus");
    assert!(TextEditState::load(&window.ctx, focused).is_some());
    if let Some(chat) = window.selected_id() {
        assert_ne!(focused, Id::new(("draft", chat)));
    }
    focused
}

fn type_over(window: &mut Window, value: &str) {
    window.key(Key::A, Modifiers::COMMAND);
    window.type_text(value);
    window.wait_label(value, INFO);
}

fn actor_barrier(window: &Window, group: i64) {
    // Queued behind any earlier command on the app's own actor, not a
    // second Store connection that might be ahead of an admitted Save.
    window
        .app
        .durable
        .as_ref()
        .unwrap()
        .drain_workspace_group_info_for_test(group);
}

fn held_enter(window: &mut Window) {
    for (pressed, repeat) in [(true, false), (true, true), (false, false)] {
        window.frame(
            vec![Event::Key {
                key: Key::Enter,
                physical_key: Some(Key::Enter),
                pressed,
                repeat,
                modifiers: Modifiers::NONE,
            }],
            vec![],
            false,
        );
    }
}

#[test]
fn group_info_requires_explicit_save_and_reopens_without_touching_draft_or_ballot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("group-info-workspace");
    let png_path = dir.path().join("fixture.png");
    minimal_png(&png_path);
    let mut db = init(&path);
    let local_slot = actor(1);
    let group = db
        .create_allocated_fixture_group(GROUP, local_slot)
        .unwrap()
        .conversation();
    set_info(
        &mut db,
        group,
        local_slot,
        GroupInfoPatch {
            title: GroupTitle::Keep,
            description: GroupDescription::Set(OLD_NOTE),
        },
    );
    let old_info = db.fixture_group_info(group, local_slot).unwrap();
    let roster = db.fixture_group(group, local_slot).unwrap();
    let poll = db
        .create_fixture_poll(
            local_slot,
            NewFixturePoll {
                conversation: group,
                question: "One local ballot",
                options: &["First", "Second"],
                mode: FixturePollMode::Single,
                now_ms: 10,
                cutoff_ms: 100,
            },
        )
        .unwrap();
    let ballot = db.fixture_poll(poll, local_slot, 11).unwrap().revision;
    let direct = db
        .create_local_chat(CreateLocalChat {
            request_key: [37; 16],
            label: DIRECT,
        })
        .unwrap()
        .id;
    let direct_id = u64::try_from(direct).unwrap();
    let quote = receive(&mut db, direct_id);
    let draft = db
        .save_draft(db.draft(direct).unwrap().version, DRAFT, Some(quote))
        .unwrap();
    let old_messages = db.page(direct, None, 10).unwrap();
    let preferences = db.conversation_preferences(direct).unwrap();

    let mut window = Window::open(&path, ThemeChoice::Light);
    window.click(DIRECT, Area::Sidebar);
    window.wait(|frame| {
        frame.selected().is_some_and(|chat| {
            chat.id == direct_id
                && chat.draft == DRAFT
                && chat.reply_to == Some(u64::try_from(quote).unwrap())
        })
    });
    assert!(!timeline::find_open(&window.ctx, direct_id));
    let selection = selection_generation(&window.ctx);

    open_roster(&mut window, GROUP);
    open_info(&mut window);
    window.wait_label(OLD_NOTE, INFO);
    let title_editor = begin_edit(&mut window);
    type_over(&mut window, RENAMED);
    assert_eq!(focused_text_editor(&window), title_editor);
    // Clicking a coincident preview or underlay could not yield the checked
    // second TextEdit focus or replace its actual on-screen value.
    window.click(OLD_NOTE, INFO);
    let description_editor = focused_text_editor(&window);
    assert_ne!(description_editor, title_editor);
    type_over(&mut window, SAVED_NOTE);
    assert_eq!(focused_text_editor(&window), description_editor);
    held_enter(&mut window);
    window.key(Key::F, Modifiers::COMMAND);
    window.key(Key::Tab, Modifiers::CTRL);
    window.frame(
        vec![],
        vec![DroppedFile {
            path: Some(png_path),
            ..Default::default()
        }],
        false,
    );
    actor_barrier(&window, group);
    window.wait_label("Save group info", INFO);
    assert_eq!(
        db.fixture_group_info(group, local_slot).unwrap().stamp,
        old_info.stamp
    );
    assert_eq!(window.selected_id(), Some(direct_id));
    assert_eq!(selection_generation(&window.ctx), selection);
    assert!(!timeline::find_open(&window.ctx, direct_id));
    assert!(window.text("PNG attachment", Area::Any).is_none());
    assert!(window.text("Queue PNG locally", Area::Any).is_none());
    assert!(!window.app.durable.as_ref().unwrap().has_media_draft());
    assert_eq!(db.draft(direct).unwrap(), draft);
    assert_eq!(db.page(direct, None, 10).unwrap(), old_messages);

    window.click("Save group info", INFO);
    window.wait_label("Group info saved locally.", INFO);
    let saved = db.fixture_group_info(group, local_slot).unwrap();
    assert_ne!(saved.stamp, old_info.stamp);
    assert_eq!(saved.title, RENAMED);
    assert_eq!(saved.description.as_deref(), Some(SAVED_NOTE));
    assert!(db.fixture_group_info(group, actor(99)).is_err());
    let new_roster = db.fixture_group(group, local_slot).unwrap();
    assert_eq!(new_roster.label, RENAMED);
    assert_eq!(new_roster.revision, roster.revision);
    assert_eq!(new_roster.members, roster.members);
    assert_eq!(window.selected_id(), Some(direct_id));
    assert_eq!(selection_generation(&window.ctx), selection);
    assert_eq!(db.draft(direct).unwrap(), draft);
    assert_eq!(db.conversation_preferences(direct).unwrap(), preferences);
    assert!(db.page(group, None, 10).unwrap().is_empty());
    assert!(matches!(
        db.cast_fixture_poll_vote(local_slot, ballot, &[FixtureOptionId::new(1).unwrap()], 12),
        Ok(FixtureVoteOutcome::Replaced(_))
    ));
    assert!(
        db.search_messages(SearchText {
            query: SAVED_NOTE,
            conversation: None,
            before: None,
            limit: 5,
        })
        .unwrap()
        .rows
        .is_empty()
    );

    window.click("Close", INFO);
    window.key(Key::F, Modifiers::COMMAND);
    window.wait_label("Find in chat", Area::Workspace);
    assert!(timeline::find_open(&window.ctx, direct_id));
    window.clean_close();
    let mut restarted = Window::open(&path, ThemeChoice::Dark);
    restarted.wait_label(RENAMED, Area::Sidebar);
    assert_eq!(restarted.selected_id(), None);
    assert!(restarted.text(SAVED_NOTE, Area::Any).is_none());
    open_roster(&mut restarted, RENAMED);
    open_info(&mut restarted);
    restarted.wait_label(SAVED_NOTE, INFO);
    begin_edit(&mut restarted);
    restarted.click("Clear description", INFO);
    restarted.wait_label("Keep saved description", INFO);
    actor_barrier(&restarted, group);
    assert_eq!(
        db.fixture_group_info(group, local_slot)
            .unwrap()
            .description
            .as_deref(),
        Some(SAVED_NOTE)
    );
    restarted.click("Save group info", INFO);
    restarted.wait_label("Group info saved locally.", INFO);
    restarted.clean_close();
    let fresh = Store::open(&path)
        .unwrap()
        .fixture_group_info(group, local_slot)
        .unwrap();
    assert_eq!((fresh.title.as_str(), fresh.description), (RENAMED, None));
}

#[test]
fn demoted_local_slot_cannot_save_a_previously_reviewed_group_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("group-info-demotion");
    let mut db = init(&path);
    let owner = actor(2);
    let current = actor(1);
    let created = db.create_allocated_fixture_group(GROUP, owner).unwrap();
    let group = created.conversation();
    db.change_fixture_group(owner, created, FixtureGroupChange::Add(current))
        .unwrap();
    choose_role(&mut db, group, owner, FixtureRole::Admin);
    let mut window = Window::open(&path, ThemeChoice::Dark);
    open_roster(&mut window, GROUP);
    open_info(&mut window);
    begin_edit(&mut window);
    type_over(&mut window, "Former admin draft");
    // On-screen admin review is old before sending the explicit Save.
    choose_role(&mut db, group, owner, FixtureRole::Member);
    window.click("Save group info", INFO);
    window.wait_label(REJECTED, INFO);
    actor_barrier(&window, group);
    assert_eq!(db.fixture_group_info(group, owner).unwrap().title, GROUP);
    assert_eq!(window.selected_id(), None);
    window.click("Check saved group info", INFO);
    window.wait_label("Read-only for this local slot.", INFO);
    assert!(window.text("Edit group info", INFO).is_none());
    assert!(window.text("Save group info", INFO).is_none());

    let member = db.fixture_group_info(group, current).unwrap();
    assert_eq!(member.role, FixtureRole::Member);
    assert!(member.edit.is_none());
    assert_eq!(member.description, None);
}

#[test]
fn typed_info_and_newer_title_win_over_the_already_displayed_old_roster() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("group-info-older-roster");
    let mut db = init(&path);
    let owner = actor(1);
    let group = db
        .create_allocated_fixture_group(GROUP, owner)
        .unwrap()
        .conversation();
    let mut window = Window::open(&path, ThemeChoice::Light);
    open_roster(&mut window, GROUP);
    window.wait_label(GROUP, INFO);
    set_info(
        &mut db,
        group,
        owner,
        GroupInfoPatch {
            title: GroupTitle::Set(RENAMED),
            description: GroupDescription::Set(SAVED_NOTE),
        },
    );
    open_info(&mut window);
    window.wait_label(RENAMED, INFO);
    window.wait_label(SAVED_NOTE, INFO);
    window.click("Back to roster", INFO);
    window.wait_label("Open conversation", INFO);
    window.wait_label(RENAMED, INFO);
    assert!(window.text(GROUP, INFO).is_none());

    // Now delay a genuinely on-screen edit across a newer metadata version.
    open_info(&mut window);
    begin_edit(&mut window);
    type_over(&mut window, "An outdated editor");
    const NEWEST: &str = "Newest saved title";
    set_info(
        &mut db,
        group,
        owner,
        GroupInfoPatch {
            title: GroupTitle::Set(NEWEST),
            description: GroupDescription::Keep,
        },
    );
    window.click("Save group info", INFO);
    window.wait_label(REJECTED, INFO);
    window.click("Check saved group info", INFO);
    window.wait_label(NEWEST, INFO);
    window.wait_label(SAVED_NOTE, INFO);
    assert!(window.text("An outdated editor", INFO).is_none());
    window.click("Back to roster", INFO);
    window.wait_label("Open conversation", INFO);
    window.wait_label(NEWEST, INFO);
    assert!(window.text(RENAMED, INFO).is_none());
    assert_eq!(window.selected_id(), None);
    let rows = db.list_conversations(Filter::Groups, None, 4).unwrap().rows;
    assert_eq!((rows[0].id, rows[0].label.as_str()), (group, NEWEST));
}

#[test]
fn ordinary_sqlite_preview_still_opens_real_roster_without_workspace_group_info() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seeded-sqlite-preview");
    drop(Studio::open_durable(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    let group = db
        .create_allocated_fixture_group(GROUP, actor(1))
        .unwrap()
        .conversation();
    let mut window = Window::with_app(Studio::open_durable(&path).unwrap(), ThemeChoice::Dark);
    window.wait_label("SQLite preview · Delivery off", Area::Any);
    open_roster(&mut window, GROUP);
    window.wait_label("Local polls", INFO);
    assert!(window.text("Group info", INFO).is_none());
    assert!(window.text("Edit group info", INFO).is_none());
    assert_eq!(db.fixture_group(group, actor(1)).unwrap().label, GROUP);
}
