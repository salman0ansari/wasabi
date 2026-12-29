//! Photos and stickers: decoded the first time they're drawn, kept in a
//! bounded cache, and shown in bubbles or in the viewer.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rune::{
    Cursor, Drag, Edge, El, Phase, Pixels, SurfaceFit, Transition, Tx, WheelEvent, col, el, row,
    text,
};
use tokio::sync::{mpsc::UnboundedSender, oneshot, watch};

use super::rt::{BODY, SMALL, SharedString, When, color, style};
use super::{Icon, Wasabi, icon, theme, video};
use crate::media::{Fit, LoadError, Preview};
use crate::model::{Kind, MediaKey, Message};
use crate::wa::Command;

/// Decoded pictures kept in memory, by the size of their pixels.
const CACHE_BYTES: usize = 64 << 20;

/// Stops a spawned task when dropped, along with whatever it was waiting on.
pub(super) struct Abort(tokio::task::AbortHandle);

impl Abort {
    pub fn spawn(task: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(super::background().spawn(task).abort_handle())
    }
}

impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Held<V> {
    value: V,
    cost: usize,
    used: u64,
}

/// A cache that drops what was used longest ago once it costs too much.
/// Whatever was drawn since the last two additions is on screen, so it
/// stays: dropping it would only load it again, forever.
pub(super) struct Lru<K, V> {
    entries: HashMap<K, Held<V>>,
    budget: usize,
    total: usize,
    /// Counts the additions that cost something.
    epoch: u64,
}

impl<K: Clone + Eq + Hash, V> Lru<K, V> {
    pub fn new(budget: usize) -> Self {
        Self {
            entries: HashMap::new(),
            budget,
            total: 0,
            epoch: 0,
        }
    }

    /// Look an entry up, marking it as used.
    pub fn get<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: std::borrow::Borrow<Q>,
    {
        let epoch = self.epoch;
        self.entries.get_mut(key).map(|held| {
            held.used = epoch;
            &mut held.value
        })
    }

    pub fn insert(&mut self, key: K, value: V, cost: usize) {
        self.remove(&key);
        let used = self.epoch;
        self.entries.insert(
            key.clone(),
            Held {
                value,
                cost: 0,
                used,
            },
        );
        self.charge(&key, cost);
    }

    /// Set what an entry costs, making room for it.
    pub fn charge(&mut self, key: &K, cost: usize) {
        let Some(held) = self.entries.get_mut(key) else {
            return;
        };
        self.total = self.total - held.cost + cost;
        held.cost = cost;
        if cost == 0 {
            return;
        }
        self.epoch += 1;
        held.used = self.epoch;
        while self.total > self.budget {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, e)| e.cost > 0 && e.used + 1 < self.epoch)
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            self.remove(&oldest);
        }
    }

    pub fn remove(&mut self, key: &K) {
        if let Some(held) = self.entries.remove(key) {
            self.total -= held.cost;
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total = 0;
    }

    /// Forget entries that cost nothing, match `stale`, and haven't been
    /// used for a while.
    fn forget(&mut self, stale: impl Fn(&V) -> bool) {
        let epoch = self.epoch;
        self.entries
            .retain(|_, e| e.cost > 0 || e.used + 8 >= epoch || !stale(&e.value));
    }
}

/// Whether animated stickers move by themselves.
static ANIMATE: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::Sender::new(true));

/// Focus is independent of the animation preference. A hovered sticker
/// must stop too when the window is no longer in use.
static FOCUSED: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::Sender::new(false));

pub(super) fn set_focused(focused: bool) {
    FOCUSED.send_if_modified(|now| std::mem::replace(now, focused) != focused);
}

/// Applies to stickers already on screen too.
pub(super) fn set_animate(on: bool) {
    ANIMATE.send_if_modified(|now| std::mem::replace(now, on) != on);
}

/// Step through `frames` frames while `animate` or `hovered` says so, and
/// rest on the first otherwise.
async fn animate(
    delays: Vec<Duration>,
    mut animate: watch::Receiver<bool>,
    mut hovered: watch::Receiver<bool>,
    mut focused: watch::Receiver<bool>,
    show: impl Fn(usize),
) {
    let mut at = 0;
    loop {
        if !*focused.borrow_and_update() {
            if focused.changed().await.is_err() {
                return;
            }
            continue;
        }
        if !(*animate.borrow_and_update() || *hovered.borrow_and_update()) {
            if at != 0 {
                at = 0;
                show(at);
            }
            let changed = tokio::select! {
                changed = animate.changed() => changed,
                changed = hovered.changed() => changed,
            };
            if changed.is_err() {
                return;
            }
            continue;
        }
        tokio::select! {
            _ = tokio::time::sleep(delays[at]) => {}
            changed = focused.changed() => {
                if changed.is_err() { return; }
                continue;
            }
        }
        at = (at + 1) % delays.len();
        show(at);
    }
}

/// Decoded pixels, and what plays them if they're an animated sticker.
pub(super) struct Image {
    pub pixels: Pixels,
    bytes: usize,
    playing: Option<Abort>,
    /// Says the pointer is over it, for when stickers don't move by themselves.
    hovered: Option<watch::Sender<bool>>,
}

impl Image {
    pub fn new(preview: Preview) -> Option<Self> {
        let mut frames: Vec<(Duration, u32, u32, Vec<u8>)> = preview
            .frames
            .into_iter()
            .map(|frame| {
                let delay = Duration::from(frame.delay());
                let buffer = frame.into_buffer();
                let (width, height) = buffer.dimensions();
                (delay, width, height, buffer.into_raw())
            })
            .collect();
        let bytes = frames.iter().map(|f| f.3.len()).sum();
        if frames.len() < 2 {
            let (_, width, height, rgba) = frames.pop()?;
            return Some(Self {
                pixels: Pixels::from_rgba(width, height, rgba),
                bytes,
                playing: None,
                hovered: None,
            });
        }
        let frames: Vec<(Duration, u32, u32, Arc<[u8]>)> = frames
            .into_iter()
            .map(|(delay, w, h, rgba)| (delay, w, h, rgba.into()))
            .collect();
        let (_, width, height, first) = &frames[0];
        let pixels = Pixels::from_shared(*width, *height, first.clone());
        let shown = pixels.clone();
        let delays = frames.iter().map(|f| f.0).collect();
        let (hovered, over) = watch::channel(false);
        let playing = Abort::spawn(animate(
            delays,
            ANIMATE.subscribe(),
            over,
            FOCUSED.subscribe(),
            move |at| {
                let (_, width, height, rgba) = &frames[at];
                shown.set_shared(*width, *height, rgba.clone());
            },
        ));
        Some(Self {
            pixels,
            bytes,
            playing: Some(playing),
            hovered: Some(hovered),
        })
    }

    pub fn hover(&self, over: bool) {
        if let Some(hovered) = &self.hovered {
            hovered.send_replace(over);
        }
    }
}

#[derive(Default)]
struct Picture {
    request: Option<Abort>,
    image: Option<Image>,
    thumbnail: bool,
    error: Option<LoadError>,
}

/// What there is to draw of a picture right now.
#[derive(Default)]
struct Seen {
    pixels: Option<Pixels>,
    thumbnail: bool,
    error: Option<LoadError>,
}

impl Picture {
    fn loading(request: Abort) -> Self {
        Self {
            request: Some(request),
            ..Default::default()
        }
    }

    fn arrived(&mut self, result: Result<Preview, LoadError>) {
        self.request = None;
        match result {
            Ok(preview) => {
                self.thumbnail = preview.thumbnail;
                self.image = Image::new(preview);
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn bytes(&self) -> usize {
        self.image.as_ref().map_or(0, |i| i.bytes)
    }

    fn seen(&self) -> Seen {
        Seen {
            pixels: self.image.as_ref().map(|i| i.pixels.clone()),
            thumbnail: self.thumbnail,
            error: self.error,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Slot {
    /// In a message bubble, and whether from the HD copy.
    Bubble(MediaKey, bool),
    /// Small, its longer side in pixels: the viewer's strip and the
    /// sticker grid.
    Thumb(MediaKey, u32),
    /// A link card's thumbnail, by its address.
    Link(SharedString),
    /// The picture a video message carries.
    Video(MediaKey),
}

/// The decoded pictures of bubbles, strips and link cards.
pub(super) struct Pictures {
    cache: RefCell<Lru<Slot, Picture>>,
    /// Rows whose photo was clicked, to download with auto-download off.
    asked: HashSet<i64>,
}

impl Default for Pictures {
    fn default() -> Self {
        Self {
            cache: RefCell::new(Lru::new(CACHE_BYTES)),
            asked: HashSet::new(),
        }
    }
}

impl Pictures {
    /// The photo is here now, so the previews of it can go.
    fn drop_previews(&mut self, key: &MediaKey) {
        let cache = self.cache.get_mut();
        let previews: Vec<Slot> = cache
            .entries
            .iter()
            .filter(|(slot, held)| {
                matches!(slot, Slot::Bubble(k, _) | Slot::Thumb(k, _) if k == key)
                    && held.value.thumbnail
            })
            .map(|(slot, _)| slot.clone())
            .collect();
        for slot in previews {
            cache.remove(&slot);
        }
    }

    /// Animated pictures keep advancing their pixels without a redraw.
    /// Don't let cached stickers from previous chats keep timers alive.
    pub(super) fn leave_chat(&mut self) {
        let cache = self.cache.get_mut();
        cache.entries.retain(|_, held| {
            // A pending preview might itself be an animation.
            let keep = held.value.request.is_none()
                && !held
                    .value
                    .image
                    .as_ref()
                    .is_some_and(|i| i.playing.is_some());
            if !keep {
                cache.total -= held.cost;
            }
            keep
        });
    }

    /// Forget everything decoded, to load it again as it's drawn.
    pub(super) fn reload(&mut self) {
        self.cache.get_mut().clear();
    }
}

/// Ask for a photo; `done` gets it on the UI thread and says whether to
/// redraw. `shrink` scales it down to that longer side.
fn request(
    app: &rune::AppHandle<Wasabi>,
    commands: &UnboundedSender<Command>,
    key: MediaKey,
    (fit, hd, fetch): (Fit, bool, bool),
    shrink: Option<u32>,
    done: impl FnOnce(&mut Wasabi, Result<Preview, LoadError>) -> bool + Send + 'static,
) -> Abort {
    let (reply, result) = oneshot::channel();
    let _ = commands.send(Command::LoadMedia {
        key,
        fit,
        hd,
        fetch,
        reply,
    });
    let app = app.clone();
    Abort::spawn(async move {
        let mut result = result.await.unwrap_or(Err(LoadError::Retry));
        if let (Some(side), Ok(preview)) = (shrink, &mut result) {
            for frame in &mut preview.frames {
                let (w, h) = frame.buffer().dimensions();
                let scale = side as f32 / w.max(h) as f32;
                if scale < 1. {
                    let small = image::imageops::thumbnail(
                        frame.buffer(),
                        ((w as f32 * scale) as u32).max(1),
                        ((h as f32 * scale) as u32).max(1),
                    );
                    *frame = image::Frame::from_parts(small, 0, 0, frame.delay());
                }
            }
        }
        app.update_if(move |this, _| done(this, result));
    })
}

/// The cache's small copy of a photo shown `side` points wide, sharp on 2x
/// screens.
fn small(key: MediaKey, side: f32) -> Slot {
    Slot::Thumb(key, (side * 2.) as u32)
}

impl Wasabi {
    /// A small copy of a photo or sticker, to show `side` points wide.
    /// None until it has loaded; drawing it starts that.
    pub(super) fn picture(&self, key: &MediaKey, side: f32) -> Option<Pixels> {
        let slot = small(key.clone(), side);
        match self.look(&slot) {
            Some(seen) => seen.pixels,
            None => {
                self.load_picture(slot, true);
                None
            }
        }
    }

    /// The pointer came over, or left, a sticker drawn by [`Self::picture`].
    pub(super) fn hover_picture(&mut self, key: &MediaKey, side: f32, over: bool) {
        self.hover_slot(&small(key.clone(), side), over);
    }

    fn hover_slot(&mut self, slot: &Slot, over: bool) {
        let picture = self.pictures.cache.get_mut().get(slot);
        if let Some(image) = picture.and_then(|p| p.image.as_ref()) {
            image.hover(over);
        }
    }

    fn look(&self, slot: &Slot) -> Option<Seen> {
        self.pictures.cache.borrow_mut().get(slot).map(|p| p.seen())
    }

    /// Start loading a photo, unless it's here or on its way. Without
    /// `fetch` it isn't downloaded: only what's already here is shown.
    fn load_picture(&self, slot: Slot, fetch: bool) {
        if self.pictures.cache.borrow_mut().get(&slot).is_some() {
            return;
        }
        let (key, hd, shrink) = match &slot {
            Slot::Bubble(key, hd) => (key.clone(), *hd, None),
            Slot::Thumb(key, side) => (key.clone(), false, Some(*side)),
            Slot::Link(_) | Slot::Video(_) => return,
        };
        let at = slot.clone();
        let request = request(
            &self.app,
            &self.commands,
            key,
            (Fit::Bubble, hd, fetch),
            shrink,
            move |this, result| this.picture_arrived(at, result),
        );
        let mut cache = self.pictures.cache.borrow_mut();
        cache.insert(slot, Picture::loading(request), 0);
    }

    /// Decode a link card's thumbnail, unless it's here or on its way.
    fn load_link(&self, slot: Slot, bytes: Arc<[u8]>) {
        if self.pictures.cache.borrow_mut().get(&slot).is_some() {
            return;
        }
        let app = self.app.clone();
        let at = slot.clone();
        let request = Abort::spawn(async move {
            let decoded = tokio::task::spawn_blocking(move || {
                crate::media::decode(&bytes).map(|p| Preview::new(p, true))
            })
            .await;
            let result = decoded.ok().flatten().ok_or(LoadError::Unavailable);
            app.update_if(move |this, _| this.picture_arrived(at, result));
        });
        let mut cache = self.pictures.cache.borrow_mut();
        cache.insert(slot, Picture::loading(request), 0);
    }

    /// Decode a video's embedded picture, once.
    pub(super) fn thumbnail_pixels(&self, key: MediaKey, bytes: &Arc<[u8]>) -> Option<Pixels> {
        let slot = Slot::Video(key);
        match self.look(&slot) {
            Some(seen) => seen.pixels,
            None => {
                self.load_link(slot, bytes.clone());
                None
            }
        }
    }

    fn picture_arrived(&mut self, slot: Slot, result: Result<Preview, LoadError>) -> bool {
        let cache = self.pictures.cache.get_mut();
        let Some(picture) = cache.get(&slot) else {
            return false;
        };
        picture.arrived(result);
        let bytes = picture.bytes();
        cache.charge(&slot, bytes);
        // Failures long out of sight are tried again when next drawn.
        cache.forget(|p| p.error.is_some());
        true
    }
}

/// A photo of its own, outside the cache: the viewer's full-size copy, and
/// the one on a Status post. Dropping it drops the download.
pub(super) struct Photo(Arc<Mutex<Picture>>);

impl Photo {
    pub fn load(
        key: MediaKey,
        app: &rune::AppHandle<Wasabi>,
        commands: &UnboundedSender<Command>,
    ) -> Self {
        let photo = Self(Default::default());
        let weak = Arc::downgrade(&photo.0);
        let shown = key.clone();
        let request = request(
            app,
            commands,
            key,
            (Fit::Full, true, true),
            None,
            move |this, result| {
                if result.as_ref().is_ok_and(|p| !p.thumbnail) {
                    this.pictures.drop_previews(&shown);
                }
                let Some(picture) = weak.upgrade() else {
                    return false;
                };
                let photo = Photo(picture);
                let mut picture = photo.lock();
                picture.arrived(result);
                // Opened to be looked at, so it moves whatever the setting.
                if let Some(image) = &picture.image {
                    image.hover(true);
                }
                true
            },
        );
        photo.lock().request = Some(request);
        photo
    }

    fn ready(preview: Preview) -> Self {
        let mut picture = Picture::default();
        picture.arrived(Ok(preview));
        Self(Arc::new(Mutex::new(picture)))
    }

    fn lock(&self) -> MutexGuard<'_, Picture> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fitted inside `room` (width, height), never enlarged.
    pub fn render(&self, room: (f32, f32)) -> El {
        let seen = self.lock().seen();
        match seen.pixels {
            Some(pixels) => {
                let (w, h) = dimensions(&pixels);
                let scale = (room.0 / w).min(room.1 / h).min(1.);
                el().size(w * scale, h * scale)
                    .radius(8.)
                    .pixels_fit(&pixels, SurfaceFit::Fit)
            }
            None => super::centered(waiting(seen.error)),
        }
    }
}

fn dimensions(pixels: &Pixels) -> (f32, f32) {
    let (w, h) = pixels.size();
    (w.max(1) as f32, h.max(1) as f32)
}

fn waiting(error: Option<LoadError>) -> El {
    if error.is_none() {
        return super::rt::spinner(40., color(0xffffff));
    }
    text("Photo unavailable").font(BODY).color(color(0xffffff))
}

pub(super) struct Viewer {
    pub(super) key: MediaKey,
    photo: Photo,
    /// Set instead of a photo when it's a video.
    pub(super) video: Option<Box<video::Video>>,
    /// The smaller copy from the chat, shown until the full one is ready.
    placeholder: Option<Pixels>,
    zoom: Zoom,
    opened: Instant,
}

/// A photo already here opens sooner than this; only a download takes
/// longer, and then the viewer says so.
const SLOW: Duration = Duration::from_millis(700);

/// Height of the thumbnail strip along the bottom of the viewer.
const STRIP: f32 = 100.;
/// Side of a thumbnail in the strip.
const THUMB: f32 = 66.;

struct Zoom {
    /// How many times larger than fitted in the window: 1 or more.
    scale: f32,
    // Focal point in photo coordinates, relative to the centre.
    focus: (f32, f32),
}

/// The most a photo is enlarged, and by how much each press of the zoom
/// buttons does.
const MOST_ZOOM: f32 = 5.;
const ZOOM_STEP: f32 = 1.5;

impl Default for Zoom {
    fn default() -> Self {
        Self {
            scale: 1.,
            focus: (0., 0.),
        }
    }
}

impl Zoom {
    fn active(&self) -> bool {
        self.scale > 1.
    }

    /// Enlarge by `times`, or shrink if it's less than 1. Back at the size
    /// that fits, the photo is centred again.
    fn by(&mut self, times: f32) {
        self.scale = (self.scale * times).clamp(1., MOST_ZOOM);
        if self.scale < 1.05 {
            *self = Self::default();
        }
    }
}

pub(super) fn thumb_key(row: i64) -> String {
    format!("viewer-thumb-{row}")
}

impl Wasabi {
    pub(super) fn viewer_messages(&self, viewer: &Viewer) -> &[Message] {
        self.thread
            .as_ref()
            .filter(|t| viewer.still_present(&t.messages))
            .map_or(self.info.items.as_slice(), |t| t.messages.as_slice())
    }

    pub(super) fn step_photo(&mut self, forward: bool, tx: &mut Tx) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        let photos = chat_media(self.viewer_messages(viewer), &viewer.key);
        let Some(index) = photos.iter().position(|m| m.row == viewer.key.row) else {
            return;
        };
        let n = photos.len();
        if n < 2 {
            return;
        }
        // The ends are ends, as on WhatsApp.
        let next = if forward {
            index + 1
        } else {
            index.wrapping_sub(1)
        };
        if next >= n {
            return;
        }
        let key = photos[next].media_key();
        self.open_photo(key, tx);
    }

    pub(super) fn open_photo(&mut self, key: MediaKey, tx: &mut Tx) {
        self.open_photo_over(key, None, tx);
    }

    /// Open the viewer on a photo at full size, showing `placeholder` while
    /// it loads.
    fn open_photo_over(&mut self, key: MediaKey, placeholder: Option<Pixels>, tx: &mut Tx) {
        let shown = self.thread.iter().flat_map(|t| t.messages.iter());
        let video = shown
            .chain(self.info.items.iter())
            .find(|m| m.kind == Kind::Video && m.media_key() == key)
            .cloned();
        if let Some(video) = video {
            return self.open_video(&video, tx);
        }
        // The copy in the chat, if it's loaded, until the full one is.
        let placeholder = placeholder.or_else(|| {
            [true, false]
                .into_iter()
                .find_map(|hd| self.look(&Slot::Bubble(key.clone(), hd))?.pixels)
        });
        let photo = Photo::load(key.clone(), &self.app, &self.commands);
        // The strip keeps its place while stepping; only bring this one in.
        tx.scroll_into_view_in("viewer-strip", thumb_key(key.row));
        // The arrow keys step through photos, not through the message box.
        tx.blur();
        self.viewer = Some(Viewer {
            key,
            photo,
            video: None,
            placeholder,
            zoom: Zoom::default(),
            opened: Instant::now(),
        });
        // Draw again then, in case it's still loading.
        self.after(SLOW, |_, _| {}).detach();
    }
}

/// What the viewer steps through: every photo, GIF and video of the open
/// chat that has its original, in chat order. Stickers aren't among them,
/// except one that is open.
///
/// A thread includes rows retained as placeholders by plugins. Do not
/// expose their originals through the previous and next photo controls.
fn chat_media<'a>(messages: &'a [Message], key: &MediaKey) -> Vec<&'a Message> {
    let mut photos: Vec<_> = messages
        .iter()
        .filter(|m| {
            m.chat_jid == key.chat
                && (matches!(m.kind, Kind::Image | Kind::Video)
                    || m.kind == Kind::Sticker && m.row == key.row)
                && m.has_original
                && !m
                    .plugin
                    .as_ref()
                    .is_some_and(|p| p.hidden_by.is_some() || p.replaced.is_some())
        })
        .collect();
    // The gallery reads newest first, the conversation oldest first.
    photos.sort_unstable_by_key(|m| (m.ts, m.row));
    photos
}

impl Viewer {
    pub fn once(key: MediaKey, preview: Preview) -> Self {
        Self {
            key,
            photo: Photo::ready(preview),
            video: None,
            placeholder: None,
            zoom: Zoom::default(),
            opened: Instant::now(),
        }
    }

    pub fn video(key: MediaKey, video: video::Video) -> Self {
        Self {
            key,
            photo: Photo(Default::default()),
            video: Some(Box::new(video)),
            placeholder: None,
            zoom: Zoom::default(),
            opened: Instant::now(),
        }
    }

    pub fn still_present(&self, messages: &[Message]) -> bool {
        messages.iter().any(|m| {
            m.row == self.key.row
                && matches!(
                    m.kind,
                    Kind::Image | Kind::Sticker | Kind::Video | Kind::ViewOnce
                )
                && m.media_key() == self.key
        })
    }

    pub fn render(&self, app: &Wasabi) -> El {
        let (vw, vh) = app.window.get();
        let messages = app.viewer_messages(self);
        let photos = chat_media(messages, &self.key);
        // View-once photos aren't in the list, so they get no strip.
        let index = photos.iter().position(|m| m.row == self.key.row);
        let strip = index.map(|index| strip(app, &photos, index));
        let strip_h = if strip.is_some() { STRIP } else { 0. };
        let seen = self.photo.lock().seen();
        let current = messages.iter().find(|m| m.media_key() == self.key).cloned();
        let loading_hd = seen.pixels.is_none()
            && seen.error.is_none()
            && current
                .as_ref()
                .is_some_and(|m| m.details.hd && m.kind == Kind::Image);
        let image = seen.pixels.or_else(|| self.placeholder.clone());
        // Fit the whole photo in the window, keeping its shape.
        let photo = image.as_ref().map(|image| {
            let (w, h) = dimensions(image);
            // Room left inside the padding, never enlarged past the original.
            let room_w = (vw - 160.).max(1.);
            // Between the 64 px top bar and the strip, with a margin.
            let room_h = (vh - 64. - strip_h - 48.).max(1.);
            // An HD photo's small copy already takes the room HD will.
            let most = if loading_hd { f32::INFINITY } else { 1. };
            let scale = (room_w / w).min(room_h / h).min(most);
            let (w, h) = (w * scale, h * scale);
            let t = self.zoom.scale - 1.;
            let (x, y) = self.zoom.focus;
            // The middle of the room between the bar and the strip.
            let cy = (vh + 64. - strip_h) * 0.5;
            el().key(format!("zoom-photo-{}", self.key.row))
                .absolute(
                    (vw - w * (1. + t)) * 0.5 - x * t * w,
                    cy - h * (1. + t) * 0.5 - y * t * h,
                )
                .size(w * (1. + t), h * (1. + t))
                .pixels_fit(image, SurfaceFit::Fit)
                .motion(rune::tok::motion::SNAPPY)
                .transition(Transition::opacity().combined(Transition::scale(0.92)))
                .cursor(Cursor::Pointer)
                .label("Zoom photo")
                // A click zooms in on that spot, or out; a drag moves
                // around a zoomed photo.
                .on_drag(move |s: &mut Wasabi, d: &mut Drag, _| {
                    let Some(viewer) = s.viewer.as_mut() else {
                        return;
                    };
                    let moved = d.dx.abs() > 4. || d.dy.abs() > 4.;
                    match d.phase {
                        Phase::Down => {
                            let (x, y) = viewer.zoom.focus;
                            d.set_data_xy([x, y]);
                        }
                        Phase::Move => {
                            if viewer.zoom.active() && moved {
                                let [x, y] = d.data_xy();
                                let past = viewer.zoom.scale - 1.;
                                viewer.zoom.focus = (
                                    (x - d.dx / (w * past)).clamp(-0.5, 0.5),
                                    (y - d.dy / (h * past)).clamp(-0.5, 0.5),
                                );
                            }
                        }
                        Phase::Up => {
                            if moved || d.cancelled() {
                                return;
                            }
                            if viewer.zoom.active() {
                                viewer.zoom = Zoom::default();
                            } else {
                                let [px, py] = d.window_point();
                                viewer.zoom.focus = (
                                    ((px - vw * 0.5) / w).clamp(-0.5, 0.5),
                                    ((py - cy) / h).clamp(-0.5, 0.5),
                                );
                                viewer.zoom.scale = 2.;
                            }
                        }
                    }
                })
        });
        let stage = self
            .video
            .as_deref()
            .map(|v| video::stage(app, self, v, strip_h));
        let is_video = stage.is_some();
        el().key("photo-viewer")
            .size(vw, vh)
            .fill(color(0x0b0c0e))
            .hit()
            .cursor(Cursor::Pointer)
            .label("Close viewer")
            .when(is_video, |d| {
                d.on_pointer_move(|s: &mut Wasabi, _| video::pointer_moved(s))
            })
            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.cancel(tx))
            // The wheel zooms; a trackpad moves around a zoomed photo.
            .on_wheel(move |s: &mut Wasabi, e: WheelEvent, _| {
                let Some(viewer) = s.viewer.as_mut() else {
                    return false;
                };
                // The strip scrolls itself.
                if e.y > vh - strip_h {
                    return false;
                }
                let zoom = &mut viewer.zoom;
                if e.precise && zoom.active() {
                    zoom.focus = (
                        (zoom.focus.0 - e.dx / vw).clamp(-0.5, 0.5),
                        (zoom.focus.1 - e.dy / vh).clamp(-0.5, 0.5),
                    );
                } else if e.dy > 0. {
                    if !zoom.active() {
                        zoom.focus = (
                            (e.x / vw - 0.5).clamp(-0.5, 0.5),
                            (e.y / vh - 0.5).clamp(-0.5, 0.5),
                        );
                    }
                    zoom.by(1.25);
                } else if e.dy < 0. {
                    zoom.by(1. / 1.25);
                }
                true
            })
            .transition(Transition::opacity())
            .when(image.is_none() && !is_video, |d| {
                d.child(
                    el().pin(Some(0.), Some(0.), Some(0.), Some(0.))
                        .center()
                        .child(waiting(seen.error)),
                )
            })
            .children(photo)
            .when(
                loading_hd && image.is_some() && self.opened.elapsed() >= SLOW,
                |d| {
                    d.child(
                        row()
                            .key("viewer-hd")
                            .pin(Some(0.), None, Some(0.), Some(strip_h + 32.))
                            .justify_center()
                            .child(
                                row()
                                    .h(32.)
                                    .px(12.)
                                    .gap(8.)
                                    .center_y()
                                    .radius(16.)
                                    .fill(color(0x000000).alpha(0.6))
                                    .child(super::rt::spinner(16., color(0xffffff)))
                                    .child(text("Loading HD").font(SMALL).color(color(0xffffff))),
                            ),
                    )
                },
            )
            .children(stage.into_iter().flatten())
            .when_some(index.filter(|_| photos.len() > 1), |d, index| {
                d.child(step_button(false, index > 0, (vw, vh)))
                    .child(step_button(true, index + 1 < photos.len(), (vw, vh)))
            })
            // Slides up from below the window, as on WhatsApp.
            .children(strip)
            .child(top_bar(
                app,
                current,
                (!is_video).then_some(self.zoom.scale),
            ))
    }
}

/// The chat's photos along the bottom, the current one outlined.
fn strip(app: &Wasabi, photos: &[&Message], index: usize) -> El {
    let thumbs: Vec<_> = photos
        .iter()
        .enumerate()
        .map(|(i, m)| thumb(app, m, i == index))
        .collect();
    row()
        .key("viewer-strip-bar")
        .pin(Some(0.), None, Some(0.), Some(0.))
        .h(STRIP)
        .justify_center()
        .transition(Transition::move_edge(Edge::Bottom))
        .child(
            row()
                .key("viewer-strip")
                .shrink()
                .min_w(0.)
                .h(STRIP)
                .px(16.)
                .center_y()
                .gap(8.)
                .scroll_x()
                .children(thumbs),
        )
}

/// One photo in the viewer's strip. Loads only once on screen.
fn thumb(app: &Wasabi, message: &Message, current: bool) -> El {
    let key = message.media_key();
    let is_video = message.kind == Kind::Video;
    let image = if is_video {
        app.video_thumbnail(message)
    } else {
        app.look(&small(key.clone(), THUMB)).and_then(|s| s.pixels)
    };
    let (seen, open) = (key.clone(), key.clone());
    let fetch = message.kind == Kind::Sticker || app.settings.auto_photos;
    el().key(thumb_key(key.row))
        .size(THUMB, THUMB)
        .radius(6.)
        .fill(color(0xffffff).alpha(0.08))
        .border(
            3.,
            if current {
                color(theme::accent())
            } else {
                rune::Color::TRANSPARENT
            },
        )
        .hover_group()
        .cursor(Cursor::Pointer)
        .label(if is_video { "Show video" } else { "Show photo" })
        .focusable(true)
        .on_visible(move |s: &mut Wasabi, visible, _| {
            if visible && !is_video {
                s.load_picture(small(seen.clone(), THUMB), fetch);
            }
        })
        .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.open_photo(open.clone(), tx))
        .when_some(image, |d, image| {
            d.child(
                el().pin(Some(0.), Some(0.), Some(0.), Some(0.))
                    .radius(6.)
                    .pixels_fit(&image, SurfaceFit::Fill)
                    .when(!current, |d| d.group_opacity(0.7, 1.)),
            )
        })
        .children(is_video.then(|| {
            let white = color(0xffffff);
            let mark = row()
                .pin(Some(4.), None, None, Some(4.))
                .h(16.)
                .px(4.)
                .gap(3.)
                .center_y()
                .radius(4.)
                .fill(color(0x000000).alpha(0.55));
            if message.details.gif {
                return mark.child(text("GIF").font(style(10., 700.)).color(white));
            }
            let length = message.details.seconds.unwrap_or(0);
            mark.child(icon(Icon::Video, 12.).color(white)).child(
                text(video::clock(f64::from(length)))
                    .font(style(10., 500.))
                    .color(white),
            )
        }))
}

fn round_button(id: &'static str, name: &'static str, side: f32, glyph: El) -> El {
    el().key(id)
        .size(side, side)
        .radius(side / 2.)
        .center()
        .cursor(Cursor::Pointer)
        .label(name)
        .focusable(true)
        .child(glyph)
}

/// The viewer's top bar: who sent the photo and when, and what can be
/// done with it. `zoom` is how far a photo is enlarged.
fn top_bar(app: &Wasabi, m: Option<Message>, zoom: Option<f32>) -> El {
    let white = color(0xffffff);
    let bar = row()
        .key("viewer-bar")
        .pin(Some(0.), Some(0.), Some(0.), None)
        .h(64.)
        .px(20.)
        .gap(12.)
        .center_y()
        .justify_between()
        // Between the buttons isn't outside the photo.
        .hit()
        .on_press(|_: &mut Wasabi| {})
        .transition(Transition::move_edge(Edge::Top));
    let action = |id: &'static str, name: &'static str, glyph: Icon| {
        round_button(id, name, 40., icon(glyph, 21.).color(white)).hover_fill(white.alpha(0.12))
    };
    let close = action("viewer-close", "Close", Icon::X).on_press(|s: &mut Wasabi, tx: &mut Tx| {
        s.popup = None;
        s.cancel(tx);
    });
    let Some(m) = m else {
        return bar.child(el()).child(close);
    };
    let author = if m.from_me {
        "You".to_owned()
    } else {
        m.sender_name
            .clone()
            .or_else(|| app.thread.as_ref().map(|t| t.name.to_string()))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| crate::store::display_jid(&m.sender_jid))
    };
    let when = format!("{} at {}", super::day_label(m.ts), super::short_clock(m.ts));
    let who = row()
        .gap(14.)
        .center_y()
        .min_w(0.)
        .shrink()
        .child(app.portrait(&m.sender_jid, &author, 40.))
        .child(
            col()
                .min_w(0.)
                .child(text(author).font(style(14., 600.)).color(white).truncate())
                .child(text(when).font(SMALL).color(white.alpha(0.65)).truncate()),
        );
    // View-once photos are only looked at.
    let kept = matches!(m.kind, Kind::Image | Kind::Sticker | Kind::Video);
    let row_id = m.row;
    let starred = m.starred;
    let pinned = m.pinned;
    let at = |tx: &mut Tx| {
        tx.press_point()
            .map_or((0., 0.), |p| (p.window_x, p.window_y))
    };
    // In a narrow window the least used go first: they're in the chat too.
    let (roomy, wide) = (app.window.get().0 >= 640., app.window.get().0 >= 860.);
    let mut buttons = Vec::new();
    if let Some(scale) = zoom {
        let step = |id, name, glyph, times: f32, on: bool| {
            round_button(
                id,
                name,
                40.,
                icon(glyph, 21.).color(white.alpha(if on { 1. } else { 0.3 })),
            )
            .when(on, |d| d.hover_fill(white.alpha(0.12)))
            .on_press(move |s: &mut Wasabi| {
                if let Some(viewer) = s.viewer.as_mut() {
                    viewer.zoom.by(times);
                }
            })
        };
        if roomy {
            let out = step(
                "viewer-zoom-out",
                "Zoom out",
                Icon::ZoomOut,
                1. / ZOOM_STEP,
                scale > 1.,
            );
            let more = scale < MOST_ZOOM;
            buttons.push(out);
            buttons.push(step(
                "viewer-zoom-in",
                "Zoom in",
                Icon::ZoomIn,
                ZOOM_STEP,
                more,
            ));
        }
    }
    if kept {
        if wide {
            let (chat, ts) = (m.chat_jid.clone(), m.ts);
            buttons.push(
                action("viewer-go", "Go to message", Icon::MessageSquareText).on_press(
                    move |s: &mut Wasabi, tx: &mut Tx| {
                        s.viewer = None;
                        s.open_chat_at(chat.clone(), Some((row_id, ts)), tx);
                    },
                ),
            );
        }
        let reply = m.clone();
        buttons.push(action("viewer-reply", "Reply", Icon::Reply).on_press(
            move |s: &mut Wasabi, tx: &mut Tx| {
                s.viewer = None;
                s.start_reply(reply.clone(), tx);
            },
        ));
        if roomy {
            let (name, tint) = if starred {
                ("Unstar", color(0xffc83d))
            } else {
                ("Star", white)
            };
            buttons.push(
                round_button("viewer-star", name, 40., icon(Icon::Star, 21.).color(tint))
                    .hover_fill(white.alpha(0.12))
                    .on_press(move |s: &mut Wasabi| {
                        let starred = !starred;
                        let row = row_id;
                        let _ = s.commands.send(Command::Star { row, starred });
                    }),
            );
        }
        if wide && app.can_pin(row_id) {
            let (name, tint) = if pinned {
                ("Unpin", color(theme::accent()))
            } else {
                ("Pin", white)
            };
            buttons.push(
                round_button("viewer-pin", name, 40., icon(Icon::Pin, 21.).color(tint))
                    .hover_fill(white.alpha(0.12))
                    .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                        if pinned {
                            let (row, secs) = (row_id, None);
                            let _ = s.commands.send(Command::Pin { row, secs });
                        } else {
                            let (x, y) = at(tx);
                            s.show_popup(super::popup::Target::ViewerPin(row_id), x, y, tx);
                        }
                    }),
            );
        }
        if roomy {
            buttons.push(
                action("viewer-react", "React", Icon::FaceSlightlySmiling).on_press(
                    move |s: &mut Wasabi, tx: &mut Tx| {
                        let (x, _) = at(tx);
                        // Under the bar.
                        s.show_popup(super::popup::Target::Reactions(row_id), x, 50., tx);
                    },
                ),
            );
        }
        let (forward, save) = (m.clone(), m);
        buttons.push(action("viewer-forward", "Forward", Icon::Forward).on_press(
            move |s: &mut Wasabi, tx: &mut Tx| {
                s.viewer = None;
                s.start_forward(forward.clone(), tx);
            },
        ));
        buttons.push(
            action("viewer-save", "Save", Icon::Download)
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.get_file(&save, true, tx)),
        );
        buttons.push(
            action("viewer-menu", "More", Icon::EllipsisVertical).on_press(
                move |s: &mut Wasabi, tx: &mut Tx| {
                    let (x, y) = at(tx);
                    s.show_popup(super::popup::Target::Viewer(row_id), x, y, tx);
                },
            ),
        );
    }
    buttons.push(close);
    bar.child(who).child(row().gap(4.).children(buttons))
}

/// A round arrow on the side of the viewer, to the previous or next photo.
fn step_button(forward: bool, more: bool, (vw, vh): (f32, f32)) -> El {
    let white = color(0xffffff).alpha(if more { 1. } else { 0.3 });
    let arrow = icon(Icon::ChevronRight, 24.).color(white);
    let arrow = if forward {
        arrow
    } else {
        arrow.rotate(std::f32::consts::PI)
    };
    let (id, name, left) = if forward {
        ("viewer-next", "Next", vw - 20. - 44.)
    } else {
        ("viewer-previous", "Previous", 20.)
    };
    round_button(id, name, 44., arrow)
        .absolute(left, vh * 0.5 - 22.)
        .fill(color(0xffffff).alpha(if more { 0.08 } else { 0.04 }))
        .when(more, |d| d.hover_fill(color(0xffffff).alpha(0.18)))
        // At the end it does nothing, rather than close the viewer.
        .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.step_photo(forward, tx))
}

/// Find the visible tile for an album header or a collapsed photo.
pub(super) fn visible_row(messages: &[Message], row: i64) -> Option<usize> {
    let mut ix = messages.iter().position(|m| m.row == row)?;
    while album_run(messages, ix).is_none() {
        if messages[ix].kind == Kind::Album {
            return Some(ix + 1);
        }
        ix = ix.checked_sub(1)?;
    }
    Some(ix)
}

/// Only collapse uncomplicated consecutive photos. Keep failed sends,
/// additional captions, reactions and plugin decisions individually reachable.
pub(super) fn album_run(messages: &[Message], at: usize) -> Option<&[Message]> {
    let m = &messages[at];
    let eligible = |m: &Message| {
        matches!(m.kind, Kind::Image | Kind::Video)
            && m.has_original
            && m.details.album.is_some()
            && m.plugin.is_none()
            && !matches!(
                m.status,
                crate::model::Status::Unknown | crate::model::Status::Failed
            )
    };
    if m.kind == Kind::Album
        && m.reactions.is_empty()
        && m.plugin.is_none()
        && !matches!(
            m.status,
            crate::model::Status::Unknown | crate::model::Status::Failed
        )
        && messages.get(at + 1).is_some_and(|n| {
            eligible(n)
                && n.sender_jid == m.sender_jid
                && n.details.album.as_ref() == Some(&m.msg_id)
        })
    {
        return None;
    }
    if !eligible(m) {
        return Some(&[]);
    }
    let same = |n: &Message| {
        eligible(n) && n.sender_jid == m.sender_jid && n.details.album == m.details.album
    };
    let extra = |n: &Message| {
        n.body.as_deref().unwrap_or_default().is_empty()
            && n.quote.is_none()
            && n.reactions.is_empty()
    };
    if at > 0 && same(&messages[at - 1]) && extra(m) {
        return None;
    }
    let len = 1 + messages[at + 1..]
        .iter()
        .take_while(|n| same(n) && extra(n))
        .count();
    Some(if len > 1 {
        &messages[at..at + len]
    } else {
        &[]
    })
}

pub(super) fn collage(app: &Wasabi, items: &[Message], width: f32) -> El {
    let height = (width * 0.8).round();
    let first = ((width - 2.) * if items.len() == 2 { 0.5 } else { 0.60 }).round();
    let side = width - first - 2.;
    let half = (height - 2.) / 2.;
    let tile_at = |index: usize, w: f32, h: f32| tile(app, &items[index], Some((w, h)));
    let left = tile_at(0, first, height);
    let right = tile_at(1, side, if items.len() == 2 { height } else { half });
    row()
        .gap(2.)
        .size(width, height)
        .child(left)
        .child(col().gap(2.).child(right).when(items.len() > 2, |d| {
            let mut last = tile_at(2, side, half);
            if let Some(next) = items.get(3) {
                let key = next.media_key();
                last = last.child(
                    el().key(format!("more-photos-{}", key.row))
                        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                        .radius(10.)
                        .fill(color(0x000000).alpha(0.53))
                        .center()
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .label("More photos")
                        .child(
                            text(format!("+{}", items.len() - 3))
                                .font(style(20., 400.))
                                .color(color(0xffffff)),
                        )
                        .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.open_photo(key.clone(), tx)),
                );
            }
            d.child(last)
        }))
}

/// Says that opening this loads an HD copy.
pub(super) fn hd_badge() -> El {
    row()
        .h(18.)
        .px(5.)
        .center_y()
        .radius(4.)
        .label("HD")
        .child(text("HD").font(style(11., 700.)).color(color(0xffffff)))
}

pub(super) fn tile(app: &Wasabi, message: &Message, bounds: Option<(f32, f32)>) -> El {
    if message.kind == Kind::Video {
        return video::tile(app, message, bounds);
    }
    let key = message.media_key();
    let slot = Slot::Bubble(key.clone(), message.details.hd && app.settings.hd_photos);
    let sticker = message.kind == Kind::Sticker;
    // With auto-download off, a photo waits to be clicked.
    let at = key.row;
    let waits = !sticker && !app.settings.auto_photos && !app.pictures.asked.contains(&at);
    // Only drawing a photo starts its download.
    let seen = app.look(&slot).unwrap_or_else(|| {
        app.load_picture(slot.clone(), !waits);
        Seen::default()
    });
    // Reserve the same space during loading, on failure and after decoding.
    let (width, height) = bounds.unwrap_or(if sticker { (144., 144.) } else { (288., 208.) });
    let note = |label: String| text(label).font(SMALL).color(color(theme::muted()));
    // Right-click falls through to the message menu, which has Download.
    let frame = el()
        .key(format!("photo-{}", key.row))
        .size(width, height)
        .max_w_full()
        .center()
        .radius(6.)
        .clip_rounded(6.)
        .when(!sticker, |d| d.fill(color(theme::bg())))
        .when_some(seen.pixels.clone(), |d, pixels| {
            // Photos fill their box, cropped, as in WhatsApp.
            let fit = if sticker && bounds.is_none() {
                SurfaceFit::Fit
            } else {
                SurfaceFit::Fill
            };
            // Fades in once decoded, as WhatsApp's photos do.
            d.child(
                el().key(format!("photo-in-{}", key.row))
                    .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                    .radius(6.)
                    .pixels_fit(&pixels, fit)
                    .transition(Transition::opacity()),
            )
        });

    let hovered = slot.clone();
    let frame = frame.when(sticker, |d| {
        d.on_hover_change(move |s: &mut Wasabi, over, _| s.hover_slot(&hovered, over))
    });
    let frame = frame.when(message.details.hd, |d| {
        d.child(
            hd_badge()
                .pin(Some(6.), None, None, Some(6.))
                .fill(color(0x000000).alpha(0.45)),
        )
    });
    if seen.error == Some(LoadError::Unavailable) {
        return frame.child(note(format!("{} unavailable", message.kind.label())));
    }
    if waits && (seen.thumbnail || seen.error == Some(LoadError::Retry)) {
        let size = message.details.size.map(super::files::size);
        return frame
            .cursor(Cursor::Pointer)
            .label("Download photo")
            .focusable(true)
            .child(
                row_of_download(size, width)
                    .fill(color(0x101216).alpha(0.7))
                    .key(format!("download-photo-{at}")),
            )
            .on_press(move |s: &mut Wasabi| {
                s.pictures.asked.insert(at);
                s.pictures.cache.get_mut().remove(&slot);
                s.load_picture(slot.clone(), true);
            });
    }
    if seen.thumbnail || seen.error == Some(LoadError::Retry) {
        let label = if seen.thumbnail {
            "Preview · Retry"
        } else {
            "Couldn't load · Retry"
        };
        return frame
            .cursor(Cursor::Pointer)
            .label(label)
            .focusable(true)
            .child(
                row()
                    .pin(Some(0.), None, Some(0.), Some(4.))
                    .justify_center()
                    .child(
                        el().radius(6.)
                            .fill(color(0x101216).alpha(0.87))
                            .px(8.)
                            .py(4.)
                            .child(text(label).font(SMALL).color(color(0xffffff))),
                    ),
            )
            .on_press(move |s: &mut Wasabi| {
                s.pictures.asked.insert(at);
                s.pictures.cache.get_mut().remove(&slot);
                s.load_picture(slot.clone(), true);
            });
    }
    if let Some(placeholder) = seen.pixels {
        return frame
            .cursor(Cursor::Pointer)
            .label("Open photo")
            .focusable(true)
            .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                s.open_photo_over(key.clone(), Some(placeholder.clone()), tx);
            });
    }
    frame.child(super::rt::spinner(28., color(theme::muted())))
}

/// The download mark over a photo that waits, with its size where the tile
/// has room for it.
fn row_of_download(size: Option<String>, width: f32) -> El {
    let white = color(0xffffff);
    row()
        .h(36.)
        .px(10.)
        .gap(6.)
        .center_y()
        .radius(18.)
        .child(icon(Icon::Download, 18.).color(white))
        .when_some(size.filter(|_| width >= 110.), |d, size| {
            d.child(text(size).font(SMALL).color(white))
        })
}

pub(super) fn link_card(app: &Wasabi, message: i64, link: &crate::model::LinkCard) -> El {
    let url = link.url.clone();
    let mut card = row()
        .key(format!("link-card-{message}"))
        .cursor(Cursor::Pointer)
        .center_y()
        .gap(10.)
        .ml(-6.)
        .mr(-5.)
        .mt(-3.)
        .mb(2.)
        .px(10.)
        .py(8.)
        .radius(6.)
        .fill(super::thread::inset())
        .hover_fill(color(theme::text()).alpha(0.1))
        .w(320.)
        .role("button")
        .focusable(true)
        .label(link.url.clone())
        .on_press(move |_: &mut Wasabi, tx: &mut Tx| {
            if let Err(e) = tx.open_url(&url) {
                log::warn!("couldn't open a link: {e}");
            }
        });
    if let Some(bytes) = &link.thumbnail {
        let slot = Slot::Link(link.url.as_str().into());
        let seen = app.look(&slot).unwrap_or_else(|| {
            app.load_link(slot.clone(), bytes.clone());
            Seen::default()
        });
        card = card.child(
            el().size(56., 56.)
                .radius(6.)
                .clip_rounded(6.)
                .when_some(seen.pixels, |d, pixels| {
                    d.child(el().size(56., 56.).pixels_fit(&pixels, SurfaceFit::Fill))
                }),
        );
    }
    let line = |label: &str| text(label.to_owned()).truncate();
    card.child(
        col()
            .grow(1.)
            .min_w(0.)
            .gap(2.)
            .when(!link.title.is_empty(), |d| {
                d.child(
                    line(&link.title)
                        .font(style(14., 500.))
                        .color(color(theme::text())),
                )
            })
            .when(!link.description.is_empty(), |d| {
                d.child(
                    line(&link.description)
                        .font(SMALL)
                        .color(color(theme::muted())),
                )
            })
            .child(line(&link.host).font(SMALL).color(color(theme::muted()))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Details, PluginView, Reaction, Status};

    fn photo(row: i64) -> Message {
        Message {
            row,
            chat_jid: "group".into(),
            sender_jid: "sender".into(),
            sender_name: None,
            from_me: false,
            msg_id: row.to_string(),
            ts: 10,
            kind: Kind::Image,
            has_original: true,
            starred: false,
            pinned: false,
            details: Details {
                album: Some("trip".into()),
                ..Default::default()
            },
            body: None,
            edited: false,
            status: Status::Delivered,
            quote: None,
            reactions: vec![],
            forwarded: false,
            poll: None,
            plugin: None,
        }
    }

    #[test]
    fn steps_through_photos_and_videos_in_order_from_both_sources() {
        let mut messages: Vec<_> = (1..=7).map(photo).collect();
        messages[1].plugin = Some(PluginView {
            hidden_by: Some("Hide".into()),
            ..Default::default()
        });
        messages[2].plugin = Some(PluginView {
            replaced: Some(("Other".into(), "Filter".into())),
            ..Default::default()
        });
        messages[3].kind = Kind::ViewOnce;
        // Stickers aren't stepped through.
        messages[4].sender_jid = "other".into();
        messages[4].kind = Kind::Sticker;
        messages[4].details.album = None;
        messages[5].has_original = false;
        // Videos are stepped through with the photos.
        messages[6].kind = Kind::Video;
        messages.push(photo(8));
        messages[7].chat_jid = "elsewhere".into();
        let key = messages[0].media_key();
        for _ in 0..2 {
            let visible = chat_media(&messages, &key);
            assert_eq!(visible.iter().map(|m| m.row).collect::<Vec<_>>(), [1, 7]);
            messages.reverse();
        }
        // An open sticker keeps its place among them.
        let key = messages[4].media_key();
        let visible = chat_media(&messages, &key);
        assert_eq!(visible.iter().map(|m| m.row).collect::<Vec<_>>(), [1, 5, 7]);
    }

    #[test]
    fn jumps_to_album_headers_and_children_land_on_the_visible_tile() {
        let mut messages: Vec<_> = (1..=4).map(photo).collect();
        messages[0].kind = Kind::Album;
        messages[0].msg_id = "trip".into();
        assert_eq!(visible_row(&messages, 1), Some(1));
        assert_eq!(visible_row(&messages, 4), Some(1));
        messages[2].body = Some("Another caption".into());
        assert_eq!(visible_row(&messages, 4), Some(2));
        assert_eq!(visible_row(&messages, 5), None);
    }

    #[test]
    fn collages_keep_captions_reactions_and_retry_controls_accessible() {
        let mut messages: Vec<_> = (1..=6).map(photo).collect();
        messages[0].body = Some("Check out these views!".into());
        messages[2].reactions.push(Reaction {
            emoji: "❤️".into(),
            count: 3,
            mine: false,
        });
        messages[4].status = Status::Failed;
        messages[5].body = Some("Next stop".into());
        assert_eq!(album_run(&messages, 0), Some(&messages[..2]));
        assert_eq!(album_run(&messages, 1), None);
        assert_eq!(album_run(&messages, 2), Some(&messages[2..4]));
        assert_eq!(album_run(&messages, 3), None);
        assert!(album_run(&messages, 4).unwrap().is_empty());
        assert!(album_run(&messages, 5).unwrap().is_empty());
    }

    #[test]
    fn leaving_keeps_stills_but_stops_animated_and_pending_previews() {
        let mut pictures = Pictures::default();
        let cache = pictures.cache.get_mut();
        for count in [1, 2] {
            let mut picture = Picture::default();
            picture.arrived(Ok(Preview {
                frames: (0..count)
                    .map(|_| image::Frame::new(image::RgbaImage::new(3, 3)))
                    .collect(),
                thumbnail: false,
            }));
            let bytes = picture.bytes();
            cache.insert(Slot::Link(count.to_string().into()), picture, bytes);
        }
        cache.insert(
            Slot::Link("pending".into()),
            Picture::loading(Abort::spawn(std::future::pending())),
            0,
        );
        pictures.leave_chat();
        let cache = pictures.cache.get_mut();
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.total, 36);
        assert!(cache.get(&Slot::Link("1".into())).is_some());
    }

    #[tokio::test]
    async fn a_still_sticker_moves_only_under_the_pointer() {
        let (on, animate_rx) = watch::channel(false);
        let (over, hovered) = watch::channel(false);
        let shown = Arc::new(Mutex::new(Vec::new()));
        let seen = shown.clone();
        let delays = vec![Duration::from_millis(5); 3];
        let (focus, focused) = watch::channel(true);
        let task = tokio::spawn(animate(delays, animate_rx, hovered, focused, move |at| {
            seen.lock().unwrap().push(at);
        }));
        // Long enough for three frames on Windows, whose timers tick every 16 ms.
        let wait = || tokio::time::sleep(Duration::from_millis(200));
        let taken = || std::mem::take(&mut *shown.lock().unwrap());
        wait().await;
        assert!(taken().is_empty());
        for switch in [&over, &on] {
            switch.send_replace(true);
            wait().await;
            assert!(taken().starts_with(&[1, 2, 0]));
            focus.send_replace(false);
            wait().await;
            taken();
            wait().await;
            assert!(taken().is_empty(), "background animation woke up");
            focus.send_replace(true);
            wait().await;
            assert!(!taken().is_empty(), "focus should resume playback");
            switch.send_replace(false);
            wait().await;
            // It ends on the first frame, and stays there.
            assert_eq!(taken().last().copied().unwrap_or(0), 0);
            wait().await;
            assert!(taken().is_empty());
        }
        task.abort();
    }

    #[test]
    fn the_cache_drops_the_oldest_but_never_what_is_on_screen() {
        let mut cache = Lru::new(2);
        cache.insert(1, (), 1);
        cache.insert(2, (), 1);
        // Both were just drawn, so a third goes over budget for a moment.
        cache.get(&1);
        cache.get(&2);
        cache.insert(3, (), 1);
        assert!(cache.get(&1).is_some() && cache.get(&2).is_some());
        // Only 3 and 4 are drawn from here on.
        cache.get(&3);
        cache.insert(4, (), 1);
        cache.get(&3);
        cache.get(&4);
        cache.insert(5, (), 1);
        assert!(cache.get(&1).is_none() && cache.get(&2).is_none());
        assert!(cache.get(&3).is_some() && cache.get(&5).is_some());
    }
}
