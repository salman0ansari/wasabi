//! User-initiated downloads. A view-once original exists only for a new
//! incoming live message, never a history replay or a duplicate.
use super::*;
use crate::media::{FILE_LIMIT, FileData};
use crate::store::MediaSource;
use std::collections::{HashMap, HashSet, VecDeque};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use wacore::download::Downloadable;

pub(super) type Reply = oneshot::Sender<Result<FileData, LoadError>>;

#[derive(Default)]
pub(super) struct Files {
    once: HashMap<MediaKey, Box<wa::Message>>,
    jobs: JoinSet<Completed>,
    /// Waiting to be downloaded without being asked for.
    queue: VecDeque<(MediaKey, Kind)>,
    /// Everything ever queued, so nothing is tried twice.
    wanted: HashSet<MediaKey>,
    /// The one of those being downloaded, and where its copy is sent.
    prefetching: Option<(MediaKey, oneshot::Receiver<Result<FileData, LoadError>>)>,
}

pub(super) struct Completed {
    key: MediaKey,
    reply: Reply,
    data: FileData,
    once: bool,
    hd: bool,
}

fn file(m: &wa::Message) -> Option<(Kind, &dyn Downloadable)> {
    let b = m.get_base_message();
    if let Some(p) = b.image_message.as_option() {
        return Some((Kind::Image, p));
    }
    if let Some(v) = b
        .video_message
        .as_option()
        .or_else(|| b.ptv_message.as_option())
    {
        return Some((Kind::Video, v));
    }
    if let Some(a) = b.audio_message.as_option() {
        return Some((
            if a.ptt == Some(true) {
                Kind::Voice
            } else {
                Kind::Audio
            },
            a,
        ));
    }
    if let Some(d) = b.document_message.as_option() {
        return Some((Kind::Document, d));
    }
    b.sticker_message
        .as_option()
        .map(|s| (Kind::Sticker, s as &dyn Downloadable))
}

impl Files {
    pub fn remember(&mut self, key: MediaKey, message: Box<wa::Message>) {
        self.once.insert(key, message);
    }

    pub fn forget(&mut self, chat: &str, id: &str) {
        self.once.retain(|k, _| k.chat != chat || k.id != id);
    }

    pub fn request(
        &mut self,
        store: &mut Store,
        client: Option<Arc<Client>>,
        key: MediaKey,
        kind: Kind,
        reply: Reply,
    ) {
        if reply.is_closed() {
            return;
        }
        // A download nobody asked for doesn't take a place from one they did.
        if self.jobs.len() >= 2 + usize::from(self.prefetching.is_some()) {
            let _ = reply.send(Err(LoadError::Retry));
            return;
        }
        let once = kind == Kind::ViewOnce;
        // The HD copy first, if there is one and we can get it.
        let mut better = None;
        // The standard one, already downloaded.
        let mut saved = None;
        let decode = |raw: &[u8]| {
            <wa::Message as waproto::protobuf::Message>::decode_from_slice(raw)
                .ok()
                .map(Box::new)
        };
        if !once {
            match store.write(|w| w.hd_source(&key)) {
                Ok(Some(MediaSource::Cached(bytes))) => {
                    let _ = reply.send(Ok(FileData { kind, bytes }));
                    return;
                }
                Ok(Some(MediaSource::Original(raw))) if client.is_some() => better = decode(&raw),
                _ => {}
            }
        }
        let message = if once {
            if client.is_none() || !store.write(|w| w.is_unopened(&key)).unwrap_or(false) {
                let _ = reply.send(Err(LoadError::Unavailable));
                return;
            }
            self.once.get(&key).cloned()
        } else {
            match store.write(|w| w.media_source(&key)) {
                Ok(Some(MediaSource::Cached(bytes))) if better.is_none() => {
                    let _ = reply.send(Ok(FileData { kind, bytes }));
                    return;
                }
                Ok(Some(MediaSource::Cached(bytes))) => {
                    saved = Some(bytes);
                    better.clone()
                }
                Ok(Some(MediaSource::Original(raw))) => decode(&raw),
                _ => None,
            }
        };
        let Some(message) = message.filter(|m| is_once(m) == once) else {
            let _ = reply.send(Err(LoadError::Unavailable));
            return;
        };
        // A business message's file is fetched like any other.
        let message =
            super::interactive::header_media(message.get_base_message()).map_or(message, Box::new);
        let Some(client) = client else {
            let _ = reply.send(Err(LoadError::Retry));
            return;
        };
        self.jobs.spawn(async move {
            let mut reply = reply;
            if let Some(better) = better {
                let bytes = match file(&better) {
                    Some((actual, item)) if actual == kind => tokio::select! {
                        _ = reply.closed() => None,
                        bytes = media::download(&client,item,FILE_LIMIT,media::Plain::allowed_in(&key.chat)) => bytes,
                    },
                    _ => None,
                };
                let hd = bytes.is_some();
                if let Some(bytes) = bytes.or(saved) {
                    let data = FileData { kind, bytes };
                    return Completed { key, reply, data, once, hd };
                }
            }
            let (kind, bytes) = if let Some((actual, item)) = file(&message)
                && (if once {
                    matches!(
                        actual,
                        Kind::Image | Kind::Video | Kind::Voice | Kind::Audio
                    )
                } else {
                    actual == kind
                }) {
                let bytes = tokio::select! {
                    _ = reply.closed() => None,
                    bytes = media::download(&client,item,FILE_LIMIT,media::Plain::allowed_in(&key.chat)) => bytes,
                };
                (actual, bytes)
            } else {
                (kind, None)
            };
            Completed {
                key,
                reply,
                data: FileData {
                    kind,
                    bytes: bytes.unwrap_or_default(),
                },
                once,
                hd: false,
            }
        });
    }

    pub async fn next(&mut self) -> Option<Completed> {
        let done = match self.jobs.join_next().await {
            None => std::future::pending().await,
            Some(r) => r.ok(),
        };
        let ours = done.as_ref().map(|c| &c.key);
        // A job that failed outright has no key; then nothing else is running.
        if self.jobs.is_empty() || ours == self.prefetching.as_ref().map(|p| &p.0) {
            self.prefetching = None;
        }
        done
    }

    /// Queue a download for when nothing else is being fetched.
    pub fn want(&mut self, key: MediaKey, kind: Kind) {
        if kind != Kind::ViewOnce && self.wanted.insert(key.clone()) {
            self.queue.push_back((key, kind));
        }
    }

    /// Forget what's queued of a kind; it can be asked for again.
    pub fn unwant(&mut self, kind: Kind) {
        let wanted = &mut self.wanted;
        self.queue.retain(|(key, k)| {
            if *k == kind {
                wanted.remove(key);
            }
            *k != kind
        });
    }

    /// Start the next queued download, if we're idle and online.
    pub fn pump(&mut self, store: &mut Store, client: Option<Arc<Client>>, cap: i64) {
        let Some(client) = client else { return };
        if !self.jobs.is_empty() {
            return;
        }
        if let Some((key, kind)) = self.next_wanted(store, cap) {
            let (reply, copy) = oneshot::channel();
            self.request(store, Some(client), key.clone(), kind, reply);
            self.prefetching = (!self.jobs.is_empty()).then_some((key, copy));
        }
    }

    /// The next queued file that isn't here yet and would be kept.
    fn next_wanted(&mut self, store: &mut Store, cap: i64) -> Option<(MediaKey, Kind)> {
        // With no cache there's nowhere to put it.
        if cap <= 0 {
            self.queue.clear();
            self.wanted.clear();
            return None;
        }
        let limit = FILE_LIMIT.min(cap as u64);
        while let Some((key, kind)) = self.queue.pop_front() {
            let Ok(Some(MediaSource::Original(raw))) = store.write(|w| w.media_source(&key)) else {
                continue;
            };
            let Ok(message) = <wa::Message as waproto::protobuf::Message>::decode_from_slice(&raw)
            else {
                continue;
            };
            let header = super::interactive::header_media(message.get_base_message());
            let message = header.as_ref().unwrap_or(&message);
            let fits = file(message).is_some_and(|(actual, item)| {
                actual == kind && item.file_length().is_none_or(|n| n <= limit)
            });
            if fits && !is_once(message) {
                return Some((key, kind));
            }
        }
        None
    }

    pub fn available(&self) -> std::collections::HashSet<MediaKey> {
        self.once.keys().cloned().collect()
    }

    pub fn prune(&mut self, store: &mut Store) {
        if self.once.is_empty() {
            return;
        }
        let _ = store.write(|w| {
            self.once
                .retain(|key, _| w.is_unopened(key).unwrap_or(false));
            Ok(())
        });
    }

    pub fn finish(&mut self, result: Completed, store: &mut Store, cap: i64) {
        let Completed {
            key,
            reply,
            data,
            once,
            hd,
        } = result;
        if reply.is_closed() {
            return;
        }
        if data.bytes.is_empty() {
            let _ = reply.send(Err(LoadError::Retry));
            return;
        }
        let valid = store.write(|w| {
            if once {
                w.is_unopened(&key)
            } else if hd {
                w.cache_hd(&key, &data.bytes, cap)
            } else {
                w.cache_media(&key, &data.bytes, cap)
            }
        });
        let allowed = matches!(valid, Ok(true)) && (!once || self.once.remove(&key).is_some());
        let _ = reply.send(if allowed {
            Ok(data)
        } else {
            Err(LoadError::Unavailable)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waproto::protobuf::MessageField;

    #[test]
    fn queued_documents_and_stickers_survive_restart_without_the_source_files() -> Result<()> {
        use crate::media::{Pick, prepare};
        let dir = tempfile::tempdir()?;
        let database = dir.path().join("test.db");
        let document = dir.path().join("notes.txt");
        let sticker = dir.path().join("sample.png");
        std::fs::write(&document, b"original text")?;
        image::RgbaImage::new(32, 16).save(&sticker)?;
        let doc = prepare(vec![document.clone()], Pick::File)?;
        let art = prepare(vec![sticker.clone()], Pick::Sticker)?;
        {
            let mut store = Store::open(&database)?;
            store.write(|w| upload::queue(w, "test", doc, None))?;
            store.write(|w| upload::queue(w, "test", art, None))?;
        }
        std::fs::write(&document, b"edited text")?;
        std::fs::remove_file(sticker)?;
        let mut store = Store::open(&database)?;
        store.write(|w| w.trim_media(0))?;
        let rows = store.messages("test", None, 10)?;
        assert_eq!(rows.len(), 2);
        let gallery = store.shared("test", None, 6)?;
        assert_eq!(gallery.len(), 1);
        assert_eq!(gallery[0].details.filename.as_deref(), Some("notes.txt"));
        let mut files = Files::default();
        for row in rows {
            let (reply, mut result) = oneshot::channel();
            files.request(&mut store, None, row.media_key(), row.kind, reply);
            let data = result.try_recv()?.unwrap();
            match data.kind {
                Kind::Document => {
                    let copy = dir.path().join("copy.txt");
                    crate::playback::save(&copy, &data.bytes)?;
                    assert_eq!(std::fs::read(copy)?, b"original text");
                }
                Kind::Sticker => assert_eq!(
                    crate::media::decode(&data.bytes).unwrap().dimensions(),
                    (512, 512)
                ),
                _ => panic!("unexpected attachment kind"),
            }
        }
        Ok(())
    }

    #[test]
    fn prefetching_takes_each_missing_file_once_and_only_if_it_fits() -> Result<()> {
        let mut store = Store::open(std::path::Path::new(":memory:"))?;
        let insert = |store: &mut Store, id: &str, length: u64, once: bool| {
            let mut video = wa::message::VideoMessage::default();
            video.file_length = Some(length);
            video.view_once = once.then_some(true);
            let mut m = wa::Message::default();
            m.video_message = MessageField::some(video);
            store
                .write(|w| apply_content(w, "a", "a", false, id, 1, &m, Status::Delivered, true))?;
            let row = store
                .messages("a", None, 10)?
                .into_iter()
                .find(|row| row.msg_id == id)
                .unwrap();
            anyhow::Ok(row.media_key())
        };
        let small = insert(&mut store, "small", 100, false)?;
        let big = insert(&mut store, "big", 5000, false)?;
        let cached = insert(&mut store, "cached", 100, false)?;
        let once = insert(&mut store, "once", 100, true)?;
        store.write(|w| w.cache_media(&cached, b"here", 1000))?;
        let mut files = Files::default();
        for key in [&big, &cached, &once, &small, &small] {
            files.want(key.clone(), Kind::Video);
        }
        assert_eq!(
            files.next_wanted(&mut store, 1000),
            Some((small.clone(), Kind::Video))
        );
        // Tried once: asking again, as on the next redraw, does nothing.
        files.want(small.clone(), Kind::Video);
        assert_eq!(files.next_wanted(&mut store, 1000), None);
        // Offline, the queue waits; turned off, it's forgotten.
        let later = insert(&mut store, "later", 100, false)?;
        files.want(later.clone(), Kind::Video);
        files.pump(&mut store, None, 1000);
        assert_eq!(files.queue.len(), 1);
        files.unwant(Kind::Video);
        assert!(files.queue.is_empty() && !files.wanted.contains(&later));
        // Nothing is queued up while nothing is kept.
        files.want(later, Kind::Video);
        assert_eq!(files.next_wanted(&mut store, 0), None);
        assert!(files.queue.is_empty());
        Ok(())
    }

    #[test]
    fn view_once_video_and_voice_cannot_be_recovered_from_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let database = dir.path().join("test.db");
        let mut video = wa::message::VideoMessage::default();
        video.view_once = Some(true);
        video.caption = Some("private caption".into());
        let mut voice = wa::message::AudioMessage::default();
        voice.ptt = Some(true);
        voice.view_once = Some(true);
        let mut clip = wa::Message::default();
        clip.video_message = MessageField::some(video);
        let mut note = wa::Message::default();
        note.audio_message = MessageField::some(voice);
        let mut store = Store::open(&database)?;
        for (id, message) in [("video", &clip), ("voice", &note)] {
            let event = store.write(|w| {
                apply_content(
                    w,
                    "test",
                    "a",
                    false,
                    id,
                    1,
                    message,
                    Status::Delivered,
                    true,
                )
            })?;
            assert!(event.unwrap().once.is_some());
        }
        drop(store);
        let mut store = Store::open(&database)?;
        let mut files = Files::default();
        for (id, message) in [("video", &clip), ("voice", &note)] {
            let replay = store.write(|w| {
                apply_content(
                    w,
                    "test",
                    "a",
                    false,
                    id,
                    1,
                    message,
                    Status::Delivered,
                    false,
                )
            })?;
            assert!(replay.is_none());
        }
        let rows = store.messages("test", None, 10)?;
        assert_eq!(rows.len(), 2);
        assert!(store.shared("test", None, 6)?.is_empty());
        for row in rows {
            assert_eq!(row.kind, Kind::ViewOnce);
            assert!(!row.has_original && row.body.is_none());
            assert!(store.write(|w| w.media_source(&row.media_key()))?.is_none());
            let (reply, mut result) = oneshot::channel();
            files.request(&mut store, None, row.media_key(), row.kind, reply);
            assert!(matches!(result.try_recv()?, Err(LoadError::Unavailable)));
        }
        Ok(())
    }

    #[test]
    fn only_one_live_copy_can_be_opened_even_with_two_completions() {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let mut photo = wa::message::ImageMessage::default();
        photo.view_once = Some(true);
        photo.caption = Some("secret".into());
        let mut m = wa::Message::default();
        m.image_message = MessageField::some(photo);
        let mut files = Files::default();
        let mut insert = |live| {
            store
                .write(|w| {
                    apply_content(w, "a", "a", false, "once", 1, &m, Status::Delivered, live)
                })
                .unwrap()
        };
        let (key, message) = insert(true).unwrap().once.unwrap();
        assert!(insert(false).is_none());
        assert!(insert(true).is_none());
        files.remember(key.clone(), message);
        for first in [true, false] {
            let (reply, mut result) = oneshot::channel();
            files.finish(
                Completed {
                    key: key.clone(),
                    reply,
                    data: FileData {
                        kind: Kind::Image,
                        bytes: vec![1],
                    },
                    once: true,
                    hd: false,
                },
                &mut store,
                1000,
            );
            assert_eq!(result.try_recv().unwrap().is_ok(), first);
        }
        let row = store.messages("a", None, 1).unwrap().pop().unwrap();
        assert!(!row.has_original && row.body.is_none());
        assert!(store.write(|w| w.media_source(&key)).unwrap().is_none());
    }
}
