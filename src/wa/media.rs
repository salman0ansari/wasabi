//! On-demand photos and stickers. Only the session touches the store.
//! Dropping the session aborts its jobs, including on unlink.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use tokio::task::JoinSet;
use whatsapp_rust::download::DownloadLimits;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::download::Downloadable;
use whatsapp_rust::waproto::whatsapp as wa;

use crate::media::{Fit, LoadError, MAX_BYTES, Preview, decode};
use crate::model::MediaKey;
use crate::store::{MediaSource, Store};

type Reply = oneshot::Sender<Result<Preview, LoadError>>;

/// Photos and stickers loading at once. Opening a chat shows several;
/// decoding happens off this thread, at bubble size.
const PARALLEL: usize = 4;

pub(super) struct Loader {
    cap: i64,
    /// What to load, how large, whether in HD, and whether to download it.
    pending: VecDeque<(MediaKey, (Fit, bool, bool), Reply)>,
    running: JoinSet<Option<Loaded>>,
    /// HD copies that wouldn't download, and when: not tried again at once.
    failed_hd: HashMap<MediaKey, Instant>,
}

/// How long the standard copy does before the HD one is tried again.
const HD_AGAIN: Duration = Duration::from_secs(300);

pub(super) struct Loaded {
    key: MediaKey,
    reply: Reply,
    preview: Preview,
    /// Keep only successful downloads, never thumbnails.
    download: Option<Vec<u8>>,
    hd: bool,
    /// The HD copy was asked for from WhatsApp.
    tried_hd: bool,
}

impl Loader {
    pub fn set_cap(&mut self, cap: i64) {
        self.cap = cap;
    }

    pub fn new(cap: i64) -> Self {
        Self {
            cap,
            pending: VecDeque::new(),
            running: JoinSet::new(),
            failed_hd: HashMap::new(),
        }
    }

    pub fn request(&mut self, key: MediaKey, fit: (Fit, bool, bool), reply: Reply) {
        self.pending.retain(|(_, _, tx)| !tx.is_closed());
        self.pending.push_back((key, fit, reply));
    }

    pub fn start(&mut self, store: &mut Store, client: &Arc<Client>, online: bool) {
        while self.running.len() < PARALLEL {
            let Some((key, (fit, hd, fetch), mut reply)) = self.pending.pop_front() else {
                break;
            };
            if reply.is_closed() {
                continue;
            }
            let source = match store.write(|w| w.media_source(&key)) {
                Ok(Some(source)) => source,
                Ok(None) => {
                    let _ = reply.send(Err(LoadError::Unavailable));
                    continue;
                }
                Err(e) => {
                    log::warn!("could not read media cache: {e}");
                    let _ = reply.send(Err(LoadError::Retry));
                    continue;
                }
            };
            // Without `fetch`, only what's here: the cache, or the preview.
            let online = online && fetch;
            let hd = hd
                .then(|| store.write(|w| w.hd_source(&key)).ok().flatten())
                .flatten()
                .filter(|source| {
                    matches!(source, MediaSource::Cached(_))
                        || online
                            && self
                                .failed_hd
                                .get(&key)
                                .is_none_or(|at| at.elapsed() > HD_AGAIN)
                });
            let tried_hd = matches!(hd, Some(MediaSource::Original(_)));
            let client = online.then(|| client.clone());
            let plain = Plain::allowed_in(&key.chat);
            self.running.spawn(async move {
                let client = (client.as_deref(), plain);
                match best(hd, source, fit, client, &mut reply).await {
                    Ok((preview, download, hd)) => Some(Loaded {
                        hd,
                        tried_hd,
                        key,
                        reply,
                        preview,
                        download,
                    }),
                    Err(error) => {
                        let _ = reply.send(Err(error));
                        None
                    }
                }
            });
        }
    }

    pub async fn next(&mut self) -> Option<Loaded> {
        match self.running.join_next().await {
            Some(result) => result.ok().flatten(),
            None => std::future::pending().await,
        }
    }

    pub fn finish(&mut self, store: &mut Store, loaded: Loaded) {
        let Loaded {
            key,
            reply,
            preview,
            download,
            hd,
            tried_hd,
        } = loaded;
        if tried_hd && !hd {
            log::info!("an HD photo didn't download, showing the standard one");
            self.failed_hd.insert(key.clone(), Instant::now());
        }
        if reply.is_closed() {
            return;
        }
        let data = download.as_deref().unwrap_or_default();
        match store.write(|w| match hd {
            true => w.cache_hd(&key, data, self.cap),
            false => w.cache_media(&key, data, self.cap),
        }) {
            Ok(true) => {
                let _ = reply.send(Ok(preview));
            }
            Ok(false) => {
                let _ = reply.send(Err(LoadError::Unavailable));
            }
            Err(e) => {
                log::warn!("could not cache media: {e}");
                let _ = reply.send(Err(LoadError::Retry));
            }
        }
    }
}

fn attachment(message: &wa::Message) -> Option<(&dyn Downloadable, Option<&[u8]>)> {
    // Older databases may contain a wrapped view-once photo.
    if super::is_once(message) {
        return None;
    }
    let base = message.get_base_message();
    if let Some(photo) = base.image_message.as_option() {
        return Some((photo, photo.jpeg_thumbnail.as_deref()));
    }
    let sticker = base.sticker_message.as_option()?;
    Some((sticker, sticker.png_thumbnail.as_deref()))
}

trait Downloader {
    async fn fetch(self, item: &dyn Downloadable) -> Option<Vec<u8>>;
}

/// A client, if online, and whether the media may be unencrypted.
impl Downloader for (Option<&Client>, Plain) {
    async fn fetch(self, item: &dyn Downloadable) -> Option<Vec<u8>> {
        download(self.0?, item, MAX_BYTES, self.1).await
    }
}

/// Whether media may come unencrypted, as Channel posts' media does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Plain {
    Refused,
    Allowed,
}

impl Plain {
    pub fn allowed_in(chat: &str) -> Self {
        if chat.ends_with("@newsletter") {
            Plain::Allowed
        } else {
            Plain::Refused
        }
    }
}

pub(super) async fn download(
    client: &Client,
    item: &dyn Downloadable,
    limit: u64,
    plain: Plain,
) -> Option<Vec<u8>> {
    // Chat attachments are encrypted on WhatsApp's CDN. Channel media is
    // public: unencrypted, but still from the CDN and checked by its hash.
    let unencrypted_ok = plain == Plain::Allowed && item.file_sha256().is_some();
    if (!item.is_encrypted() && !unencrypted_ok)
        || item.static_url().is_some()
        || item.file_length().is_some_and(|n| n > limit)
    {
        return None;
    }
    let limits = DownloadLimits::new(limit + 32, limit);
    tokio::time::timeout(Duration::from_secs(30), client.download(item, limits))
        .await
        .ok()?
        .ok()
}

/// The HD copy if there is one and it loads, else the standard one. Also
/// says which it was.
async fn best(
    hd: Option<MediaSource>,
    source: MediaSource,
    fit: Fit,
    client: impl Downloader + Copy,
    reply: &mut Reply,
) -> Result<(Preview, Option<Vec<u8>>, bool), LoadError> {
    let sharp = if fit == Fit::Full { Fit::Hd } else { fit };
    if let Some(hd) = hd
        && let Ok((preview, download)) = load(hd, sharp, client, reply).await
        && !preview.thumbnail
    {
        return Ok((preview, download, true));
    }
    let (preview, download) = load(source, fit, client, reply).await?;
    Ok((preview, download, false))
}

async fn load(
    source: MediaSource,
    fit: Fit,
    client: impl Downloader,
    reply: &mut Reply,
) -> Result<(Preview, Option<Vec<u8>>), LoadError> {
    let (bytes, thumbnail, cache) = match source {
        MediaSource::Cached(bytes) => (Some(bytes), None, false),
        MediaSource::Original(raw) => {
            let message = <wa::Message as waproto::protobuf::Message>::decode_from_slice(&raw)
                .map_err(|_| LoadError::Unavailable)?;
            // A business message's picture loads like a photo.
            let message =
                super::interactive::header_media(message.get_base_message()).unwrap_or(message);
            let (item, thumbnail) = attachment(&message).ok_or(LoadError::Unavailable)?;
            let bytes = tokio::select! {
                biased;
                _ = reply.closed() => return Err(LoadError::Unavailable),
                result = client.fetch(item) => result,
            };
            (bytes, thumbnail.map(<[u8]>::to_vec), true)
        }
    };
    tokio::task::spawn_blocking(move || {
        if let Some(preview) = bytes.as_deref().and_then(|b| Preview::decode_fit(b, fit)) {
            return Ok((preview, if cache { bytes } else { None }));
        }
        let pixels = thumbnail
            .as_deref()
            .and_then(decode)
            .ok_or(LoadError::Retry)?;
        Ok((Preview::new(pixels, true), None))
    })
    .await
    .map_err(|_| LoadError::Retry)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};
    use waproto::protobuf::{Message, MessageField};

    fn sample() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        RgbaImage::from_pixel(1, 1, Rgba([1, 2, 3, 255]))
            .write_to(&mut out, ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    enum Fake {
        Photo(Vec<u8>),
        Pending,
        Forbidden,
    }

    impl Downloader for Fake {
        async fn fetch(self, item: &dyn Downloadable) -> Option<Vec<u8>> {
            match self {
                Fake::Photo(data) => {
                    assert_eq!(item.direct_path(), Some("/photo"));
                    Some(data)
                }
                Fake::Pending => std::future::pending().await,
                Fake::Forbidden => panic!("unexpected download"),
            }
        }
    }

    fn original() -> MediaSource {
        let mut photo = wa::message::ImageMessage::default();
        photo.direct_path = Some("/photo".into());
        photo.jpeg_thumbnail = Some(sample());
        let mut message = wa::Message::default();
        message.image_message = MessageField::some(photo);
        MediaSource::Original(message.encode_to_vec())
    }

    #[test]
    fn only_channels_take_unencrypted_media() {
        assert_eq!(Plain::allowed_in("1203@newsletter"), Plain::Allowed);
        assert_eq!(Plain::allowed_in("111@s.whatsapp.net"), Plain::Refused);
        assert_eq!(Plain::allowed_in("123-456@g.us"), Plain::Refused);
    }

    #[tokio::test]
    async fn only_a_decodable_download_goes_into_the_cache() {
        let (mut tx, _rx) = oneshot::channel();
        let (preview, bytes) = load(original(), Fit::Full, Fake::Photo(sample()), &mut tx)
            .await
            .unwrap();
        assert!(!preview.thumbnail);
        assert_eq!(bytes, Some(sample()));

        let (preview, bytes) = load(original(), Fit::Full, Fake::Photo(vec![0]), &mut tx)
            .await
            .unwrap();
        assert!(preview.thumbnail);
        assert!(bytes.is_none());
    }

    #[tokio::test]
    async fn leaving_the_chat_cancels_an_in_flight_download() {
        let (mut tx, rx) = oneshot::channel();
        let job = load(original(), Fit::Full, Fake::Pending, &mut tx);
        tokio::pin!(job);
        assert!(futures::poll!(&mut job).is_pending());
        drop(rx);
        assert!(matches!(
            futures::poll!(job),
            std::task::Poll::Ready(Err(LoadError::Unavailable))
        ));
    }

    #[tokio::test]
    async fn an_hd_copy_that_wont_load_leaves_the_standard_one() {
        #[derive(Clone, Copy)]
        struct Only(&'static str);
        impl Downloader for Only {
            async fn fetch(self, item: &dyn Downloadable) -> Option<Vec<u8>> {
                (item.direct_path() == Some(self.0)).then(sample)
            }
        }
        let at = |path: &str| {
            let mut image = wa::message::ImageMessage::default();
            image.direct_path = Some(path.into());
            image.jpeg_thumbnail = Some(sample());
            let mut message = wa::Message::default();
            message.image_message = MessageField::some(image);
            MediaSource::Original(message.encode_to_vec())
        };
        for (up, was_hd) in [("/hd", true), ("/sd", false)] {
            let (mut tx, _rx) = oneshot::channel();
            let (preview, download, hd) =
                best(Some(at("/hd")), at("/sd"), Fit::Full, Only(up), &mut tx)
                    .await
                    .unwrap();
            assert!(!preview.thumbnail && download.is_some());
            assert_eq!(hd, was_hd);
        }
    }

    #[tokio::test]
    async fn offline_reads_cached_media_or_the_embedded_preview() {
        let (mut tx, _rx) = oneshot::channel();
        let (preview, download) = load(
            MediaSource::Cached(sample()),
            Fit::Full,
            Fake::Forbidden,
            &mut tx,
        )
        .await
        .unwrap();
        assert!(!preview.thumbnail);
        assert_eq!(preview.frames[0].buffer().as_raw(), &[1, 2, 3, 255]);
        assert!(download.is_none());

        let mut sticker = wa::message::StickerMessage::default();
        sticker.png_thumbnail = Some(sample());
        let mut message = wa::Message::default();
        message.sticker_message = MessageField::some(sticker);
        let source = MediaSource::Original(message.encode_to_vec());
        let (preview, download) = load(source, Fit::Full, (None, Plain::Refused), &mut tx)
            .await
            .unwrap();
        assert!(preview.thumbnail);
        assert!(download.is_none());
    }

    #[tokio::test]
    async fn even_an_old_view_once_record_cannot_supply_a_thumbnail() {
        let (mut tx, _rx) = oneshot::channel();
        let mut photo = wa::message::ImageMessage::default();
        photo.view_once = Some(true);
        photo.jpeg_thumbnail = Some(sample());
        let mut message = wa::Message::default();
        message.image_message = MessageField::some(photo);
        let source = MediaSource::Original(message.encode_to_vec());
        assert_eq!(
            load(source, Fit::Full, Fake::Forbidden, &mut tx)
                .await
                .unwrap_err(),
            LoadError::Unavailable
        );
    }
}
