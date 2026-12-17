//! GPUI projection of the ordinary, locally saved incoming-direct window.
//! Only pages already accepted by the application's vault-owned view may
//! enter here. This renderer owns no store, provider, unread or draft action.

mod message_row;

use std::{
    cell::RefCell,
    collections::BTreeSet,
    future::Future,
    num::NonZeroU64,
    pin::Pin,
    rc::{Rc, Weak},
};

use gpui::{
    App, Bounds, Context, Div, Entity, FocusHandle, KeyDownEvent, List, ListAlignment, ListOffset,
    ListState, Pixels, Role, Size, Task, Window, WindowId, div, list, prelude::*, px, rgb, rgba,
};
use wasabi_application::{
    desktop_thread::{PageIntent, PageReply, PageRequest, SavedThreadVisit},
    inbound::{LocalMessageId, PageCursor, ReceivedPage, ReceivedRow},
};

use wasabi_domain::Scope;

use crate::anchor::{Anchor, Layout, Row as LayoutRow, RowId, VisitId};

const PAGE_ROWS: usize = 64;
const RETAINED_ROWS: usize = 8_192;
const RETAINED_BODY_BYTES: usize = 8 * 1024 * 1024;
const MEASURED_ROWS: usize = 256;
const MAX_VIEWPORT: f32 = 100_000.0;

/// A desktop identity for a current authorized visit, not the authorization
/// to read a profile. Reopening, locking or losing the live app projection
/// invalidates it even when the same local row numbers appear again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewStamp {
    visit: VisitId,
    revision: NonZeroU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageStatus {
    Applied,
    Stale,
    Invalid,
    WindowLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Older {
    Available,
    End,
    WindowLimit,
}

#[derive(Clone, Copy)]
struct AfterPaint {
    id: LocalMessageId,
    index: usize,
    clipped: Pixels,
    generation: u64,
}

#[derive(Default)]
struct Presented {
    scope: Option<ViewStamp>,
    window: Option<WindowId>,
    viewport: Option<Size<Pixels>>,
    generation: u64,
    rows: Vec<ReceivedRow>,
    body_bytes: usize,
    older: Option<PageCursor>,
    capped: bool,
    after_paint: Option<AfterPaint>,
}

struct Measured {
    visit: VisitId,
    anchor: Anchor,
    measured: Vec<LayoutRow>,
    clip: Pixels,
    viewport_height: f64,
    content_height: f64,
}

impl Measured {
    fn capture(state: &ListState, view: &Presented) -> Option<Self> {
        let visit = view.scope?.visit;
        let viewport = state.viewport_bounds();
        if !finite_viewport(viewport) {
            return None;
        }
        let first_index = state.logical_scroll_top().item_ix;
        let first = state.bounds_for_item(first_index)?;
        if first.bottom() <= viewport.top() || first.top() >= viewport.bottom() {
            return None;
        }
        let origin = first.top().min(viewport.top());
        let viewport_top = f64::from(viewport.top() - origin);
        let viewport_height = f64::from(viewport.size.height);
        let mut content_height = viewport_top + viewport_height;
        let mut measured = Vec::new();
        for (index, row) in view
            .rows
            .iter()
            .enumerate()
            .skip(first_index)
            .take(MEASURED_ROWS)
        {
            let Some(bounds) = state.bounds_for_item(index) else {
                break;
            };
            if bounds.top() >= viewport.bottom() {
                break;
            }
            let top = f64::from(bounds.top() - origin);
            let height = f64::from(bounds.size.height);
            measured.push(LayoutRow {
                id: anchor_id(row.id)?,
                top,
                height,
            });
            content_height = content_height.max(top + height);
        }
        let layout = Layout::new(visit, measured.clone(), content_height).ok()?;
        let id = anchor_id(view.rows.get(first_index)?.id)?;
        Some(Self {
            visit,
            anchor: layout.capture(id, viewport_top, viewport_height)?,
            measured,
            clip: (viewport.top() - first.top()).max(px(0.)),
            viewport_height,
            content_height,
        })
    }

    /// Only these actual old visible geometries are known. The pure model
    /// resolves identity/fallback here, not the new layout's scroll number.
    /// GPUI measures the survivor at its real new index afterward.
    fn target(mut self, after: &Presented) -> Option<(usize, Pixels)> {
        let retained: BTreeSet<_> = after
            .rows
            .iter()
            .filter_map(|row| anchor_id(row.id))
            .collect();
        self.measured.retain(|row| retained.contains(&row.id));
        let survivors = Layout::new(self.visit, self.measured, self.content_height).ok()?;
        let match_row = survivors.restore(&self.anchor, self.viewport_height)?.row;
        let index = after
            .rows
            .iter()
            .position(|row| anchor_id(row.id) == Some(match_row))?;
        Some((index, self.clip))
    }
}

fn anchor_id(id: LocalMessageId) -> Option<RowId> {
    RowId::new(u64::try_from(id.get()).ok()?)
}

fn finite_viewport(bounds: Bounds<Pixels>) -> bool {
    let width = bounds.size.width.as_f32();
    let height = bounds.size.height.as_f32();
    width > 0.
        && width <= MAX_VIEWPORT
        && height > 0.
        && height <= MAX_VIEWPORT
        && bounds.top().as_f32().is_finite()
        && bounds.left().as_f32().is_finite()
}

fn key(row: &ReceivedRow) -> (i64, LocalMessageId) {
    (row.created_ms, row.id)
}

fn validate(page: &ReceivedPage, prior: Option<PageCursor>) -> Option<usize> {
    if page.rows.len() > PAGE_ROWS
        || page
            .rows
            .windows(2)
            .any(|pair| key(&pair[0]) >= key(&pair[1]))
    {
        return None;
    }
    let mut ids = BTreeSet::new();
    let mut bytes = 0_usize;
    for row in &page.rows {
        if row.created_ms <= 0
            || !ids.insert(row.id)
            || prior.is_some_and(|cursor| row.id > cursor.ceiling() || key(row) >= cursor.before())
        {
            return None;
        }
        bytes = bytes.checked_add(row.body.as_str().len())?;
    }
    if let Some(next) = page.older
        && (page.rows.first().map(key) != Some(next.before())
            || page.rows.iter().any(|row| row.id > next.ceiling())
            || prior.is_some_and(|cursor| next.ceiling() != cursor.ceiling()))
    {
        return None;
    }
    Some(bytes)
}

struct SavedThread {
    state: ListState,
    presented: Rc<RefCell<Presented>>,
}

impl Default for SavedThread {
    fn default() -> Self {
        let presented = Rc::new(RefCell::new(Presented::default()));
        let state = Self::make_list(0, &presented);
        Self { state, presented }
    }
}

impl Drop for SavedThread {
    fn drop(&mut self) {
        // A List from the last frame may still hold the shared projection.
        // Clear it as well when its owning view is torn down.
        *self.presented.borrow_mut() = Presented::default();
    }
}

impl SavedThread {
    fn make_list(count: usize, view: &Rc<RefCell<Presented>>) -> ListState {
        let state = ListState::new(count, ListAlignment::Bottom, px(96.));
        let view = Rc::downgrade(view);
        state.set_scroll_handler(move |_, _, _| {
            // User scroll wins over any deferred post-layout correction.
            if let Some(view) = view.upgrade() {
                view.borrow_mut().after_paint = None;
            }
        });
        state
    }

    /// Call with the current app projection before any appearance or update.
    /// The old state and all bodies retire, not merely its visible labels.
    fn set_view(&mut self, current: Option<ViewStamp>) {
        if self.presented.borrow().scope != current {
            *self.presented.borrow_mut() = Presented::default();
            self.presented = Rc::new(RefCell::new(Presented {
                scope: current,
                ..Default::default()
            }));
            self.state = Self::make_list(0, &self.presented);
        }
    }

    fn older(&self, current: ViewStamp) -> Older {
        let view = self.presented.borrow();
        if view.scope != Some(current) || view.older.is_none() {
            Older::End
        } else if view.capped || view.rows.len() == RETAINED_ROWS {
            Older::WindowLimit
        } else {
            Older::Available
        }
    }

    /// The application must first match the exact reply and consume its
    /// one-shot visit request. The supplied current stamp is checked again
    /// here so a late foreground job cannot advance a different viewport.
    fn apply(
        &mut self,
        current: ViewStamp,
        intent: PageIntent,
        mut page: ReceivedPage,
    ) -> PageStatus {
        let mut view = self.presented.borrow_mut();
        if view.scope != Some(current) {
            return PageStatus::Stale;
        }
        let prepend = matches!(intent, PageIntent::Older);
        let cursor = if prepend {
            let Some(cursor) = view.older else {
                return PageStatus::Stale;
            };
            if view.rows.first().map(key) != Some(cursor.before()) {
                drop(view);
                self.set_view(None);
                return PageStatus::Invalid;
            }
            Some(cursor)
        } else {
            None
        };
        let Some(page_bytes) = validate(&page, cursor) else {
            drop(view);
            self.set_view(None);
            return PageStatus::Invalid;
        };
        if prepend {
            let added: BTreeSet<_> = page.rows.iter().map(|row| row.id).collect();
            if view.rows.iter().any(|row| added.contains(&row.id)) {
                drop(view);
                self.set_view(None);
                return PageStatus::Invalid;
            }
        }
        let count = page.rows.len() + if prepend { view.rows.len() } else { 0 };
        let bytes = page_bytes + if prepend { view.body_bytes } else { 0 };
        if count > RETAINED_ROWS || bytes > RETAINED_BODY_BYTES {
            view.capped = true;
            return PageStatus::WindowLimit;
        }
        let Some(generation) = view.generation.checked_add(1) else {
            drop(view);
            self.set_view(None);
            return PageStatus::Stale;
        };
        let measured = Measured::capture(&self.state, &view);
        let added = page.rows.len();
        if prepend {
            page.rows.append(&mut view.rows);
        }
        view.rows = page.rows;
        view.body_bytes = bytes;
        view.older = page.older;
        view.capped = false;
        view.generation = generation;
        view.after_paint = None;
        let target = measured.and_then(|old| old.target(&view));
        if prepend && target.is_some() {
            self.state.splice(0..0, added);
        } else {
            // A missing survivor is not a request to scroll to a guessed
            // row. The fresh native list uses its standard bottom alignment.
            self.state = Self::make_list(count, &self.presented);
        }
        if let Some((index, clip)) = target {
            self.pin(&mut view, index, clip);
        }
        PageStatus::Applied
    }

    fn pin(&self, view: &mut Presented, index: usize, clip: Pixels) {
        self.state.scroll_to(ListOffset {
            item_ix: index,
            offset_in_item: clip,
        });
        self.state.remeasure_items(index..index + 1);
        view.after_paint = Some(AfterPaint {
            id: view.rows[index].id,
            index,
            clipped: clip,
            generation: view.generation,
        });
    }

    fn len(&self) -> usize {
        self.presented.borrow().rows.len()
    }

    fn scroll_key(&self, current: ViewStamp, generation: u64, window: &Window, key: &str) -> bool {
        if !matches!(key, "home" | "end" | "pageup" | "pagedown") {
            return false;
        }
        let viewport = self.state.viewport_bounds();
        if !finite_viewport(viewport) {
            return false;
        }
        {
            let mut view = self.presented.borrow_mut();
            if view.scope != Some(current)
                || view.window != Some(window.window_handle().window_id())
                || view.viewport != Some(window.viewport_size())
                || view.generation != generation
                || view.rows.is_empty()
                || self.state.item_count() != view.rows.len()
            {
                return false;
            }
            // A deliberate keyboard movement takes precedence over any
            // pending anchor correction, just like a user wheel scroll.
            view.after_paint = None;
        }
        match key {
            "home" => self.state.scroll_to(ListOffset::default()),
            "end" => self.state.scroll_to_end(),
            "pageup" => {
                let height = viewport.size.height;
                // Bottom alignment keeps a sentinel after the last row.
                // The visible top is already one viewport above it.
                let tail = self.state.logical_scroll_top().item_ix == self.state.item_count();
                self.state
                    .scroll_by(if tail { -height - height } else { -height });
            }
            "pagedown" => self.state.scroll_by(viewport.size.height),
            _ => unreachable!("unsupported key was rejected before scroll"),
        }
        true
    }

    /// Optional when a parent changes pane dimensions without resizing the
    /// window (e.g. changing sidebar width). GPUI owns actual measurement.
    fn remeasure(&mut self, current: ViewStamp) {
        let mut view = self.presented.borrow_mut();
        if view.scope != Some(current) || view.after_paint.is_some() {
            return;
        }
        let Some(target) = Measured::capture(&self.state, &view).and_then(|old| old.target(&view))
        else {
            return;
        };
        self.state.remeasure_items(0..view.rows.len());
        self.pin(&mut view, target.0, target.1);
    }

    /// Render only the currently authorized immutable local projection.
    /// Never construct a fake row or retain stale content in the row closure.
    fn element(
        &mut self,
        current: Option<ViewStamp>,
        window: &mut Window,
        visit: Weak<RefCell<Option<SavedThreadVisit>>>,
    ) -> Option<List> {
        self.set_view(current);
        let current = current?;
        let window_id = window.window_handle().window_id();
        let window_size = window.viewport_size();
        let window_changed = {
            let mut view = self.presented.borrow_mut();
            if view.window.is_some_and(|prior| prior != window_id) {
                drop(view);
                self.set_view(None);
                return None;
            }
            view.window = Some(window_id);
            view.viewport
                .replace(window_size)
                .is_some_and(|size| size != window_size)
        };
        if window_changed {
            self.remeasure(current);
        }
        let generation = self.presented.borrow().generation;
        if self.presented.borrow().after_paint.is_some() {
            self.correct_after_paint(window, window_id, current, generation, visit.clone());
        }
        let shared = Rc::clone(&self.presented);
        Some(
            list(self.state.clone(), move |index, window, _| {
                let view = shared.borrow();
                if visit.upgrade().is_some_and(|visit| live_visit(&visit))
                    && window.window_handle().window_id() == window_id
                    && view.scope == Some(current)
                    && view.window == Some(window_id)
                    && view.generation == generation
                    && let Some(row) = view.rows.get(index)
                {
                    // The trailing boundary belongs to this real row.
                    // A prepend never changes an existing row's successor,
                    // so cached geometry and its clipped anchor stay valid.
                    return message_row::incoming_message(
                        row,
                        view.rows.get(index + 1),
                        window.appearance(),
                    )
                    .into_any_element();
                }
                div().w_full().into_any_element()
            })
            .size_full(),
        )
    }

    fn correct_after_paint(
        &self,
        window: &Window,
        window_id: WindowId,
        current: ViewStamp,
        generation: u64,
        visit: Weak<RefCell<Option<SavedThreadVisit>>>,
    ) {
        let view = Rc::downgrade(&self.presented);
        let state = self.state.clone();
        window.on_next_frame(move |window, _| {
            if !visit.upgrade().is_some_and(|visit| live_visit(&visit)) {
                return;
            }
            let Some(view) = view.upgrade() else { return };
            let mut view = view.borrow_mut();
            if view.scope != Some(current)
                || view.generation != generation
                || view.window != Some(window_id)
                || window.window_handle().window_id() != window_id
            {
                return;
            }
            let Some(pending) = view.after_paint.take() else {
                return;
            };
            let logical = state.logical_scroll_top();
            let viewport = state.viewport_bounds();
            if pending.generation != generation
                || logical.item_ix != pending.index
                || view
                    .rows
                    .get(pending.index)
                    .is_none_or(|row| row.id != pending.id)
                || view.viewport != Some(window.viewport_size())
                || !finite_viewport(viewport)
            {
                return;
            }
            let Some(bounds) = state.bounds_for_item(pending.index) else {
                return;
            };
            if !bounds.size.height.as_f32().is_finite()
                || bounds.size.height <= px(0.)
                || !bounds.top().as_f32().is_finite()
            {
                return;
            }
            let clip = if pending.clipped >= bounds.size.height {
                (bounds.size.height - px(1.)).max(px(0.))
            } else {
                pending.clipped
            };
            if logical.offset_in_item != clip {
                state.scroll_to(ListOffset {
                    item_ix: pending.index,
                    offset_in_item: clip,
                });
                window.refresh();
            }
        });
    }
}

/// Dispatches one opaque request to the already bound saved-profile actor.
/// The implementation must enqueue it there; the GPUI foreground does not
/// open the store. A closed actor returns `None`, with no fallback route.
pub type ReadSavedPage =
    Rc<dyn Fn(PageRequest) -> Pin<Box<dyn Future<Output = Option<PageReply>> + 'static>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadState {
    Ready,
    Loading(u64, PageIntent),
    Failed(PageIntent),
    Unavailable,
}

/// One deliberately selected, already-authorized local saved conversation.
/// The composing owner must `retire` this child synchronously on selection,
/// account or lock transitions; a vault lock also independently gates paint.
pub struct SavedThreadView {
    visit: Rc<RefCell<Option<SavedThreadVisit>>>,
    thread: SavedThread,
    stamp: ViewStamp,
    window: WindowId,
    read: Option<ReadSavedPage>,
    state: ReadState,
    attempt: u64,
    task: Option<Task<()>>,
    pagination_focus: FocusHandle,
    timeline_focus: FocusHandle,
}

impl SavedThreadView {
    /// Do not construct this from guessed IDs or from initial empty desktop
    /// state: the parent passes only the opened visit for its saved selection.
    pub fn open(
        visit: SavedThreadVisit,
        window: &Window,
        read: ReadSavedPage,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        if !visit.is_current() {
            return None;
        }
        let window = window.window_handle().window_id();
        Some(cx.new(|cx: &mut Context<Self>| {
            let entity = cx.entity_id().as_non_zero_u64();
            let stamp = ViewStamp {
                visit: VisitId::new(entity.get()).expect("nonzero GPUI entity identity"),
                revision: NonZeroU64::MIN,
            };
            let mut view = Self {
                visit: Rc::new(RefCell::new(Some(visit))),
                thread: SavedThread::default(),
                stamp,
                window,
                read: Some(read),
                state: ReadState::Ready,
                attempt: 0,
                task: None,
                pagination_focus: cx.focus_handle(),
                timeline_focus: cx.focus_handle(),
            };
            view.thread.set_view(Some(stamp));
            view.load(PageIntent::Latest, cx);
            view
        }))
    }

    pub fn retire(&mut self, cx: &mut Context<Self>) {
        self.clear();
        cx.notify();
    }

    fn clear(&mut self) {
        // Dropping the visit invalidates the actor-side page request first.
        self.visit.borrow_mut().take();
        self.task.take();
        self.read.take();
        self.thread.set_view(None);
        self.state = ReadState::Unavailable;
    }

    fn live(&self) -> bool {
        live_visit(&self.visit)
    }

    pub(super) fn owns_current_scope(&self, scope: Scope, window: WindowId) -> bool {
        self.window == window
            && self
                .visit
                .borrow()
                .as_ref()
                .is_some_and(|visit| visit.scope() == scope && visit.is_current())
    }

    fn load(&mut self, intent: PageIntent, cx: &mut Context<Self>) {
        if !self.live() {
            self.retire(cx);
            return;
        }
        if matches!(self.state, ReadState::Loading(..) | ReadState::Unavailable)
            || (intent == PageIntent::Older && self.thread.older(self.stamp) != Older::Available)
        {
            return;
        }
        let Some(post) = self.read.clone() else {
            self.retire(cx);
            return;
        };
        let Some(attempt) = self.attempt.checked_add(1) else {
            self.retire(cx);
            return;
        };
        let request = self
            .visit
            .borrow_mut()
            .as_mut()
            .and_then(|visit| visit.request(intent));
        let Some(request) = request else {
            self.state = ReadState::Failed(intent);
            cx.notify();
            return;
        };
        self.attempt = attempt;
        self.state = ReadState::Loading(attempt, intent);
        self.task = Some(cx.spawn(async move |weak, cx| {
            let reply = post(request).await;
            weak.update(cx, |view, cx| view.complete(attempt, intent, reply, cx))
                .ok();
        }));
        cx.notify();
    }

    fn complete(
        &mut self,
        attempt: u64,
        intent: PageIntent,
        reply: Option<PageReply>,
        cx: &mut Context<Self>,
    ) {
        if !self.live() {
            self.retire(cx);
            return;
        }
        if self.state != ReadState::Loading(attempt, intent) {
            return;
        }
        let page = {
            let mut visit = self.visit.borrow_mut();
            let Some(visit) = visit.as_mut() else {
                return;
            };
            let accepted = reply.and_then(|reply| visit.accept(reply));
            if accepted.is_none() {
                // End this exact desktop attempt so its retry cannot stall.
                // The attempt check above fences any superseded callback.
                visit.cancel_pending();
            }
            accepted.and_then(Result::ok)
        };
        if !self.live() {
            self.retire(cx);
            return;
        }
        self.state = if let Some(page) = page {
            match self.thread.apply(self.stamp, intent, page) {
                PageStatus::Applied | PageStatus::WindowLimit => ReadState::Ready,
                PageStatus::Invalid | PageStatus::Stale => {
                    self.retire(cx);
                    return;
                }
            }
        } else {
            ReadState::Failed(intent)
        };
        cx.notify();
    }

    fn offered_intent(&self) -> Option<PageIntent> {
        match self.state {
            ReadState::Failed(intent) => Some(intent),
            ReadState::Ready if self.thread.older(self.stamp) == Older::Available => {
                Some(PageIntent::Older)
            }
            _ => None,
        }
    }

    fn timeline_key(
        &self,
        generation: u64,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.timeline_focus.is_focused(window)
            && self.window == window.window_handle().window_id()
            && self.live()
            && !event.keystroke.modifiers.modified()
            && !event.prefer_character_input
            && self
                .thread
                .scroll_key(self.stamp, generation, window, &event.keystroke.key)
        {
            cx.stop_propagation();
            window.refresh();
        }
    }

    fn read_control(&self, cx: &Context<Self>) -> Div {
        let base = div().flex().items_center().gap_2().text_sm();
        let label = match self.state {
            ReadState::Loading(..) => "Loading saved messages…",
            ReadState::Failed(_) => "Retry saved messages",
            ReadState::Ready => match self.thread.older(self.stamp) {
                Older::Available => "Load older saved messages",
                Older::WindowLimit => return base.child("Saved message window limit reached."),
                Older::End => return base.child("Start of the available saved window."),
            },
            ReadState::Unavailable => return base,
        };
        let enabled = self.offered_intent();
        base.child(
            div()
                .id("saved-thread-read")
                .track_focus(&self.pagination_focus.clone().tab_stop(enabled.is_some()))
                .rounded_md()
                .border_1()
                .border_color(rgb(0x627768))
                .px_2()
                .py_1()
                .focus_visible(|style| style.border_color(rgb(0x5e9c74)))
                .when_some(enabled, |button, intent| {
                    button
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if view.offered_intent() == Some(intent)
                                && window.window_handle().window_id() == view.window
                            {
                                view.load(intent, cx);
                            }
                        }))
                })
                .child(label),
        )
    }
}

fn live_visit(visit: &RefCell<Option<SavedThreadVisit>>) -> bool {
    visit
        .borrow()
        .as_ref()
        .is_some_and(SavedThreadVisit::is_current)
}

impl Render for SavedThreadView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = div().size_full().flex().flex_col().min_h(px(0.));
        if window.window_handle().window_id() != self.window || !self.live() {
            self.clear();
            return pane.px_3().py_2().child("Saved messages are unavailable.");
        }
        let rows = self.thread.len();
        let control = self.read_control(cx);
        let rendered = self
            .thread
            .element(Some(self.stamp), window, Rc::downgrade(&self.visit));
        let generation = self.thread.presented.borrow().generation;
        pane.child(
            div()
                .flex_none()
                .px_3()
                .py_2()
                .child("Saved received messages")
                .child(control),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .when_some(rendered.filter(|_| rows > 0), |body, list| {
                    body.child(
                        div()
                            .id("saved-thread-timeline")
                            .role(Role::List)
                            .aria_label("Saved received messages")
                            .size_full()
                            .min_h(px(0.))
                            .track_focus(&self.timeline_focus.clone().tab_stop(true))
                            .border_1()
                            .border_color(rgba(0))
                            .focus_visible(|style| style.border_color(rgb(0x62a477)))
                            .on_key_down(cx.listener(move |thread, event, window, cx| {
                                thread.timeline_key(generation, event, window, cx);
                            }))
                            .child(list),
                    )
                })
                .when(rows == 0 && self.state == ReadState::Ready, |body| {
                    body.px_3()
                        .py_2()
                        .child("No ordinary received messages are saved here.")
                }),
        )
    }
}

#[cfg(test)]
mod keyboard_scroll;

#[cfg(test)]
mod day_grouping;
