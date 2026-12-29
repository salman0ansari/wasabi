//! What the screens share on top of Rune: background work, timers, text
//! fields and a few styling helpers.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune::{Color, Cursor, El, TextEdit, TextStyle, Tx, col, el, row, text};

use super::{Icon, Wasabi, frame, icon, theme};

/// Shared text: cheap to clone, and fine to send between threads.
pub(crate) type SharedString = Arc<str>;

/// The icon that starts a line in a list of settings or actions: the size
/// of those in the bar on the left, in a place 24 points wide.
pub(crate) fn line_icon(symbol: Icon, tint: Color) -> El {
    el().size(24., 24.)
        .center()
        .child(icon(symbol, 20.).color(tint))
}

/// The turning circle shown while something loads. It fades in after a
/// moment, so quick loads show nothing at all.
pub(crate) fn spinner(size: f32, tint: Color) -> El {
    el().key("spinner")
        .size(size, size)
        .role("progressbar")
        .label("Loading")
        .transition(rune::Transition::opacity())
        .enter_delay(0.15)
        .child(
            icon(Icon::LoaderCircle, size)
                .color(tint)
                // It says work is going on, so it turns under Reduce Motion too.
                .looping(rune::LoopSpec::rotation(0.9).essential(true)),
        )
}

/// A [`spinner`] in the middle of a part of a page.
pub(crate) fn loading() -> El {
    row()
        .w_full()
        .py(16.)
        .justify_center()
        .child(spinner(24., color(theme::accent())))
}

/// Background work whose result is still wanted. Dropping it drops the
/// result; `detach` lets it finish on its own.
#[must_use = "dropping a Task cancels it"]
pub(crate) struct Task(Option<Arc<AtomicBool>>);

impl Task {
    pub fn detach(mut self) {
        self.0 = None;
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        if let Some(cancelled) = &self.0 {
            cancelled.store(true, Ordering::Relaxed);
        }
    }
}

/// Run `work` away from the UI, then `done` with its result on the UI thread.
pub(crate) fn work<T: Send + 'static>(
    app: &rune::AppHandle<Wasabi>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut Wasabi, T, &mut Tx) + Send + 'static,
) -> Task {
    let cancelled = Arc::new(AtomicBool::new(false));
    let (app, flag) = (app.clone(), cancelled.clone());
    super::background().spawn_blocking(move || {
        if flag.load(Ordering::Relaxed) {
            return;
        }
        let result = work();
        app.update_if(move |this, tx| {
            let wanted = !flag.load(Ordering::Relaxed);
            if wanted {
                done(this, result, tx);
            }
            wanted
        });
    });
    Task(Some(cancelled))
}

/// Reading again what's on screen, one read at a time. Changes that come
/// while one runs are read together by the next, so a burst of them costs two
/// reads, and an older result can't land on top of a newer one.
#[derive(Default)]
pub(crate) struct Refresh {
    running: bool,
    again: bool,
}

impl Refresh {
    /// Whether to start now. If not, it's remembered for [`Self::end`].
    pub fn begin(&mut self) -> bool {
        self.again = self.running;
        !std::mem::replace(&mut self.running, true)
    }

    /// The read is over: whether more has changed since it began.
    pub fn end(&mut self) -> bool {
        self.running = false;
        std::mem::take(&mut self.again)
    }
}

/// Wait for a future (a channel reply, say), then run `done` on the UI thread.
pub(crate) fn wait<T: Send + 'static>(
    app: &rune::AppHandle<Wasabi>,
    future: impl Future<Output = T> + Send + 'static,
    done: impl FnOnce(&mut Wasabi, T, &mut Tx) + Send + 'static,
) -> Task {
    let cancelled = Arc::new(AtomicBool::new(false));
    let (app, flag) = (app.clone(), cancelled.clone());
    super::background().spawn(async move {
        let result = future.await;
        app.update_if(move |this, tx| {
            let wanted = !flag.load(Ordering::Relaxed);
            if wanted {
                done(this, result, tx);
            }
            wanted
        });
    });
    Task(Some(cancelled))
}

impl Wasabi {
    /// For the current account, `done` runs even when a read fails,
    /// and says whether there is anything new to draw.
    pub(crate) fn reread<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Wasabi, Option<T>, &mut Tx) -> bool + Send + 'static,
    ) {
        let app = self.app.clone();
        let generation = self.account_generation;
        super::background().spawn_blocking(move || {
            // A panic must not leave a `Refresh` waiting for this forever.
            let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            let fresh = read.ok().and_then(anyhow::Result::ok);
            app.update_if(move |this, tx| {
                this.account_generation == generation && done(this, fresh, tx)
            });
        });
    }

    /// A warm first page usually takes a fraction of a millisecond.
    /// Give it a small part of this frame, so we don't draw an empty
    /// thread and lay out the whole window twice for a local hit.
    /// Disk I/O stays on the worker, including after the budget runs out.
    pub(super) fn first_page<T: Default + Send + 'static>(
        &mut self,
        tx: &mut Tx,
        job: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Wasabi, T, &mut Tx) + Send + 'static,
    ) -> Option<Task> {
        // No buffer: either this handler takes the result, or dropping
        // the receiver hands it back to the normal cancellable UI task.
        // Moving the completion along with the page makes delivery exclusive.
        let (send, ready) = std::sync::mpsc::sync_channel(0);
        let task = self.work(
            move || {
                let page =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).unwrap_or_default();
                send.send((page, done)).err()
            },
            |this, deferred, tx| {
                if let Some(std::sync::mpsc::SendError((page, done))) = deferred {
                    done(this, page, tx);
                }
            },
        );
        match ready.recv_timeout(Duration::from_millis(2)) {
            Ok((page, done)) => {
                drop(task);
                done(self, page, tx);
                None
            }
            Err(_) => Some(task),
        }
    }

    /// [`work`] with this window's handle.
    pub(crate) fn work<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Wasabi, T, &mut Tx) + Send + 'static,
    ) -> Task {
        let generation = self.account_generation;
        work(&self.app, job, move |this, result, tx| {
            if this.account_generation == generation {
                done(this, result, tx);
            }
        })
    }

    /// [`wait`] with this window's handle.
    pub(crate) fn wait<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
        done: impl FnOnce(&mut Wasabi, T, &mut Tx) + Send + 'static,
    ) -> Task {
        let generation = self.account_generation;
        wait(&self.app, future, move |this, result, tx| {
            if this.account_generation == generation {
                done(this, result, tx);
            }
        })
    }

    /// Run `then` on the UI thread after a while.
    pub(crate) fn after(
        &self,
        delay: Duration,
        then: impl FnOnce(&mut Wasabi, &mut Tx) + Send + 'static,
    ) -> Task {
        self.wait(
            async move { tokio::time::sleep(delay).await },
            move |this, (), tx| then(this, tx),
        )
    }
}

/// A text field's state. `key` is its element key: `tx.focus(field.key, false)`.
///
/// Changes, typed or set from code, reach `Wasabi::field_changed` once per
/// turn; Enter reaches `Wasabi::field_submitted`.
pub(crate) struct TextField {
    pub key: &'static str,
    pub placeholder: String,
    pub edit: TextEdit,
    pub multiline: bool,
    /// The text `field_changed` last heard about.
    pub seen: String,
}

impl TextField {
    pub fn new(key: &'static str, placeholder: impl Into<String>) -> Self {
        TextField {
            key,
            placeholder: placeholder.into(),
            edit: TextEdit::new(""),
            multiline: false,
            seen: String::new(),
        }
    }

    /// Let Shift+Enter (and pasted text) start new lines.
    pub fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    pub fn text(&self) -> &str {
        &self.edit.text
    }

    /// Replace the text, with the cursor at the end.
    pub fn set(&mut self, text: &str) {
        self.edit.replace_text(text);
        self.edit.set_caret(text.len());
    }

    /// Put `text` where the cursor is, in place of any selection.
    pub fn insert(&mut self, text: &str) {
        self.edit.insert(text);
    }

    /// The field itself, unboxed. `get` finds it again in the state.
    pub fn view(&self, get: fn(&mut Wasabi) -> Option<&mut TextField>) -> El {
        let field = rune::text_input(&self.edit, BODY)
            .key(self.key)
            .label(self.placeholder.clone())
            .placeholder(self.placeholder.clone(), color(theme::muted()))
            .color(color(theme::text()))
            .caret_color(color(theme::accent()))
            .selection_color(color(theme::accent()).alpha(0.27))
            .on_edit_opt(move |s: &mut Wasabi| get(s).map(|f| &mut f.edit))
            .on_submit(move |s: &mut Wasabi, tx: &mut Tx| {
                let Some(field) = get(s) else { return };
                let (key, text) = (field.key, field.text().trim().to_owned());
                if !text.is_empty() {
                    s.field_submitted(key, text, tx);
                }
            });
        if self.multiline {
            field
        } else {
            field.single_line()
        }
    }
}

/// A round 40 px button holding a 24 px icon.
pub(crate) fn round_button(key: &'static str, label: &'static str, name: Icon) -> El {
    el().key(key)
        .size(40., 40.)
        .center()
        .radius(999.)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover_fill(color(theme::raised()))
        .press_scale(0.96)
        .child(icon(name, 20.).color(color(theme::text())))
}

/// The top of every side panel: 64 high, the title large. Buttons for the
/// right are added by the caller. The title moves the window.
pub(crate) fn header(back: Option<El>, title: impl Into<String>) -> El {
    let title = text(title.into())
        .font(style(22., 700.))
        .color(color(theme::text()))
        .truncate();
    let left = if back.is_some() { 12. } else { 20. };
    row()
        .h(64.)
        .pl(left)
        .pr(20.)
        .gap(8.)
        .center_y()
        .when_some(back, |d, back| d.child(back))
        .child(frame::drag(
            col()
                .grow(1.)
                .min_w(0.)
                .h_full()
                .justify_center()
                .child(title),
        ))
}

/// A row of a list: add it inside `px(10.)` so the highlight is inset.
pub(crate) fn list_row() -> El {
    row()
        .radius(12.)
        .px(10.)
        .gap(15.)
        .center_y()
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
}

/// A dialog's 40 px button: filled when it's the main one.
pub(crate) fn pill_button(id: &'static str, label: &'static str, fill: Option<u32>) -> El {
    let tint = color(match fill {
        Some(_) => theme::panel(),
        None => theme::accent(),
    });
    el().key(id)
        .h(40.)
        .px(24.)
        .center()
        .radius(999.)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .press_scale(0.96)
        .when_some(fill, |d, fill| d.fill(color(fill)).hover_brightness(1.08))
        .when(fill.is_none(), |d| {
            d.border(1., color(theme::border()))
                .hover_fill(color(theme::raised()))
        })
        .child(text(label).font(style(14., 600.)).color(tint))
}

/// The box a text field sits in: a pill, 40 high.
pub(crate) fn field_box(input: El) -> El {
    col()
        .min_h(40.)
        .justify_center()
        .px(16.)
        .py(10.)
        .radius(20.)
        .fill(color(theme::raised()))
        .child(input)
}

/// Body text, 14 px.
pub(crate) const BODY: TextStyle = TextStyle::new(14., 400.).lh(20.);
/// Small text, 12 px.
pub(crate) const SMALL: TextStyle = TextStyle::new(12., 400.).lh(16.);

/// A text style from a size and weight, with a comfortable line height.
pub(crate) const fn style(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(size * 1.43)
}

/// A theme colour: `color(theme::accent())`.
pub(crate) fn color(rgb: u32) -> Color {
    Color::srgb(rgb)
}

/// Builder steps that depend on something, as in `el().when(on, |e| ..)`.
pub(crate) trait When: Sized {
    fn when(self, on: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if on { f(self) } else { self }
    }
    fn when_some<T>(self, value: Option<T>, f: impl FnOnce(Self, T) -> Self) -> Self {
        match value {
            Some(value) => f(self, value),
            None => self,
        }
    }
}

impl When for El {}

#[cfg(test)]
mod tests {
    use super::Refresh;

    #[test]
    fn a_burst_of_changes_is_read_twice() {
        let mut refresh = Refresh::default();
        assert!(refresh.begin());
        assert!(!refresh.begin());
        assert!(!refresh.begin());
        assert!(refresh.end());
        assert!(refresh.begin());
        assert!(!refresh.end());
        assert!(refresh.begin());
    }
}
