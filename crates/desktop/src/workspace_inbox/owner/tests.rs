use std::{
    future::Future,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context as PollContext, Poll, Wake, Waker},
    time::{Duration, Instant},
};

use gpui::{
    AppContext, KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput, TestAppContext, px, size,
};
use wasabi_application::{
    inbound::{self, Committed, CurrentWindow, EligibleText, InboundStore, ReceivedPage},
    outbox,
    saved_inbox::{self, SavedInboxStore, SavedListQuery, SavedRouteCheck, SavedRoutePage},
    session::LinkOwner,
};
use wasabi_domain::{AccountId, LinkGeneration};

use super::*;

struct OwnedEmpty {
    exact: LinkOwner,
    released: Arc<AtomicBool>,
}

impl Drop for OwnedEmpty {
    fn drop(&mut self) {
        self.released.store(true, Ordering::SeqCst);
    }
}

impl LocalWorkspaceWriter for OwnedEmpty {
    fn exact_owner(&self) -> LinkOwner {
        self.exact
    }

    fn recover_before_admit(&mut self) -> outbox::Result<()> {
        Ok(())
    }
}

impl SavedInboxStore for OwnedEmpty {
    fn list_saved(&mut self, query: SavedListQuery) -> saved_inbox::Result<SavedRoutePage> {
        assert!(query.owner() == self.exact && query.after().is_none());
        Ok(SavedRoutePage {
            rows: Vec::new(),
            next_after: None,
        })
    }

    fn still_saved(&mut self, _: SavedRouteCheck) -> saved_inbox::Result<bool> {
        panic!("initial inbox read may not select a row")
    }
}

impl InboundStore for OwnedEmpty {
    fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
        panic!("an initial view may not store a message")
    }

    fn read_current(&mut self, _: CurrentWindow) -> inbound::Result<ReceivedPage> {
        panic!("an initial view may not read a thread")
    }
}

fn fixture() -> (LocalWorkspaceOwner, DesktopAccount, Arc<AtomicBool>) {
    let owner = LinkOwner {
        account: AccountId::new([15; 16]).unwrap(),
        generation: LinkGeneration::new(3).unwrap(),
    };
    let account = DesktopAccount {
        account: owner.account,
        generation: owner.generation,
    };
    let released = Arc::new(AtomicBool::new(false));
    let mut admitted = LocalWorkspace::new(owner);
    admitted
        .admit_opened(OwnedEmpty {
            exact: owner,
            released: released.clone(),
        })
        .unwrap();
    (
        LocalWorkspaceOwner::start_read_only(admitted).unwrap(),
        account,
        released,
    )
}

struct WakeFixture(thread::Thread);

impl Wake for WakeFixture {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

// No executor or display is needed. Only this fixture's one local owner
// thread can resolve the pending reply.
fn await_fixture<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let wake = Waker::from(Arc::new(WakeFixture(thread::current())));
    let mut cx = PollContext::from_waker(&wake);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Poll::Ready(done) = future.as_mut().poll(&mut cx) {
            return done;
        }
        let time = deadline.saturating_duration_since(Instant::now());
        assert!(!time.is_zero(), "owned local workspace did not reply");
        thread::park_timeout(time);
    }
}

#[test]
fn owner_prepares_one_genuine_empty_page_before_releasing_the_writer() {
    let (mut owner, account, released) = fixture();
    let opened = await_fixture(owner.prepare_inbox(account)).unwrap();
    let snapshot = opened.snapshot().unwrap();
    assert!(snapshot.access == DesktopAccess::EmptyInbox { account });
    assert!(opened.page.matches_displayed(account) && opened.page.rows().is_empty());
    assert!(await_fixture(owner.prepare_inbox(account)).is_none());
    assert!(!released.load(Ordering::SeqCst));
    owner.join_after_stop().unwrap();
    assert!(released.load(Ordering::SeqCst));
    assert!(opened.snapshot().is_none());
}

#[test]
fn terminal_stop_rejects_a_prepared_page_even_before_the_window_mounts() {
    let (mut owner, account, released) = fixture();
    let opened = await_fixture(owner.prepare_inbox(account)).unwrap();
    owner.request_stop();
    assert!(opened.snapshot().is_none());
    assert!(await_fixture(owner.prepare_inbox(account)).is_none());
    owner.join_after_stop().unwrap();
    assert!(released.load(Ordering::SeqCst));
}

#[gpui::test]
fn header_lock_refuses_other_and_stale_mounts_then_stops_only_its_owner(cx: &mut TestAppContext) {
    let (mut owner, account, released) = fixture();
    let (mut other, same_account, other_released) = fixture();
    assert!(account == same_account);
    let opened = await_fixture(owner.prepare_inbox(account)).unwrap();
    let other_opened = await_fixture(other.prepare_inbox(account)).unwrap();
    let snapshot = opened.snapshot().unwrap();

    let displayed = cx.open_window(size(px(400.), px(460.)), |_, _| {
        WorkspaceView::new(snapshot)
    });
    let lock = displayed
        .update(cx, |view, window, cx| {
            assert!(view.capture_mounted_lock(window, cx).is_none());
            assert!(opened.mount(view, window, cx));
            assert!(!other.lock_mounted(view, cx));
            view.capture_mounted_lock(window, cx).unwrap()
        })
        .unwrap();
    let competing = cx.open_window(size(px(400.), px(460.)), |_, _| {
        WorkspaceView::new(snapshot)
    });
    competing
        .update(cx, |view, window, cx| {
            assert!(other_opened.mount(view, window, cx));
            assert!(view.capture_mounted_lock(window, cx).is_some());
            assert!(!view.activate_mounted_lock(&lock, window, cx));
            assert!(view.snapshot == snapshot);
        })
        .unwrap();
    assert!(!owner.stop.is_requested() && !other.stop.is_requested());

    displayed
        .update(cx, |view, window, cx| {
            assert!(view.activate_mounted_lock(&lock, window, cx));
            assert!(
                view.snapshot.access
                    == DesktopAccess::VaultLocked {
                        account: Some(account),
                    }
            );
            assert!(view.saved_inbox.is_none() && view.saved_thread.is_none());
            assert!(view.saved_draft.is_none() && view.saved_selection.is_none());
            assert!(view.capture_mounted_lock(window, cx).is_none());
            assert!(!view.activate_mounted_lock(&lock, window, cx));
        })
        .unwrap();
    assert!(owner.stop.is_requested());
    assert!(!other.stop.is_requested() && !other_released.load(Ordering::SeqCst));
    owner.join_after_stop().unwrap();
    assert!(released.load(Ordering::SeqCst));
    other.join_after_stop().unwrap();
    assert!(other_released.load(Ordering::SeqCst));
}

#[gpui::test]
fn tab_reaches_the_real_lock_control_without_consuming_other_chords(cx: &mut TestAppContext) {
    let (mut owner, account, _) = fixture();
    let opened = await_fixture(owner.prepare_inbox(account)).unwrap();
    let snapshot = opened.snapshot().unwrap();
    let root = cx.open_window(size(px(400.), px(460.)), |_, _| {
        WorkspaceView::new(snapshot)
    });
    root.update(cx, |view, window, cx| {
        assert!(opened.mount(view, window, cx));
        window.activate_window();
    })
    .unwrap();
    cx.run_until_parked();

    let dispatch = |cx: &mut TestAppContext, key: &'static str, prefer_character_input| {
        let stroke = Keystroke::parse(key).unwrap();
        cx.update_window(root.into(), |_, window, app| {
            window.draw(app).clear(app);
            let prior_focus = window.focused(app);
            let result = window.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: stroke.clone(),
                    is_held: false,
                    prefer_character_input,
                }),
                app,
            );
            let unchanged_focus = window.focused(app) == prior_focus;
            window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: stroke }), app);
            (result.propagate, unchanged_focus)
        })
        .unwrap()
    };

    for (key, editor_input) in [
        ("ctrl-tab", false),
        ("alt-tab", false),
        ("super-tab", false),
        ("fn-tab", false),
        ("tab", true),
    ] {
        assert_eq!(dispatch(cx, key, editor_input), (true, true));
    }

    assert_eq!(dispatch(cx, "tab", false), (false, false));
    root.update(cx, |view, window, _| {
        assert!(
            view.saved_inbox
                .as_ref()
                .unwrap()
                .lock_focus
                .as_ref()
                .unwrap()
                .is_focused(window)
        );
    })
    .unwrap();
    root.update(cx, |view, window, cx| {
        view.keyboard_anchor.as_ref().unwrap().focus(window, cx);
    })
    .unwrap();
    assert_eq!(dispatch(cx, "shift-tab", false), (false, false));
    dispatch(cx, "enter", false);
    root.update(cx, |view, _, _| {
        assert!(
            view.snapshot.access
                == DesktopAccess::VaultLocked {
                    account: Some(account)
                }
        );
    })
    .unwrap();
    assert!(owner.stop.is_requested());
    owner.join_after_stop().unwrap();
}
