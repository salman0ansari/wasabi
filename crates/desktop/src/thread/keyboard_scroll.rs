//! Offscreen regression for keyboard movement in the actual saved list.
use std::cell::Cell;

use gpui::{AppContext, TestAppContext, WindowHandle, size};
use wasabi_application::{
    desktop_thread,
    inbound::{self, Committed, CurrentWindow, EligibleText, InboundStore},
    session::{LinkOwner, SessionGate},
};
use wasabi_domain::{
    AccountId, ChatId, DirectText, LinkGeneration, Scope,
    inbound::{AuthorId, DirectRoute},
};

use super::*;

const LOADED: i64 = 48;
const FIRST: i64 = 11;

struct OwnedRows {
    route: DirectRoute,
    reads: Rc<Cell<usize>>,
}

impl InboundStore for OwnedRows {
    fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
        unreachable!("timeline scrolling never writes anything")
    }

    fn read_current(&mut self, current: CurrentWindow) -> inbound::Result<ReceivedPage> {
        self.reads.set(self.reads.get() + 1);
        assert!(current.requires_saved_route());
        assert_eq!(current.route(), self.route);
        assert!(
            current.cursor().is_none(),
            "keyboard movement must not fetch an older page"
        );
        let rows = (FIRST..FIRST + LOADED)
            .map(|id| ReceivedRow {
                id: LocalMessageId::new(id).unwrap(),
                created_ms: id,
                body: DirectText::new(format!("Owned saved row {id}")).unwrap(),
            })
            .collect();
        Ok(ReceivedPage {
            rows,
            older: Some(
                PageCursor::new(
                    self.route,
                    LocalMessageId::new(FIRST + LOADED - 1).unwrap(),
                    FIRST,
                    LocalMessageId::new(FIRST).unwrap(),
                )
                .unwrap(),
            ),
        })
    }
}

struct ViewFixture(Entity<SavedThreadView>);

impl Render for ViewFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

fn paint(cx: &mut TestAppContext, handle: WindowHandle<ViewFixture>) {
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, app| window.draw(app).clear(app))
        .unwrap();
}

fn offset(cx: &mut TestAppContext, handle: WindowHandle<ViewFixture>) -> (usize, f32) {
    handle
        .update(cx, |view, _, cx| {
            let offset = view.0.read(cx).thread.state.logical_scroll_top();
            (offset.item_ix, offset.offset_in_item.as_f32())
        })
        .unwrap()
}

#[gpui::test]
fn focused_saved_timeline_keys_scroll_loaded_rows_without_fetching(cx: &mut TestAppContext) {
    let owner = LinkOwner {
        account: AccountId::new([1; 16]).unwrap(),
        generation: LinkGeneration::new(2).unwrap(),
    };
    let route = DirectRoute::new(
        Scope {
            account: owner.account,
            generation: owner.generation,
            chat: ChatId::new([3; 16]).unwrap(),
        },
        AuthorId::new([4; 16]).unwrap(),
        AuthorId::new([5; 16]).unwrap(),
    )
    .unwrap();
    let mut session = SessionGate::new(owner);
    session.unlock();
    let visit = SavedThreadVisit::open(&session, route).unwrap();
    let reads = Rc::new(Cell::new(0));
    let fixture = Rc::new(RefCell::new((
        session,
        OwnedRows {
            route,
            reads: reads.clone(),
        },
    )));
    let read: ReadSavedPage = Rc::new({
        let fixture = fixture.clone();
        move |request| {
            let fixture = fixture.clone();
            Box::pin(async move {
                let (session, rows) = &mut *fixture.borrow_mut();
                Some(desktop_thread::load_page(rows, session, request))
            })
        }
    });
    let window = cx.open_window(size(px(380.), px(320.)), |window, cx| {
        ViewFixture(SavedThreadView::open(visit, window, read, cx).unwrap())
    });
    paint(cx, window);
    window
        .update(cx, |view, window, cx| {
            let view = view.0.read(cx);
            assert_eq!(view.thread.len(), LOADED as usize);
            assert!(view.offered_intent() == Some(PageIntent::Older));
            let focus = view.timeline_focus.clone();
            window.focus(&focus, cx);
        })
        .unwrap();
    paint(cx, window);

    cx.simulate_keystrokes(window.into(), "home");
    paint(cx, window);
    let start = offset(cx, window);
    assert_eq!(start, (0, 0.));
    cx.simulate_keystrokes(window.into(), "pagedown");
    paint(cx, window);
    let down = offset(cx, window);
    assert!(down > start);
    cx.simulate_keystrokes(window.into(), "pageup");
    paint(cx, window);
    assert!(offset(cx, window) < down);
    cx.simulate_keystrokes(window.into(), "end");
    paint(cx, window);
    let end = offset(cx, window);
    assert_eq!(end, (LOADED as usize, 0.));
    cx.simulate_keystrokes(window.into(), "pageup");
    paint(cx, window);
    assert!(offset(cx, window) < end);
    window
        .update(cx, |view, _, cx| {
            let state = &view.0.read(cx).thread.state;
            assert_eq!(
                state.item_is_below_viewport(LOADED as usize - 1),
                Some(true)
            );
        })
        .unwrap();
    cx.simulate_keystrokes(window.into(), "end");
    paint(cx, window);
    assert_eq!(offset(cx, window), end);

    // The separate pager and modified keyboard actions are not consumed.
    cx.simulate_keystrokes(window.into(), "ctrl-home");
    assert_eq!(offset(cx, window), end);
    window
        .update(cx, |view, window, cx| {
            let focus = view.0.read(cx).pagination_focus.clone();
            window.focus(&focus, cx);
        })
        .unwrap();
    paint(cx, window);
    cx.simulate_keystrokes(window.into(), "home pageup");
    assert_eq!(offset(cx, window), end);
    assert_eq!(reads.get(), 1);

    // Revoke the unchanged painted view; a retained keyboard handler may
    // not change its position before the next frame clears the saved rows.
    window
        .update(cx, |view, window, cx| {
            let focus = view.0.read(cx).timeline_focus.clone();
            window.focus(&focus, cx);
        })
        .unwrap();
    paint(cx, window);
    fixture.borrow_mut().0.lock();
    cx.simulate_keystrokes(window.into(), "home");
    paint(cx, window);
    window
        .update(cx, |view, _, cx| {
            assert_eq!(view.0.read(cx).thread.len(), 0);
        })
        .unwrap();
    assert_eq!(reads.get(), 1);
}
