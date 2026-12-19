//! Only request a portrait when its placeholder is on screen. Keep successes
//! and misses together so private photos don't cause repeated requests.
//! Stored portraits come from disk even before wasabi is connected.
use super::*;
use gpui::{App, RenderImage, img};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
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
    pending: HashMap<String, gpui::Task<()>>,
    /// Asked while offline with nothing stored: ask again once connected.
    after_connecting: HashSet<String>,
}

/// Requests in flight at once. Stored portraits answer in milliseconds; the
/// WhatsApp side limits its own lookups.
const IN_FLIGHT: usize = 6;

impl Portraits {
    pub fn set_online(&mut self, online: bool, cx: &mut Context<Self>) {
        self.online = online;
        if online && !self.after_connecting.is_empty() {
            self.after_connecting.clear();
            cx.notify();
        }
    }
    fn can_load(&self, jid: &str) -> bool {
        !jid.is_empty()
            && self.pending.len() < IN_FLIGHT
            && !self.pending.contains_key(jid)
            && (self.online || !self.after_connecting.contains(jid))
    }
    pub fn clear(&mut self, cx: &mut App) {
        self.pending.clear();
        self.after_connecting.clear();
        self.online = false;
        for entry in self.cache.drain().map(|(_, e)| e) {
            if let Some(image) = entry.image {
                cx.drop_image(image, None);
            }
        }
    }
    fn load(&mut self, jid: String, commands: UnboundedSender<Command>, cx: &mut Context<Self>) {
        if !self.can_load(&jid)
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
        let key = jid.clone();
        let task = cx.spawn(async move |this, cx| {
            let answer = rx.await;
            this.update(cx, |this, cx| {
                this.pending.remove(&jid);
                let Ok(preview) = answer else {
                    // Offline with nothing stored.
                    if !this.online {
                        this.after_connecting.insert(jid);
                    }
                    cx.notify();
                    return;
                };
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
        });
        self.pending.insert(key, task);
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
    if !state.can_load(jid) {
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
