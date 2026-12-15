//! Feed real pointer and text events into the same Studio frame as eframe.
use super::*;
use crate::shell::{Studio, ThemeChoice};
use eframe::egui::{Event, PointerButton, Pos2, RawInput, Rect, Shape, vec2};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use wasabi_backend::Store;

struct Window {
    app: Studio,
    ctx: Context,
    output: egui::FullOutput,
    size: egui::Vec2,
}
impl Window {
    fn open(path: &Path, dark: bool, width: f32) -> Self {
        let mut app = Studio::open_durable(path).unwrap();
        app.model.dark = dark;
        app.set_theme(if dark {
            ThemeChoice::Dark
        } else {
            ThemeChoice::Light
        });
        let mut w = Self {
            app,
            ctx: Context::default(),
            output: egui::FullOutput::default(),
            size: vec2(width, 800.0),
        };
        w.frame(Vec::new());
        w
    }
    fn frame(&mut self, events: Vec<Event>) {
        self.output = self.ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                events,
                ..RawInput::default()
            },
            |ctx| self.app.show(ctx),
        );
    }
    fn position(&self, label: &str) -> Option<Pos2> {
        self.position_left_of(label, f32::INFINITY)
    }
    fn position_left_of(&self, label: &str, max_x: f32) -> Option<Pos2> {
        fn locate(shape: &Shape, label: &str, clip: Rect, max_x: f32) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if text.galley.text() == label => {
                    let center = text.pos + text.galley.size() * 0.5;
                    (center.x < max_x && clip.contains(center)).then_some(center)
                }
                Shape::Vec(items) => items
                    .iter()
                    .find_map(|shape| locate(shape, label, clip, max_x)),
                _ => None,
            }
        }
        self.output
            .shapes
            .iter()
            .rev()
            .find_map(|shape| locate(&shape.shape, label, shape.clip_rect, max_x))
    }
    fn wait_for(&mut self, label: &str) {
        let until = Instant::now() + Duration::from_secs(5);
        while self.position(label).is_none() {
            if Instant::now() >= until {
                let mut labels = Vec::new();
                fn inspect(shape: &Shape, clip: Rect, out: &mut Vec<String>) {
                    match shape {
                        Shape::Text(t) => {
                            out.push(format!("{} {:?} {:?}", t.galley.text(), t.pos, clip))
                        }
                        Shape::Vec(v) => v.iter().for_each(|shape| inspect(shape, clip, out)),
                        _ => {}
                    }
                }
                for shape in &self.output.shapes {
                    inspect(&shape.shape, shape.clip_rect, &mut labels);
                }
                panic!("label not visible {label}: {}", labels.join(" | "));
            }
            self.frame(Vec::new());
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn click(&mut self, label: &str) {
        self.wait_for(label);
        let pos = self.position(label).unwrap();
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.frame(Vec::new());
    }
    fn text(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.into())]);
    }
    fn begin(&mut self, label: &str) -> u64 {
        self.click("Local groups");
        self.click("New local group");
        self.click("For example: Weekend plan");
        self.text(label);
        self.click("Create group");
        self.wait_for("Local group created.");
        self.wait_for("Slot 1 · You");
        self.app
            .model
            .chats
            .iter()
            .find(|chat| chat.group && chat.name == label)
            .unwrap()
            .id
    }
    fn add_slot(&mut self, slot: &str) {
        self.click("Fixture slot");
        self.text(slot);
        self.click("Add slot");
        self.click("Confirm roster change");
    }
}

#[test]
fn real_light_group_flow_creates_manages_filters_and_reopens() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("light-fixture");
    let mut window = Window::open(&profile, false, 1280.0);
    assert!(window.app.model.chats.iter().all(|chat| !chat.group));
    let id = window.begin("Local photo club");
    window.click("Manage slot 1");
    window.wait_for("Keep at least one owner.");
    window.click("Remove slot"); // disabled for the sole owner
    assert!(window.position("Confirm roster change").is_none());
    window.add_slot("2");
    window.wait_for("Slot 2");
    window.click("Manage slot 2");
    window.click("Make owner");
    window.click("Confirm roster change");
    window.wait_for("Roster saved locally.");
    window.wait_for("Slot 2");
    window.click("Open conversation");
    assert_eq!(window.app.model.active, id);
    window.click("Groups");
    assert!(window.position_left_of("Local photo club", 400.0).is_some());
    drop(window);

    let store = Store::open(&profile).unwrap();
    let roster = store.fixture_group(id as i64, viewer()).unwrap();
    assert_eq!(roster.members.len(), 2);
    assert!(
        roster
            .members
            .iter()
            .all(|row| row.role == FixtureRole::Owner)
    );
    assert_eq!(
        store
            .list_conversations(Filter::Groups, None, 20)
            .unwrap()
            .rows[0]
            .id,
        id as i64
    );
    drop(store);
    let mut reopened = Window::open(&profile, false, 1280.0);
    reopened.click("Groups");
    reopened.wait_for("Local photo club");
    assert_eq!(
        reopened
            .app
            .model
            .chats
            .iter()
            .filter(|chat| chat.group)
            .count(),
        1
    );
}

#[test]
fn dark_roster_conflict_refreshes_and_another_profile_does_not_see_the_group() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("dark-fixture");
    let mut window = Window::open(&profile, true, 1280.0);
    assert!(window.ctx.style().visuals.dark_mode);
    let id = window.begin("Evening fixture team");
    let mut other_connection = Store::open(&profile).unwrap();
    let saved = other_connection.fixture_group(id as i64, viewer()).unwrap();
    assert_eq!(
        other_connection.change_fixture_group(viewer(), saved.revision, Change::Remove(viewer())),
        Err(FixtureGroupError::LastOwner)
    );
    other_connection
        .change_fixture_group(
            viewer(),
            saved.revision,
            Change::Add(FixtureActorId::new(3).unwrap()),
        )
        .unwrap();
    window.add_slot("2");
    window.wait_for("The roster changed elsewhere. Review the updated roster before trying again.");
    window.wait_for("Slot 3");
    assert!(window.position("Slot 2").is_none());
    assert_eq!(
        other_connection
            .fixture_group(id as i64, viewer())
            .unwrap()
            .members
            .len(),
        2
    );
    drop(other_connection);
    window.click("Manage slot 3");
    window.click("Remove slot");
    window.click("Confirm roster change");
    window.wait_for("Roster saved locally.");
    assert!(window.position("Slot 3").is_none());
    drop(window);
    let mut compact = Window::open(&profile, true, 620.0);
    compact.click("Local groups");
    compact.click("Evening fixture team");
    compact.wait_for("Slot 1 · You");
    assert!(compact.position("Slot 3").is_none());

    let separate = root.path().join("second-private-fixture");
    let mut empty = Window::open(&separate, true, 1280.0);
    empty.click("Local groups");
    empty.wait_for("No saved fixture groups yet.");
    assert!(empty.app.model.chats.iter().all(|chat| !chat.group));
}

const POLL_CLOCK: i64 = 100_000;

fn poll_clock(window: &mut Window, now: i64) {
    window.ctx.data_mut(|data| {
        data.insert_temp(egui::Id::new((MODAL, "poll-test-clock")), now);
    });
    window.frame(Vec::new());
}

fn create_poll(window: &mut Window, question: &str, multi: bool) {
    window.click("New poll");
    for (hint, text) in [
        ("Ask the group", question),
        ("Option 1", "Photo walk"),
        ("Option 2", "Sketch meetup"),
    ] {
        window.click(hint);
        window.text(text);
    }
    if multi {
        window.click("Choose several");
    }
    window.click("Create poll");
    window.wait_for("Poll saved locally.");
    window.wait_for(question);
    window.wait_for("Voting open · 0 of 2 current slots voted");
}

#[test]
fn studio_light_local_poll_lists_creates_votes_closes_and_reopens_without_message_rows() {
    use wasabi_backend::group_polls::{FixtureOptionId, FixturePollState};

    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("light-poll");
    let mut window = Window::open(&profile, false, 1280.0);
    poll_clock(&mut window, POLL_CLOCK);
    let group = window.begin("Saturday crew");
    window.add_slot("2");
    window.wait_for("Slot 2");
    let mut check = Store::open(&profile).unwrap();
    let draft = check.draft(group as i64).unwrap();
    let saved_draft = check
        .save_draft(draft.version, "unsent fixture note", None)
        .unwrap();
    window.click("Local polls");
    window.wait_for("No polls have been saved for this group.");
    create_poll(&mut window, "What should we do?", false);
    let poll = check
        .fixture_poll_page(group as i64, viewer(), POLL_CLOCK, None, 4)
        .unwrap()
        .rows[0]
        .scope;

    window.click("Photo walk");
    window.click("Save vote");
    window.wait_for("Vote saved locally.");
    window.wait_for("Voting open · 1 of 2 current slots voted");
    window.click("Sketch meetup");
    window.click("Save vote");
    let until = Instant::now() + Duration::from_secs(5);
    let updated = loop {
        let saved = check.fixture_poll(poll, viewer(), POLL_CLOCK).unwrap();
        if saved.revision.number() == 2 {
            break saved;
        }
        assert!(
            Instant::now() < until,
            "replacement did not reach the local ledger"
        );
        window.frame(Vec::new());
        thread::sleep(Duration::from_millis(2));
    };
    // The database write, its UI acknowledgement, and the new view read
    // settle separately. The voter count did not change, so it can still be
    // rendered from the first vote while Close is temporarily disabled.
    window.wait_for("Vote saved locally.");
    window.wait_for("Voting open · 1 of 2 current slots voted");
    assert_eq!(updated.own_selection, [FixtureOptionId::new(2).unwrap()]);
    assert_eq!(
        updated.options.iter().map(|o| o.votes).collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(updated.revision.number(), 2);

    window.click("Close poll");
    window.wait_for("Close voting for every local slot?");
    window.click("Keep voting open");
    assert_eq!(
        check
            .fixture_poll(poll, viewer(), POLL_CLOCK)
            .unwrap()
            .state,
        FixturePollState::Open
    );
    window.click("Close poll");
    window.click("Confirm close poll");
    window.wait_for("Poll closed locally.");
    window.wait_for("Closed · 1 of 2 current slots voted");
    window.wait_for("Your choice");
    assert!(window.position("Save vote").is_none());
    window.click("Back to polls");
    window.click("What should we do?");
    window.wait_for("Closed · 1 of 2 current slots voted");
    assert_eq!(check.draft(group as i64).unwrap(), saved_draft);
    assert!(check.page(group as i64, None, 10).unwrap().is_empty());
    drop(check);
    drop(window);

    let mut reopened = Window::open(&profile, false, 1280.0);
    poll_clock(&mut reopened, POLL_CLOCK);
    reopened.click("Local groups");
    reopened.click("Saturday crew");
    reopened.wait_for("Slot 2");
    reopened.click("Local polls");
    reopened.click("What should we do?");
    reopened.wait_for("Closed · 1 of 2 current slots voted");

    let mut unrelated = Window::open(&root.path().join("empty-poll-profile"), false, 1280.0);
    unrelated.click("Local groups");
    unrelated.wait_for("No saved fixture groups yet.");
    assert!(unrelated.position("What should we do?").is_none());
}

#[test]
fn studio_dark_multi_vote_refreshes_stale_roster_and_updates_at_local_cutoff() {
    use wasabi_backend::group_polls::{FixtureOptionId, FixturePollState};

    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("dark-poll");
    let mut window = Window::open(&profile, true, 1280.0);
    poll_clock(&mut window, POLL_CLOCK);
    let group = window.begin("Evening art friends");
    window.add_slot("2");
    window.wait_for("Slot 2");
    window.click("Local polls");
    window.wait_for("No polls have been saved for this group.");
    create_poll(&mut window, "Pick an evening activity", true);

    let mut check = Store::open(&profile).unwrap();
    let scope = check
        .fixture_poll_page(group as i64, viewer(), POLL_CLOCK, None, 4)
        .unwrap()
        .rows[0]
        .scope;
    let revision = check
        .fixture_group(group as i64, viewer())
        .unwrap()
        .revision;
    check
        .change_fixture_group(
            viewer(),
            revision,
            Change::Add(FixtureActorId::new(3).unwrap()),
        )
        .unwrap();
    window.click("Photo walk");
    window.click("Sketch meetup");
    window.click("Save vote");
    window.wait_for("The roster or vote changed. Review the saved choices before voting again.");
    window.wait_for("Voting open · 0 of 3 current slots voted");
    assert_eq!(
        check
            .fixture_poll(scope, viewer(), POLL_CLOCK)
            .unwrap()
            .voters,
        0
    );
    window.click("Photo walk");
    window.click("Sketch meetup");
    window.click("Save vote");
    window.wait_for("Voting open · 1 of 3 current slots voted");

    let detail = check.fixture_poll(scope, viewer(), POLL_CLOCK).unwrap();
    assert_eq!(
        detail.own_selection,
        [
            FixtureOptionId::new(1).unwrap(),
            FixtureOptionId::new(2).unwrap()
        ]
    );
    let cutoff = detail.cutoff_ms;
    poll_clock(&mut window, cutoff);
    window.wait_for("Voting ended · 1 of 3 current slots voted");
    assert!(window.position("Save vote").is_none());
    // Displaying the deadline state is a read, not a seal or a silent close.
    assert_eq!(
        check
            .fixture_poll(scope, viewer(), cutoff - 1)
            .unwrap()
            .state,
        FixturePollState::Open
    );
}

#[test]
fn studio_poll_refresh_clears_results_after_roster_access_is_removed() {
    use wasabi_backend::group_polls::{FixturePollMode, NewFixturePoll};

    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("revoked-poll");
    let mut window = Window::open(&profile, true, 1280.0);
    poll_clock(&mut window, POLL_CLOCK);
    let group = window.begin("Access test group") as i64;
    window.add_slot("2");
    window.wait_for("Slot 2");
    let mut other = Store::open(&profile).unwrap();
    let other_owner = FixtureActorId::new(2).unwrap();
    let revision = other.fixture_group(group, viewer()).unwrap().revision;
    other
        .change_fixture_group(
            viewer(),
            revision,
            Change::SetRole {
                member: other_owner,
                role: FixtureRole::Owner,
            },
        )
        .unwrap();
    let poll = other
        .create_fixture_poll(
            viewer(),
            NewFixturePoll {
                conversation: group,
                question: "Scope demonstration",
                options: &["First", "Second"],
                mode: FixturePollMode::Single,
                now_ms: POLL_CLOCK,
                cutoff_ms: POLL_CLOCK + 100,
            },
        )
        .unwrap();
    window.click("Local polls");
    window.click("Scope demonstration");
    window.wait_for("First");
    let revision = other.fixture_group(group, other_owner).unwrap().revision;
    other
        .change_fixture_group(other_owner, revision, Change::Remove(viewer()))
        .unwrap();
    window.click("Refresh results");
    window.wait_for("This fixture slot no longer has access to these polls.");
    assert!(window.position("Scope demonstration").is_none());
    assert!(window.position("First").is_none());
    assert!(window.position("Save vote").is_none());
    assert_eq!(
        other
            .fixture_poll(poll, other_owner, POLL_CLOCK)
            .unwrap()
            .voters,
        0
    );
}
