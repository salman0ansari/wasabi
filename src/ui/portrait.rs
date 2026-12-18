//! Only request a portrait when its placeholder is on screen. Keep successes
//! and misses together so private photos don't cause repeated requests.
use super::*;
use gpui::{App, RenderImage, img};
use std::cell::Cell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

struct Entry {
    image: Option<Arc<RenderImage>>,
    used: Cell<Instant>,
    expires: Instant,
}
#[derive(Default)]
pub(super) struct Portraits {
    pub online: bool,
    cache: HashMap<String, Entry>,
    pending: Option<gpui::Task<()>>,
}

impl Portraits {
    pub fn clear(&mut self, cx: &mut App) {
        self.pending = None;
        self.online = false;
        for entry in self.cache.drain().map(|(_, e)| e) {
            if let Some(image) = entry.image {
                cx.drop_image(image, None);
            }
        }
    }
    fn load(&mut self, jid: String, commands: UnboundedSender<Command>, cx: &mut Context<Self>) {
        if !self.online
            || self.pending.is_some()
            || self
                .cache
                .get(&jid)
                .is_some_and(|e| e.expires > Instant::now())
        {
            return;
        }
        let (reply, rx) = tokio::sync::oneshot::channel();
        let _ = commands.send(Command::Portrait {
            address: jid.clone(),
            reply,
        });
        self.pending = Some(cx.spawn(async move |this, cx| {
            let preview = rx.await.unwrap_or_default();
            cx.background_executor()
                .timer(Duration::from_millis(175))
                .await;
            this.update(cx, |this, cx| {
                this.pending = None;
                let now = Instant::now();
                let expires = now + Duration::from_secs(if preview.is_some() { 3600 } else { 300 });
                let image = preview.map(|p| Arc::new(RenderImage::new(p.frames)));
                let old = this.cache.insert(
                    jid,
                    Entry {
                        used: Cell::new(now),
                        expires,
                        image,
                    },
                );
                if let Some(image) = old.and_then(|e| e.image) {
                    cx.drop_image(image, None);
                }
                if this.cache.len() > 128
                    && let Some(key) = this
                        .cache
                        .iter()
                        .min_by_key(|(_, e)| e.used.get())
                        .map(|(k, _)| k.clone())
                    && let Some(image) = this.cache.remove(&key).and_then(|e| e.image)
                {
                    cx.drop_image(image, None);
                }
                cx.notify();
            })
            .ok();
        }));
    }
}

pub(super) fn portrait(
    photos: &Entity<Portraits>,
    commands: &UnboundedSender<Command>,
    jid: &str,
    name: &str,
    diameter: f32,
    cx: &App,
) -> gpui::AnyElement {
    let state = photos.read(cx);
    let now = Instant::now();
    if let Some(entry) = state.cache.get(jid).filter(|e| e.expires > now) {
        entry.used.set(now);
        return match &entry.image {
            Some(image) => img(image.clone())
                .flex_none()
                .size(px(diameter))
                .rounded_full()
                .object_fit(gpui::ObjectFit::Cover)
                .into_any_element(),
            None => avatar_size(name, diameter).into_any_element(),
        };
    }
    if !state.online || state.pending.is_some() || jid.is_empty() {
        return avatar_size(name, diameter).into_any_element();
    }
    let photos = photos.clone();
    let commands = commands.clone();
    let jid = jid.to_owned();
    div()
        .relative()
        .flex_none()
        .size(px(diameter))
        .child(avatar_size(name, diameter))
        .child(
            canvas(
                move |bounds, w, cx| {
                    if bounds.intersects(&w.content_mask().bounds) {
                        photos.update(cx, |cache, cx| cache.load(jid, commands, cx));
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .into_any_element()
}

impl Wasabi {
    pub(super) fn portrait(&self, jid: &str, name: &str, size: f32, cx: &App) -> gpui::AnyElement {
        portrait(&self.portraits, &self.commands, jid, name, size, cx)
    }
    pub(super) fn own_photo(&self, size: f32, cx: &App) -> gpui::AnyElement {
        match self.own_jid.as_deref() {
            Some(jid) => self.portrait(jid, "You", size, cx),
            None => icon(Icon::CircleUserRound, size).into_any_element(),
        }
    }
}
