//! Only request a portrait when its placeholder is on screen. Keep successes
//! and misses together so private photos don't cause repeated requests.
//! Stored portraits come from disk even before wasabi is connected.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use rune::{El, SurfaceFit, el};

use super::media::{Abort, Image, Lru};
use super::thread::avatar_size;
use super::{Icon, Wasabi, icon};
use crate::wa::Command;

struct Entry {
    image: Option<Image>,
    expires: Instant,
}

struct State {
    online: bool,
    cache: Lru<String, Entry>,
    pending: HashMap<String, Abort>,
    /// Asked while offline with nothing stored: ask again once connected.
    after_connecting: HashSet<String>,
}

/// Requests in flight at once. Stored portraits answer in milliseconds; the
/// WhatsApp side limits its own lookups.
const IN_FLIGHT: usize = 6;

/// Portraits kept in memory.
const KEPT: usize = 128;

impl State {
    fn can_load(&self, jid: &str) -> bool {
        !jid.is_empty()
            && self.pending.len() < IN_FLIGHT
            && !self.pending.contains_key(jid)
            && (self.online || !self.after_connecting.contains(jid))
    }
}

pub(super) struct Portraits {
    state: RefCell<State>,
}

impl Default for Portraits {
    fn default() -> Self {
        Self {
            state: RefCell::new(State {
                online: false,
                cache: Lru::new(KEPT),
                pending: HashMap::new(),
                after_connecting: HashSet::new(),
            }),
        }
    }
}

impl Portraits {
    pub fn set_online(&mut self, online: bool) {
        let state = self.state.get_mut();
        state.online = online;
        if online {
            state.after_connecting.clear();
        }
    }

    pub fn clear(&mut self) {
        let state = self.state.get_mut();
        state.pending.clear();
        state.after_connecting.clear();
        state.online = false;
        state.cache.clear();
    }
}

impl Wasabi {
    pub(super) fn portrait(&self, jid: &str, name: &str, size: f32) -> El {
        let mut state = self.portraits.state.borrow_mut();
        if let Some(entry) = state
            .cache
            .get(&jid.to_owned())
            .filter(|e| e.expires > Instant::now())
        {
            let pixels = entry.image.as_ref().map(|i| i.pixels.clone());
            drop(state);
            return match pixels {
                Some(pixels) => el()
                    .size(size, size)
                    .radius(size / 2.)
                    .pixels_fit(&pixels, SurfaceFit::Fill),
                None => avatar_size(name, size),
            };
        }
        if state.can_load(jid) {
            let request = self.request_portrait(jid.to_owned());
            state.pending.insert(jid.to_owned(), request);
        }
        drop(state);
        avatar_size(name, size)
    }

    fn request_portrait(&self, jid: String) -> Abort {
        let (reply, answer) = tokio::sync::oneshot::channel();
        let _ = self.commands.send(Command::Portrait {
            address: jid.clone(),
            reply,
        });
        let app = self.app.clone();
        Abort::spawn(async move {
            let answer = answer.await;
            app.update_if(move |this, _| {
                let state = this.portraits.state.get_mut();
                // Gone if the portraits were cleared meanwhile.
                if state.pending.remove(&jid).is_none() {
                    return false;
                }
                let Ok(preview) = answer else {
                    // Offline with nothing stored.
                    if !state.online {
                        state.after_connecting.insert(jid);
                    }
                    return true;
                };
                let life = if preview.is_some() { 3600 } else { 300 };
                let entry = Entry {
                    image: preview.and_then(Image::new),
                    expires: Instant::now() + Duration::from_secs(life),
                };
                state.cache.insert(jid, entry, 1);
                true
            });
        })
    }

    pub(super) fn own_photo(&self, size: f32) -> El {
        match self.own_jid.as_deref() {
            Some(jid) => self.portrait(jid, "You", size),
            None => icon(Icon::CircleUserRound, size),
        }
    }
}
