//! Native bounded navigation of the current app-authorized local saved inbox.
//! The view emits opaque requests. It cannot enumerate routes, query the
//! encrypted store, inspect messages, change unread state or access a network.

use gpui::{
    App, Context, Div, Entity, EntityId, EventEmitter, FocusHandle, KeyDownEvent, ScrollHandle,
    Window, WindowAppearance, WindowId, div, prelude::*, px, rgb,
};
use wasabi_application::{
    desktop::DesktopAccount,
    local_workspace::AcceptedInboxPage,
    saved_inbox::{SavedDirectChoice, SavedInboxCursor},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InboxRequestId {
    navigator: EntityId,
    serial: u64,
}

#[derive(Clone)]
pub enum InboxAction {
    Open(SavedDirectChoice),
    FirstPage,
    NextPage(SavedInboxCursor),
}

/// A request belongs to a concrete navigator instance and pending slot.
#[derive(Clone)]
pub struct InboxRequest {
    pub id: InboxRequestId,
    pub action: InboxAction,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageAction {
    First,
    Next,
}

enum Pending {
    Open(InboxRequestId, SavedDirectChoice),
    Page(InboxRequestId, PageAction),
}

impl Pending {
    fn id(&self) -> InboxRequestId {
        match self {
            Self::Open(id, _) | Self::Page(id, _) => *id,
        }
    }
}

pub struct SavedInboxNavigator {
    window: WindowId,
    page: Option<AcceptedInboxPage>,
    displayed: DesktopAccount,
    first: bool,
    page_generation: u64,
    serial: u64,
    pending: Option<Pending>,
    active: Option<usize>,
    opened: Option<SavedDirectChoice>,
    failed: bool,
    focus: FocusHandle,
    first_focus: FocusHandle,
    next_focus: FocusHandle,
    scroll: ScrollHandle,
}

impl EventEmitter<InboxRequest> for SavedInboxNavigator {}

impl SavedInboxNavigator {
    /// Only the exact application actor can issue an accepted page. Even an
    /// empty page must match the actual displayed account and generation.
    pub fn open(
        page: AcceptedInboxPage,
        displayed: DesktopAccount,
        window: &Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        page.matches_displayed(displayed).then(|| {
            let window = window.window_handle().window_id();
            cx.new(|cx: &mut Context<Self>| Self {
                window,
                page: Some(page),
                displayed,
                first: true,
                page_generation: 0,
                serial: 0,
                pending: None,
                active: None,
                opened: None,
                failed: false,
                focus: cx.focus_handle(),
                first_focus: cx.focus_handle(),
                next_focus: cx.focus_handle(),
                scroll: ScrollHandle::new(),
            })
        })
    }

    pub fn retire(&mut self, cx: &mut Context<Self>) {
        self.clear();
        cx.notify();
    }

    fn clear(&mut self) {
        self.page.take();
        self.pending.take();
        self.active = None;
        self.opened = None;
        self.failed = false;
        self.scroll = ScrollHandle::new();
    }

    pub fn is_current(&self) -> bool {
        self.page().is_some()
    }

    /// Require the actor-issued receipt from the same opened vault and
    /// the navigator event ID that accompanied its page request. A lock
    /// or reopen under the same account never changes this view's origin.
    pub fn apply_page(
        &mut self,
        id: InboxRequestId,
        page: AcceptedInboxPage,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_current() {
            self.retire(cx);
            return false;
        }
        let Some(Pending::Page(pending, requested)) = &self.pending else {
            return false;
        };
        if *pending != id
            || !page.matches_displayed(self.displayed)
            || !self
                .page()
                .is_some_and(|current| current.same_origin(&page))
        {
            return false;
        }
        let Some(generation) = self.page_generation.checked_add(1) else {
            self.retire(cx);
            return false;
        };
        self.first = *requested == PageAction::First;
        self.page_generation = generation;
        self.page = Some(page);
        self.active = self.opened.as_ref().and_then(|choice| {
            self.page()?
                .rows()
                .iter()
                .position(|row| row.choice() == Some(choice))
        });
        self.pending = None;
        self.failed = false;
        self.scroll = ScrollHandle::new();
        if let Some(index) = self.active {
            self.scroll.scroll_to_item(index);
        }
        cx.notify();
        true
    }

    /// Check before the parent mounts a reply. The parent must also
    /// validate the actor's exact scoped selection ticket and workspace.
    pub fn accepts_open(&self, id: InboxRequestId) -> bool {
        self.is_current()
            && matches!(&self.pending, Some(Pending::Open(pending, _)) if *pending == id)
    }

    /// Call only after the same typed open was accepted and mounted by the
    /// workspace. This does not open a thread or confer authority itself.
    pub fn finish_open(&mut self, id: InboxRequestId, cx: &mut Context<Self>) -> bool {
        if !self.is_current() {
            self.retire(cx);
            return false;
        }
        let Some(Pending::Open(pending, choice)) = &self.pending else {
            return false;
        };
        if *pending != id {
            return false;
        }
        self.opened = Some(choice.clone());
        self.pending = None;
        self.failed = false;
        cx.notify();
        true
    }

    /// Parent calls this when its actual thread has been closed or retired.
    pub fn clear_open(&mut self, cx: &mut Context<Self>) {
        if self.opened.take().is_some() {
            cx.notify();
        }
    }

    /// Screen a queued event before the parent posts it to the actor.
    pub fn matches_pending(&self, id: InboxRequestId) -> bool {
        self.is_current() && self.pending.as_ref().map(Pending::id) == Some(id)
    }

    /// A deliberate Back or parent supersession is not a load failure.
    /// Cancel only this navigator's exact pending event; keep its page,
    /// open marker and keyboard position while the vault is still current.
    pub fn cancel(&mut self, id: InboxRequestId, cx: &mut Context<Self>) -> bool {
        if !self.is_current() {
            self.retire(cx);
            return false;
        }
        if self.pending.as_ref().map(Pending::id) != Some(id) {
            return false;
        }
        self.pending = None;
        cx.notify();
        true
    }

    /// Used after deliberate compact Back, never during ordinary repaint.
    /// There is no row focus target when the page is empty or retired.
    pub fn focus_rows(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.window != window.window_handle().window_id()
            || self.page().is_none_or(|page| page.rows().is_empty())
        {
            return false;
        }
        window.focus(&self.focus, cx);
        self.focus.is_focused(window)
    }

    /// Display generic local failure only for the outstanding exact event.
    /// The previously accepted page or open marker is not silently replaced.
    pub fn fail(&mut self, id: InboxRequestId, cx: &mut Context<Self>) -> bool {
        if !self.is_current() {
            self.retire(cx);
            return false;
        }
        if self.pending.as_ref().map(Pending::id) != Some(id) {
            return false;
        }
        self.pending = None;
        self.failed = true;
        cx.notify();
        true
    }

    fn page(&self) -> Option<&AcceptedInboxPage> {
        self.page
            .as_ref()
            .filter(|page| page.matches_displayed(self.displayed))
    }

    fn request_id(&mut self, cx: &mut Context<Self>) -> Option<InboxRequestId> {
        if !self.is_current() || self.pending.is_some() {
            return None;
        }
        let Some(serial) = self.serial.checked_add(1) else {
            self.retire(cx);
            return None;
        };
        self.serial = serial;
        Some(InboxRequestId {
            navigator: cx.entity_id(),
            serial,
        })
    }

    fn request_open(
        &mut self,
        page_generation: u64,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.window != window.window_handle().window_id()
            || self.page_generation != page_generation
        {
            return false;
        }
        let Some(choice) = self
            .page()
            .and_then(|page| page.rows().get(index))
            .and_then(|row| row.choice())
            .cloned()
        else {
            return false;
        };
        if self.opened.as_ref() == Some(&choice) {
            return false;
        }
        let Some(id) = self.request_id(cx) else {
            return false;
        };
        self.active = Some(index);
        self.pending = Some(Pending::Open(id, choice.clone()));
        self.failed = false;
        cx.emit(InboxRequest {
            id,
            action: InboxAction::Open(choice),
        });
        cx.notify();
        true
    }

    fn request_page(
        &mut self,
        page_generation: u64,
        requested: PageAction,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.window != window.window_handle().window_id()
            || self.page_generation != page_generation
        {
            return;
        }
        let action = match requested {
            PageAction::First if !self.first => InboxAction::FirstPage,
            PageAction::Next => {
                let Some(cursor) = self.page().and_then(AcceptedInboxPage::next) else {
                    return;
                };
                InboxAction::NextPage(cursor)
            }
            _ => return,
        };
        let Some(id) = self.request_id(cx) else {
            return;
        };
        self.pending = Some(Pending::Page(id, requested));
        self.failed = false;
        cx.emit(InboxRequest { id, action });
        cx.notify();
    }

    fn key(
        &mut self,
        generation: u64,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if generation != self.page_generation
            || !self.focus.is_focused(window)
            || self.window != window.window_handle().window_id()
            || event.keystroke.modifiers.modified()
            || event.prefer_character_input
        {
            return;
        }
        let len = self.page().map_or(0, |page| page.rows().len());
        if len == 0 {
            return;
        }
        let key = event.keystroke.key.as_str();
        if self.pending.is_some() {
            if matches!(key, "up" | "down" | "home" | "end" | "enter") {
                cx.stop_propagation();
            }
            return;
        }
        if key == "enter" {
            // A held Enter cannot consume a second open after actor response.
            cx.stop_propagation();
            if !event.is_held
                && let Some(index) = self.active
            {
                self.request_open(self.page_generation, index, window, cx);
            }
            return;
        }
        let index = match key {
            "up" => self.active.map_or(len - 1, |index| index.saturating_sub(1)),
            "down" => self.active.map_or(0, |index| (index + 1).min(len - 1)),
            "home" => 0,
            "end" => len - 1,
            _ => return,
        };
        self.active = Some(index);
        self.scroll.scroll_to_item(index);
        cx.stop_propagation();
        cx.notify();
    }

    fn footer(&self, next: bool, border: u32, cx: &Context<Self>) -> Div {
        let mut footer = div().flex_none().flex().flex_col().gap_1().text_xs();
        if self.pending.is_some() {
            footer = footer.child("Loading saved conversations…");
        } else if self.failed {
            footer = footer.child("Couldn’t open that saved item. Try again.");
        }
        let generation = self.page_generation;
        for (available, action, label, focus) in [
            (
                !self.first,
                PageAction::First,
                "Back to first page",
                &self.first_focus,
            ),
            (
                next,
                PageAction::Next,
                "Next saved conversations",
                &self.next_focus,
            ),
        ] {
            if !available {
                continue;
            }
            let enabled = self.pending.is_none();
            let button = div()
                .id(label)
                .track_focus(focus)
                .tab_stop(true)
                .rounded_sm()
                .px_2()
                .py_1()
                .border_1()
                .border_color(rgb(border))
                .focus_visible(|style| style.border_color(rgb(0x62a477)))
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.request_page(generation, action, window, cx);
                        }))
                })
                .child(label);
            footer = footer.child(button);
        }
        footer
    }
}

impl Render for SavedInboxNavigator {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = div().size_full().min_h(px(0.)).flex().flex_col().gap_2();
        if self.window != window.window_handle().window_id() || !self.is_current() {
            self.clear();
            return panel
                .text_sm()
                .child("Saved conversations are unavailable.");
        }
        let Some(page) = self.page() else {
            return panel;
        };
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let (muted, border, hover, selected) = if dark {
            (0xaab7af, 0x343f38, 0x27332a, 0x2e4335)
        } else {
            (0x4f6357, 0xd7e2da, 0xe8f0e9, 0xd9eadc)
        };
        let checking = self.pending.is_some();
        let generation = self.page_generation;
        let focused = self.focus.is_focused(window);
        let rows = page.rows();
        let next = page.next().is_some();
        let mut list = div()
            .id("saved-inbox-rows")
            .track_focus(&self.focus)
            .tab_stop(!rows.is_empty())
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .rounded_md()
            .border_1()
            .border_color(rgb(border))
            .focus_visible(|style| style.border_color(rgb(0x62a477)))
            .flex_1()
            .min_h(px(0.))
            .on_key_down(
                cx.listener(move |view, event, window, cx| view.key(generation, event, window, cx)),
            );
        if rows.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .child("No saved conversations on this page."),
            );
        }
        for (index, row) in rows.iter().enumerate() {
            let Some(choice) = row.choice() else {
                continue;
            };
            let time = row.last_saved_ms().and_then(utc_minute);
            let pointed = focused && self.active == Some(index);
            let opened = self.opened.as_ref() == Some(choice);
            list = list.child(
                div()
                    .id(("saved-inbox-row", index))
                    .flex()
                    .flex_col()
                    .px_2()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(border))
                    .when(pointed || opened, |row| row.bg(rgb(selected)))
                    .when(!checking, |row| {
                        row.cursor_pointer()
                            .hover(|style| style.bg(rgb(hover)))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if view.request_open(generation, index, window, cx) {
                                    window.focus(&view.focus, cx);
                                }
                            }))
                    })
                    .child(div().text_sm().child("Saved conversation"))
                    .when_some(time, |row, time| {
                        row.child(div().text_xs().text_color(rgb(muted)).child(time))
                    }),
            );
        }
        // Never emit an event or mount a row for a revoked page.
        if !self.is_current() {
            self.clear();
            return panel
                .text_sm()
                .child("Saved conversations are unavailable.");
        }
        panel.child(list).child(self.footer(next, border, cx))
    }
}

pub(crate) fn utc_minute(ms: i64) -> Option<String> {
    // Display only calendar-supported stored milliseconds, never a guessed
    // date or a raw timestamp used as a route identifier.
    if !(1..=253_402_300_799_999).contains(&ms) {
        return None;
    }
    const DAY_MS: i64 = 86_400_000;
    let days = ms / DAY_MS + 719_162;
    let mut year = 1 + (days / 146_097) * 400;
    let mut day = days % 146_097;
    let leap = |year| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    loop {
        let len = 365 + i64::from(leap(year));
        if day < len {
            break;
        }
        day -= len;
        year += 1;
    }
    let mut month = 1;
    for len in [
        31,
        28 + i64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ] {
        if day < len {
            break;
        }
        day -= len;
        month += 1;
    }
    let hour = (ms % DAY_MS) / 3_600_000;
    let minute = (ms % 3_600_000) / 60_000;
    Some(format!(
        "{year:04}-{month:02}-{:02} {hour:02}:{minute:02} UTC",
        day + 1
    ))
}

#[cfg(test)]
mod tests {
    use super::utc_minute;

    #[test]
    fn saved_timestamps_use_real_utc_calendar_values() {
        for (ms, label) in [
            (1, "1970-01-01 00:00 UTC"),
            (951_827_696_000, "2000-02-29 12:34 UTC"),
            (4_107_542_400_000, "2100-03-01 00:00 UTC"),
            (253_402_300_799_999, "9999-12-31 23:59 UTC"),
        ] {
            assert_eq!(utc_minute(ms).as_deref(), Some(label));
        }
        assert_eq!(utc_minute(0), None);
        assert_eq!(utc_minute(i64::MAX), None);
    }
}

#[cfg(test)]
mod accessibility;
