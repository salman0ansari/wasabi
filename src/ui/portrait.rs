//! Only request a portrait when its placeholder is on screen. Keep successes
//! and misses together so private photos don't cause repeated requests.
//! Stored portraits come from disk even before wasabi is connected.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use rune::{El, SurfaceFit, el, text};

use super::media::{Abort, Image, Lru};
use super::rt::{color, style};
use super::{Icon, Wasabi, icon, theme};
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

    /// The small photo, if it has arrived and there is one.
    pub fn photo(&self, jid: &str) -> Option<rune::Pixels> {
        let mut state = self.state.borrow_mut();
        let entry = state.cache.get(jid)?;
        entry.image.as_ref().map(|i| i.pixels.clone())
    }

    pub fn release_images(&mut self) {
        let state = self.state.get_mut();
        state.pending.clear();
        state.after_connecting.clear();
        state.cache.clear();
    }

    pub fn clear(&mut self) {
        self.release_images();
        self.state.get_mut().online = false;
    }
}

impl Wasabi {
    pub(super) fn portrait(&self, jid: &str, name: &str, size: f32) -> El {
        let mut state = self.portraits.state.borrow_mut();
        if let Some(entry) = state.cache.get(jid).filter(|e| e.expires > Instant::now()) {
            let pixels = entry.image.as_ref().map(|i| i.pixels.clone());
            drop(state);
            return match pixels {
                Some(pixels) => el()
                    .size(size, size)
                    .radius(size / 2.)
                    .pixels_fit(&pixels, SurfaceFit::Fill),
                None => placeholder(jid, name, size),
            };
        }
        if state.can_load(jid) {
            let request = self.request_portrait(jid.to_owned());
            state.pending.insert(jid.to_owned(), request);
        }
        drop(state);
        placeholder(jid, name, size)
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
            Some(jid) => self.portrait(jid, self.own_name.as_deref().unwrap_or("You"), size),
            None => icon(Icon::CircleUserRound, size),
        }
    }
}

/// What stands in for a photo, as WhatsApp draws it: a tint of a colour of
/// one's own with initials or a picture in a stronger shade of the same.
pub(super) fn placeholder(jid: &str, name: &str, diameter: f32) -> El {
    let hue = name
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32))
        % 360;
    let (back, front) = if theme::is_dark() {
        (shade(hue as f32, 0.35, 0.21), shade(hue as f32, 0.65, 0.74))
    } else {
        (shade(hue as f32, 0.55, 0.86), shade(hue as f32, 0.60, 0.28))
    };
    let letters = initials(name);
    let disc = el()
        .size(diameter, diameter)
        .radius(diameter / 2.)
        .center()
        .fill(back);
    let symbol = if jid.ends_with("@g.us") {
        Some(icon(Icon::Users, diameter * 0.55))
    } else if letters.is_empty() {
        // A bare number has no letters to show.
        Some(icon(Icon::CircleUserRound, diameter * 0.6))
    } else {
        None
    };
    match symbol {
        Some(symbol) => disc.child(symbol.color(front)),
        None => disc.child(
            text(letters)
                .font(style(diameter * 0.36, 500.))
                .color(front),
        ),
    }
}

/// The first letters of the first two words; none for a phone number.
fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
        .filter(|c| c.is_alphabetic())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// A colour from hue (degrees), saturation and lightness.
fn shade(hue: f32, s: f32, l: f32) -> rune::Color {
    let channel = |n: f32| {
        let k = (n + hue / 30.) % 12.;
        let a = s * f32::min(l, 1. - l);
        let v = l - a * (k - 3.).min(9. - k).clamp(-1., 1.);
        (v * 255.).round() as u32
    };
    color(channel(0.) << 16 | channel(8.) << 8 | channel(4.))
}

#[cfg(test)]
mod tests {
    use super::initials;

    #[test]
    fn people_get_two_initials_and_numbers_none() {
        assert_eq!(initials("asha rao kumar"), "AR");
        assert_eq!(initials("Tom"), "T");
        assert_eq!(initials("(Work) Priya"), "WP");
        assert_eq!(initials("+91 98765 43210"), "");
    }
}
