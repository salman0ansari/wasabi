//! What the screens share on top of Rune: background work, timers, text
//! fields and a few styling helpers.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune::{Color, El, TextEdit, TextStyle, Tx};

use super::{Wasabi, theme};

/// Shared text: cheap to clone, and fine to send between threads.
pub(crate) type SharedString = Arc<str>;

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
    /// [`work`] with this window's handle.
    pub(crate) fn work<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Wasabi, T, &mut Tx) + Send + 'static,
    ) -> Task {
        work(&self.app, job, done)
    }

    /// [`wait`] with this window's handle.
    pub(crate) fn wait<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
        done: impl FnOnce(&mut Wasabi, T, &mut Tx) + Send + 'static,
    ) -> Task {
        wait(&self.app, future, done)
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
