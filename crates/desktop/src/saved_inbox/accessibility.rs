//! Offscreen test of the real navigator and an actor-issued local selection.
//! The writer only exposes two owned saved rows; any message read or write
//! would fail the fixture. No startup adapters, credentials or store paths.
use gpui::{AppContext, Subscription, TestAppContext, WindowHandle, size};
use wasabi_application::{
    inbound::{self, Committed, CurrentWindow, EligibleText, InboundStore, ReceivedPage},
    local_workspace::{LocalWorkspace, LocalWorkspaceWriter},
    outbox,
    saved_inbox::{
        self, SavedInboxStore, SavedListQuery, SavedRouteCheck, SavedRoutePage, StoredDirectRoute,
    },
    session::LinkOwner,
};
use wasabi_domain::{
    AccountId, ChatId, LinkGeneration, Scope,
    inbound::{AuthorId, DirectRoute},
};

use super::*;

struct OwnedWriter {
    owner: LinkOwner,
    rows: Vec<DirectRoute>,
}

impl LocalWorkspaceWriter for OwnedWriter {
    fn exact_owner(&self) -> LinkOwner {
        self.owner
    }

    fn recover_before_admit(&mut self) -> outbox::Result<()> {
        Ok(())
    }
}

impl SavedInboxStore for OwnedWriter {
    fn list_saved(&mut self, query: SavedListQuery) -> saved_inbox::Result<SavedRoutePage> {
        assert!(query.owner() == self.owner);
        assert!(query.after().is_none());
        Ok(SavedRoutePage {
            rows: self
                .rows
                .iter()
                .copied()
                .enumerate()
                .map(|(index, route)| StoredDirectRoute {
                    route,
                    last_saved_ms: 1_735_689_600_000 + index as i64 * 60_000,
                })
                .collect(),
            next_after: None,
        })
    }

    fn still_saved(&mut self, check: SavedRouteCheck) -> saved_inbox::Result<bool> {
        Ok(self.rows.contains(&check.route()))
    }
}

impl InboundStore for OwnedWriter {
    fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
        unreachable!("opening a saved choice must not write a message")
    }

    fn read_current(&mut self, _: CurrentWindow) -> inbound::Result<ReceivedPage> {
        unreachable!("this navigator does not load any message bodies")
    }
}

fn route(owner: LinkOwner, n: u8) -> DirectRoute {
    DirectRoute::new(
        Scope {
            account: owner.account,
            generation: owner.generation,
            chat: ChatId::new([n; 16]).unwrap(),
        },
        AuthorId::new([21; 16]).unwrap(),
        AuthorId::new([22; 16]).unwrap(),
    )
    .unwrap()
}

struct WindowFixture {
    list: Entity<SavedInboxNavigator>,
    events: Vec<InboxRequest>,
    _subscription: Subscription,
}

impl Render for WindowFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.list.clone())
    }
}

fn mount(
    cx: &mut TestAppContext,
    displayed: DesktopAccount,
    receipt: AcceptedInboxPage,
) -> WindowHandle<WindowFixture> {
    cx.open_window(size(px(320.), px(400.)), move |window, cx| {
        let list = SavedInboxNavigator::open(receipt, displayed, window, cx).unwrap();
        let subscription = cx.subscribe(&list, |host: &mut WindowFixture, _, event, _| {
            host.events.push(event.clone());
        });
        WindowFixture {
            list,
            events: Vec::new(),
            _subscription: subscription,
        }
    })
}

fn paint(cx: &mut TestAppContext, handle: WindowHandle<WindowFixture>) {
    cx.run_until_parked();
    // Window drawing renders the root entity, so don't hold a typed
    // WindowFixture update borrow while asking GPUI to draw it.
    cx.update_window(handle.into(), |_, window, app| window.draw(app).clear(app))
        .unwrap();
}

#[gpui::test]
fn focused_inbox_opens_only_exact_choices_and_back_cancels_without_losing_rows(
    cx: &mut TestAppContext,
) {
    let owner = LinkOwner {
        account: AccountId::new([1; 16]).unwrap(),
        generation: LinkGeneration::new(7).unwrap(),
    };
    let displayed = DesktopAccount {
        account: owner.account,
        generation: owner.generation,
    };
    let mut actor = LocalWorkspace::new(owner);
    actor
        .admit_opened(OwnedWriter {
            owner,
            rows: vec![route(owner, 3), route(owner, 4)],
        })
        .unwrap();
    let raw = actor.list_inbox(None).unwrap();
    let first_choice = raw.rows()[0].choice().unwrap().clone();
    let second_choice = raw.rows()[1].choice().unwrap().clone();
    let window = mount(cx, displayed, actor.accept_inbox_owned(raw).unwrap());
    window
        .update(cx, |host, window, cx| {
            assert!(host.list.update(cx, |list, cx| list.focus_rows(window, cx)));
        })
        .unwrap();
    paint(cx, window);

    // Navigation highlights only; it cannot open a conversation.
    cx.simulate_keystrokes(window.into(), "end up down home");
    window
        .update(cx, |host, _, cx| {
            assert!(host.events.is_empty());
            assert_eq!(host.list.read(cx).active, Some(0));
        })
        .unwrap();
    cx.simulate_keystrokes(window.into(), "enter enter");
    let canceled = window
        .update(cx, |host, _, cx| {
            assert_eq!(host.events.len(), 1);
            let request = host.events.pop().unwrap();
            assert!(
                matches!(&request.action, InboxAction::Open(choice) if *choice == first_choice)
            );
            host.list.update(cx, |list, cx| {
                assert!(list.matches_pending(request.id));
                assert!(list.cancel(request.id, cx));
                assert!(!list.matches_pending(request.id));
                assert!(list.is_current());
                assert_eq!(list.active, Some(0));
                assert!(list.opened.is_none());
                assert!(!list.failed);
            });
            request.id
        })
        .unwrap();

    // The still-live page can be focused again after Back. Old UI cookies
    // cannot cancel or finish the new exact Open, even in the same window.
    window
        .update(cx, |host, window, cx| {
            window.blur(cx);
            assert!(host.list.update(cx, |list, cx| list.focus_rows(window, cx)));
        })
        .unwrap();
    paint(cx, window);
    cx.simulate_keystrokes(window.into(), "end enter");
    let request = window
        .update(cx, |host, _, cx| {
            assert_eq!(host.events.len(), 1);
            let request = host.events.pop().unwrap();
            assert_ne!(request.id, canceled);
            host.list.update(cx, |list, cx| {
                assert!(!list.cancel(canceled, cx));
                assert!(!list.finish_open(canceled, cx));
                assert!(list.accepts_open(request.id));
            });
            request
        })
        .unwrap();
    let InboxAction::Open(actual) = request.action else {
        panic!("keyboard open did not carry a stored choice");
    };
    assert_eq!(actual, second_choice);
    let (ticket, visit) = actor
        .open_choice(&actual)
        .unwrap()
        .into_matching_choice(&second_choice)
        .unwrap();
    assert!(actor.accepts_mount(&ticket));
    assert_eq!(visit.scope(), route(owner, 4).scope());
    window
        .update(cx, |host, _, cx| {
            host.list.update(cx, |list, cx| {
                assert!(list.finish_open(request.id, cx));
                assert_eq!(list.opened.as_ref(), Some(&second_choice));
                assert!(!list.matches_pending(request.id));
            });
        })
        .unwrap();

    actor.lock();
    assert!(!visit.is_current());
    assert!(!actor.accepts_mount(&ticket));
    window
        .update(cx, |host, window, cx| {
            window.blur(cx);
            assert!(!host.list.update(cx, |list, cx| list.focus_rows(window, cx)));
        })
        .unwrap();
    paint(cx, window);
    cx.simulate_keystrokes(window.into(), "home enter");
    window
        .update(cx, |host, _, cx| {
            assert!(host.events.is_empty());
            assert!(!host.list.read(cx).is_current());
        })
        .unwrap();

    // Reopening the same account does not revive the old navigator, and
    // an exact authorized empty page gives no phantom row to focus or open.
    actor
        .admit_opened(OwnedWriter {
            owner,
            rows: Vec::new(),
        })
        .unwrap();
    let raw = actor.list_inbox(None).unwrap();
    let empty = mount(cx, displayed, actor.accept_inbox_owned(raw).unwrap());
    empty
        .update(cx, |host, window, cx| {
            assert!(host.list.read(cx).is_current());
            assert!(!host.list.update(cx, |list, cx| list.focus_rows(window, cx)));
        })
        .unwrap();
    cx.simulate_keystrokes(empty.into(), "end enter");
    empty
        .update(cx, |host, _, _| assert!(host.events.is_empty()))
        .unwrap();
    window
        .update(cx, |host, _, cx| assert!(!host.list.read(cx).is_current()))
        .unwrap();
}
