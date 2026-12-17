//! Owned offscreen GPUI test of UTC joins added across exact keyset prepend.
use std::cell::Cell;

use gpui::{AppContext, Modifiers, TestAppContext, VisualTestContext, WindowHandle, point, size};
use wasabi_application::{
    desktop_thread,
    inbound::{self, Committed, CurrentWindow, EligibleText, InboundStore},
    session::{LinkOwner, SessionGate},
};
use wasabi_domain::{
    AccountId, ChatId, DirectText, LinkGeneration,
    inbound::{AuthorId, DirectRoute},
};

use super::*;

const PREPEND: i64 = 4;
const LATEST: i64 = 14;
const MIDNIGHT: i64 = 1_735_689_600_000;
const FIRST_LATEST: i64 = PREPEND + 1;

fn owned_row(id: i64) -> ReceivedRow {
    // The sole day seam is between PREPEND and FIRST_LATEST.
    let offset = id - FIRST_LATEST;
    ReceivedRow {
        id: LocalMessageId::new(id).unwrap(),
        created_ms: MIDNIGHT + offset * 60_000,
        body: DirectText::new("I kept the checked measurements beside the samples.".into())
            .unwrap(),
    }
}

struct OwnedDays {
    route: DirectRoute,
    reads: Rc<Cell<usize>>,
}

impl InboundStore for OwnedDays {
    fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
        unreachable!("opening or scrolling saved days never writes")
    }

    fn read_current(&mut self, current: CurrentWindow) -> inbound::Result<ReceivedPage> {
        assert!(current.requires_saved_route());
        assert_eq!(current.route(), self.route);
        let read = self.reads.get();
        self.reads.set(read + 1);
        let prior = PageCursor::new(
            self.route,
            LocalMessageId::new(PREPEND + LATEST).unwrap(),
            MIDNIGHT,
            LocalMessageId::new(FIRST_LATEST).unwrap(),
        )
        .unwrap();
        match read {
            0 => {
                assert!(current.cursor().is_none());
                Ok(ReceivedPage {
                    rows: (FIRST_LATEST..=PREPEND + LATEST).map(owned_row).collect(),
                    older: Some(prior),
                })
            }
            1 => {
                assert_eq!(current.cursor(), Some(prior));
                Ok(ReceivedPage {
                    rows: (1..=PREPEND).map(owned_row).collect(),
                    older: None,
                })
            }
            _ => panic!("renderer and keyboard must never load additional pages"),
        }
    }
}

struct Host(Entity<SavedThreadView>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

fn paint(cx: &mut TestAppContext, handle: WindowHandle<Host>) {
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, app| window.draw(app).clear(app))
        .unwrap();
}

fn visible_anchor(
    cx: &mut TestAppContext,
    handle: WindowHandle<Host>,
) -> (usize, LocalMessageId, Pixels, Pixels) {
    handle
        .update(cx, |host, _, cx| {
            let view = host.0.read(cx);
            let state = &view.thread.state;
            let top = state.logical_scroll_top();
            let bounds = state.bounds_for_item(top.item_ix).expect("measured anchor");
            let viewport = state.viewport_bounds();
            let id = view.thread.presented.borrow().rows[top.item_ix].id;
            assert!(bounds.top() < viewport.bottom() && bounds.bottom() > viewport.top());
            assert_eq!(viewport.top() - bounds.top(), top.offset_in_item);
            (top.item_ix, id, top.offset_in_item, bounds.size.height)
        })
        .unwrap()
}

#[gpui::test]
fn saved_utc_day_join_keeps_real_row_anchor_across_prepend_and_reflow(cx: &mut TestAppContext) {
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
        OwnedDays {
            route,
            reads: reads.clone(),
        },
    )));
    let read: ReadSavedPage = Rc::new(move |request| {
        let fixture = fixture.clone();
        Box::pin(async move {
            let (session, rows) = &mut *fixture.borrow_mut();
            Some(desktop_thread::load_page(rows, session, request))
        })
    });
    let handle = cx.open_window(size(px(380.), px(320.)), |window, cx| {
        Host(SavedThreadView::open(visit, window, read, cx).unwrap())
    });
    paint(cx, handle);
    let pager = handle
        .update(cx, |host, window, cx| {
            let thread = host.0.read(cx);
            assert_eq!(thread.thread.len(), LATEST as usize);
            assert!(thread.offered_intent() == Some(PageIntent::Older));
            thread.thread.state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(8.),
            });
            let viewport = thread.thread.state.viewport_bounds();
            window.refresh();
            // The production read affordance is just above the timeline.
            point(viewport.left() + px(64.), viewport.top() - px(20.))
        })
        .unwrap();
    paint(cx, handle);
    let before = visible_anchor(cx, handle);
    assert_eq!(before.0, 0);
    assert_eq!(before.1, owned_row(FIRST_LATEST).id);
    assert_eq!(before.2, px(8.));
    assert_eq!(reads.get(), 1);

    let mut visual = VisualTestContext::from_window(handle.into(), cx);
    visual.simulate_click(pager, Modifiers::none());
    paint(cx, handle);
    assert_eq!(reads.get(), 2, "one explicit ordinary older request");
    assert_eq!(
        visible_anchor(cx, handle),
        (PREPEND as usize, before.1, before.2, before.3),
        "the exact original bubble retains its rendered height and clipped offset"
    );

    cx.simulate_window_resize(handle.into(), size(px(260.), px(320.)));
    paint(cx, handle);
    let narrow = visible_anchor(cx, handle);
    assert_eq!(
        (narrow.0, narrow.1, narrow.2),
        (PREPEND as usize, before.1, before.2)
    );
    assert!(
        narrow.3 >= before.3,
        "narrow message content may wrap but must not shrink"
    );
    handle
        .update(cx, |host, window, cx| {
            let focus = host.0.read(cx).timeline_focus.clone();
            window.focus(&focus, cx);
        })
        .unwrap();
    paint(cx, handle);
    cx.simulate_keystrokes(handle.into(), "home");
    paint(cx, handle);
    handle
        .update(cx, |host, _, cx| {
            let state = &host.0.read(cx).thread.state;
            assert_eq!(state.item_count(), (PREPEND + LATEST) as usize);
            assert_eq!(state.logical_scroll_top(), ListOffset::default());
            let crossing = state.bounds_for_item(PREPEND as usize - 1).unwrap();
            let preceding = state.bounds_for_item(PREPEND as usize - 2).unwrap();
            assert!(crossing.size.height > preceding.size.height + px(12.));
        })
        .unwrap();
    cx.simulate_keystrokes(handle.into(), "end");
    paint(cx, handle);
    handle
        .update(cx, |host, _, cx| {
            let state = &host.0.read(cx).thread.state;
            assert_eq!(
                state.logical_scroll_top().item_ix,
                (PREPEND + LATEST) as usize
            );
        })
        .unwrap();
    assert_eq!(reads.get(), 2, "Home and End only move within loaded rows");
}
