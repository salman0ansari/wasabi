//! The Calls page: every call in one list, and calling back.
use std::borrow::Cow;

use super::prefs::segmented;
use super::rt::{header, list_row, loading, round_button};
use super::sidebar::{NAME, nothing_here};
use super::*;
use crate::store::CallEntry;

/// Calls read at a time.
const CALLS: usize = 100;
const ROW: f32 = 72.;

/// What the list shows.
#[derive(Default)]
pub(super) struct Calls {
    missed: bool,
    /// None until it has been read.
    list: Option<Rc<Vec<CallEntry>>>,
    /// There may be older ones.
    more: bool,
    task: Option<Task>,
}

impl Wasabi {
    /// Read the newest calls again, as many as are shown.
    pub(super) fn load_calls(&mut self) {
        let shown = self.history.list.as_ref().map_or(0, |l| l.len());
        self.read_calls(None, shown.max(CALLS));
    }

    fn show_missed(&mut self, missed: bool) {
        if self.history.missed != missed {
            self.history = Calls {
                missed,
                ..Calls::default()
            };
            self.load_calls();
        }
    }

    fn more_calls(&mut self) {
        if !self.history.more || self.history.task.is_some() {
            return;
        }
        let last = self.history.list.as_ref().and_then(|l| l.last());
        if let Some(before) = last.map(|c| (c.ts, c.row)) {
            self.read_calls(Some(before), CALLS);
        }
    }

    fn read_calls(&mut self, before: Option<(i64, i64)>, count: usize) {
        let paths = self.paths.clone();
        let missed = self.history.missed;
        self.history.task = Some(self.work(
            move || read(&paths, |s| s.calls(missed, before, count)),
            move |this, calls, _tx| {
                this.history.task = None;
                let Ok(calls) = calls else { return };
                this.history.more = calls.len() == count;
                match (&mut this.history.list, before) {
                    (Some(list), Some(_)) => Rc::make_mut(list).extend(calls),
                    (list, _) => *list = Some(Rc::new(calls)),
                }
            },
        ));
    }

    pub(super) fn calls_page(&self) -> El {
        let missed = self.history.missed;
        let page = col()
            .child(header(None, "Calls"))
            .child(row().px(20.).pb(8.).child(segmented(
                "calls-shown",
                [("All", !missed), ("Missed", missed)],
                |s: &mut Wasabi, i, _| s.show_missed(i == 1),
            )));
        let Some(list) = &self.history.list else {
            return page.child(loading());
        };
        if list.is_empty() {
            return page.child(nothing_here(if missed {
                "No missed calls"
            } else {
                "Your calls show here"
            }));
        }
        let count = list.len();
        page.child(
            col()
                .key(format!("calls-{missed}"))
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .key("calls-rows")
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            count,
                            ROW,
                            |s: &Wasabi, i| match s.history.at(i) {
                                Some(call) => Cow::Owned(format!("call-{}", call.row)),
                                None => Cow::Owned(format!("gone-{i}")),
                            },
                            |s: &Wasabi, i| match s.history.at(i) {
                                Some(call) => s.call_row(call),
                                None => el().h(ROW),
                            },
                        )
                        .on_visible_rows(move |s: &mut Wasabi, visible| {
                            if visible.end + 20 >= count {
                                s.more_calls();
                            }
                            false
                        }),
                ),
        )
    }

    /// Whom, when and how; pressing it opens the chat at the call.
    fn call_row(&self, call: &CallEntry) -> El {
        let (row_id, ts) = (call.row, call.ts);
        let missed = call.missed();
        let tint = color(if missed {
            theme::danger()
        } else {
            theme::muted()
        });
        let way = match (missed, call.from_me) {
            (true, _) => Icon::PhoneMissed,
            (_, true) => Icon::PhoneOutgoing,
            _ => Icon::PhoneIncoming,
        };
        let line = match &call.caller {
            Some(caller) => format!("{} · {caller}", call.line),
            None => call.line.clone(),
        };
        let when = short_time(ts);
        let direction = if call.from_me { "outgoing" } else { "incoming" };
        let chat = call.chat_jid.clone();
        let open = list_row()
            .key(format!("call-open-{row_id}"))
            .grow(1.)
            .min_w(0.)
            .h(68.)
            .px(13.)
            .label(format!("{}, {direction}, {line}, {when}", call.chat_name))
            .hover_fill(color(theme::raised()))
            .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                s.open_chat_at(chat.clone(), Some((row_id, ts)), tx);
            })
            .child(self.portrait(&call.chat_jid, &call.chat_name, 48.))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .gap(2.)
                    .child(
                        text(call.chat_name.clone())
                            .font(NAME)
                            .color(if missed { tint } else { color(theme::text()) })
                            .truncate(),
                    )
                    .child(
                        row()
                            .gap(6.)
                            .center_y()
                            .child(icon(way, 14.).color(tint))
                            .child(
                                col().grow(1.).min_w(0.).child(
                                    text(format!("{when} · {line}"))
                                        .font(BODY)
                                        .color(color(theme::muted()))
                                        .truncate(),
                                ),
                            ),
                    ),
            );
        let can = self.can_call(&call.chat_jid);
        let back = |video: bool| {
            let (key, what, symbol) = if video {
                ("call-video", "Video call", Icon::Video)
            } else {
                ("call-voice", "Voice call", Icon::Phone)
            };
            let chat = call.chat_jid.clone();
            round_button(key, what, symbol)
                .label(format!("{what} with {}", call.chat_name))
                .disabled(!can)
                .when(!can, |d| d.opacity(0.4))
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.ring(chat.clone(), video, tx))
        };
        row()
            .key(format!("call-{row_id}"))
            .h(ROW)
            .pl(10.)
            .pr(12.)
            .gap(2.)
            .center_y()
            .child(open)
            .child(back(false))
            .child(back(true))
    }
}

impl Calls {
    fn at(&self, i: usize) -> Option<&CallEntry> {
        self.list.as_ref()?.get(i)
    }
}
