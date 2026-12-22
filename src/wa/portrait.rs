//! Profile pictures, kept on disk so they show at once on the next launch.
//!
//! Each address has `<address>.jpg` (the picture) or `<address>.none` (no
//! picture, or it's private), plus `<address>.id`, WhatsApp's id for the
//! picture. Once opened, the full-size one is kept too, as `.full` with its
//! `.full-id`. Anything older than a day is checked again in the background;
//! an unchanged picture isn't downloaded again. The folder sits in the
//! account folder, so unlinking removes it.
use super::*;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use whatsapp_rust::{
    ProfilePictureLookup, ProfilePictureRequest, ProfilePictureTarget, ProfilePictureType,
};

/// How long a stored answer is trusted before asking WhatsApp again.
const FRESH: Duration = Duration::from_secs(24 * 3600);
/// Lookups in flight at once.
const PARALLEL: usize = 4;
const LIMIT: u64 = 512 * 1024;
/// A full-size picture is about 640 px square; allow well over that.
const FULL_LIMIT: u64 = 4 * 1024 * 1024;
/// The longer side of a full-size picture as kept in memory.
const FULL_SIDE: u32 = 1280;

/// Why there is no full-size picture to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullPhotoError {
    /// There is none for us: removed, or hidden by their privacy settings.
    Hidden,
    /// Offline, or WhatsApp didn't deliver it.
    Failed,
}

#[derive(Clone)]
pub(super) struct Portraits {
    dir: PathBuf,
    lookups: Arc<tokio::sync::Semaphore>,
}

enum Stored {
    Picture(Vec<u8>),
    Nothing,
}

impl Portraits {
    pub fn new(account: &Path) -> Portraits {
        Portraits {
            dir: account.join("portraits"),
            lookups: Arc::new(tokio::sync::Semaphore::new(PARALLEL)),
        }
    }

    /// Answer from disk when possible, then make sure the stored answer is
    /// current. Offline with nothing stored, the reply is dropped so the UI
    /// asks again once connected.
    pub fn request(
        &self,
        client: &Arc<Client>,
        online: bool,
        address: String,
        reply: tokio::sync::oneshot::Sender<Option<Preview>>,
    ) {
        let Some(base) = self.base(&address) else {
            let _ = reply.send(None);
            return;
        };
        let this = self.clone();
        let client = client.clone();
        tokio::spawn(async move {
            let mut reply = Some(reply);
            let stored = tokio::task::spawn_blocking({
                let base = base.clone();
                move || {
                    read(&base).map(|(stored, age)| {
                        let preview = match &stored {
                            Stored::Picture(bytes) => preview(bytes),
                            Stored::Nothing => None,
                        };
                        (preview, age)
                    })
                }
            })
            .await
            .ok()
            .flatten();
            let stale = match stored {
                Some((preview, age)) => {
                    if let Some(reply) = reply.take() {
                        let _ = reply.send(preview);
                    }
                    age > FRESH
                }
                None => true,
            };
            if !online || !stale {
                return;
            }
            let _permit = this.lookups.acquire().await;
            let fetched = match reply.as_mut() {
                // Nobody is waiting any more.
                Some(waiting) => tokio::select! {
                    _ = waiting.closed() => return,
                    fetched = fetch(&client, &address, &base) => fetched,
                },
                None => fetch(&client, &address, &base).await,
            };
            if let Some(reply) = reply {
                let _ = reply.send(fetched.as_deref().and_then(preview));
            }
        });
    }

    /// The full-size picture, for the viewer: the stored one while it's
    /// still their picture, or else WhatsApp's, which is then stored.
    pub fn full(
        &self,
        client: &Arc<Client>,
        online: bool,
        address: String,
        mut reply: tokio::sync::oneshot::Sender<Result<Preview, FullPhotoError>>,
    ) {
        let Some(base) = self.base(&address) else {
            let _ = reply.send(Err(FullPhotoError::Failed));
            return;
        };
        let client = client.clone();
        tokio::spawn(async move {
            let kept = tokio::task::spawn_blocking({
                let base = base.clone();
                move || full_preview(&read_full(&base)?).ok()
            });
            if let Ok(Some(photo)) = kept.await {
                let _ = reply.send(Ok(photo));
                return;
            }
            if !online {
                let _ = reply.send(Err(FullPhotoError::Failed));
                return;
            }
            tokio::select! {
                // The viewer was closed.
                _ = reply.closed() => {}
                photo = fetch_full(&client, &address, &base) => {
                    let _ = reply.send(photo);
                }
            }
        });
    }

    /// The path of an address's files without extension, if the address is
    /// one with a profile picture.
    fn base(&self, address: &str) -> Option<PathBuf> {
        let jid = address.parse::<Jid>().ok()?;
        let wanted = jid.server == Server::Group
            || address.ends_with("@s.whatsapp.net")
            || address.ends_with("@lid");
        let safe = !address.is_empty()
            && !address.starts_with('.')
            && address
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | ':'));
        (wanted && safe).then(|| self.dir.join(address))
    }
}

fn with(base: &Path, ext: &str) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(".");
    name.push(ext);
    PathBuf::from(name)
}

fn age(path: &Path) -> Option<Duration> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        SystemTime::now()
            .duration_since(modified)
            .unwrap_or_default(),
    )
}

fn read(base: &Path) -> Option<(Stored, Duration)> {
    let jpg = with(base, "jpg");
    if let Some(age) = age(&jpg) {
        return Some((Stored::Picture(std::fs::read(&jpg).ok()?), age));
    }
    let age = age(&with(base, "none"))?;
    Some((Stored::Nothing, age))
}

fn preview(bytes: &[u8]) -> Option<Preview> {
    let pixels = crate::media::decode(bytes)?;
    Some(Preview::new(
        image::imageops::thumbnail(&pixels, 128, 128),
        false,
    ))
}

fn allowed(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.port().is_none()
            && u.username().is_empty()
            && u.password().is_none()
            && u.domain().is_some_and(|host| {
                host.ends_with(".whatsapp.net") || host.ends_with(".whatsapp.com")
            })
    })
}

fn target(jid: &Jid) -> ProfilePictureTarget<'_> {
    if jid.server == Server::Group {
        ProfilePictureTarget::Group(jid)
    } else {
        ProfilePictureTarget::Contact(jid)
    }
}

/// Download a picture, only from WhatsApp and only up to `limit` bytes.
fn download(
    http: &dyn whatsapp_rust::http::HttpClient,
    url: String,
    limit: u64,
) -> Option<Vec<u8>> {
    if !allowed(&url) {
        return None;
    }
    let reply = http
        .execute_streaming(whatsapp_rust::http::HttpRequest::get(url))
        .ok()?;
    if reply.status_code != 200 {
        return None;
    }
    within(reply.body, limit)
}

/// All of `body`, unless it's longer than `limit`.
fn within(body: impl Read, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    body.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

/// A downloaded full-size picture, decoded within the size limits.
fn full_preview(bytes: &[u8]) -> Result<Preview, FullPhotoError> {
    crate::media::decode_within(bytes, FULL_SIDE)
        .map(|pixels| Preview::new(pixels, false))
        .ok_or(FullPhotoError::Failed)
}

async fn fetch_full(
    client: &Client,
    address: &str,
    base: &Path,
) -> Result<Preview, FullPhotoError> {
    let jid = address.parse::<Jid>().map_err(|_| FullPhotoError::Failed)?;
    let request = ProfilePictureRequest::new(target(&jid), ProfilePictureType::Full)
        .timeout(Some(Duration::from_secs(10)));
    let lookup = client
        .pictures()
        .lookup(request)
        .await
        .map_err(|_| FullPhotoError::Failed)?;
    let (url, id) = match lookup {
        ProfilePictureLookup::Found(picture) => (picture.url.clone(), picture.id.clone()),
        ProfilePictureLookup::NotFound | ProfilePictureLookup::NotAuthorized => {
            return Err(FullPhotoError::Hidden);
        }
        _ => return Err(FullPhotoError::Failed),
    };
    let http = client.http_client().clone();
    let base = base.to_owned();
    tokio::task::spawn_blocking(move || {
        let bytes = download(&*http, url, FULL_LIMIT).ok_or(FullPhotoError::Failed)?;
        let photo = full_preview(&bytes)?;
        store_full(&base, &bytes, &id);
        Ok(photo)
    })
    .await
    .unwrap_or(Err(FullPhotoError::Failed))
}

/// Ask WhatsApp for the current picture and store the answer. Returns the
/// picture's bytes, or None when there is none. A failed lookup keeps
/// whatever was stored.
async fn fetch(client: &Client, address: &str, base: &Path) -> Option<Vec<u8>> {
    let jid = address.parse::<Jid>().ok()?;
    let known = std::fs::read_to_string(with(base, "id")).ok();
    let has_picture = with(base, "jpg").exists();
    let request = ProfilePictureRequest::new(target(&jid), ProfilePictureType::Preview)
        .existing_id(known.as_deref().filter(|_| has_picture))
        .timeout(Some(Duration::from_secs(6)));
    let lookup = client.pictures().lookup(request).await.ok()?;
    let base = base.to_owned();
    let http = client.http_client().clone();
    tokio::task::spawn_blocking(move || match lookup {
        ProfilePictureLookup::Unchanged if has_picture => {
            touch(&with(&base, "jpg"));
            std::fs::read(with(&base, "jpg")).ok()
        }
        ProfilePictureLookup::Found(picture) => {
            let bytes = download(&*http, picture.url, LIMIT)?;
            crate::media::decode(&bytes)?;
            store(&base, Some((&bytes, &picture.id)));
            Some(bytes)
        }
        ProfilePictureLookup::NotFound | ProfilePictureLookup::NotAuthorized => {
            store(&base, None);
            None
        }
        // Unchanged with nothing stored, or an answer this version doesn't know.
        _ => None,
    })
    .await
    .ok()
    .flatten()
}

/// The stored full-size picture, if it's of the same picture as the small
/// one. The small one is checked daily, so a new picture replaces both.
fn read_full(base: &Path) -> Option<Vec<u8>> {
    let small = std::fs::read(with(base, "id")).ok()?;
    let full = std::fs::read(with(base, "full-id")).ok()?;
    (small == full).then(|| std::fs::read(with(base, "full")).ok())?
}

fn store_full(base: &Path, bytes: &[u8], id: &str) {
    // The id goes last: without it the picture isn't used.
    let _ = std::fs::remove_file(with(base, "full-id"));
    if !(write(&with(base, "full"), bytes) && write(&with(base, "full-id"), id.as_bytes())) {
        log::warn!("couldn't store a full-size profile picture");
    }
}

/// Replace what's stored for an address: a picture and its id, or "none".
fn store(base: &Path, picture: Option<(&[u8], &str)>) {
    let Some(dir) = base.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let written = match picture {
        Some((bytes, id)) => {
            let _ = std::fs::remove_file(with(base, "none"));
            write(&with(base, "jpg"), bytes) && write(&with(base, "id"), id.as_bytes())
        }
        None => {
            let _ = std::fs::remove_file(with(base, "jpg"));
            let _ = std::fs::remove_file(with(base, "id"));
            let _ = std::fs::remove_file(with(base, "full"));
            let _ = std::fs::remove_file(with(base, "full-id"));
            write(&with(base, "none"), b"")
        }
    };
    if !written {
        log::warn!("couldn't store a profile picture");
    }
}

/// Write through a temporary file so a crash never leaves half a picture.
fn write(path: &Path, bytes: &[u8]) -> bool {
    let tmp = with(path, "tmp");
    std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, path).is_ok()
}

fn touch(path: &Path) {
    if let Ok(file) = std::fs::File::options().append(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restrict_portraits_to_https_on_whatsapp_hosts() {
        assert!(allowed("https://pps.whatsapp.net/image"));
        for url in [
            "https://example.org/a",
            "https://pps.whatsapp.net.example.org",
            "http://pps.whatsapp.net",
            "https://pps.whatsapp.net@localhost",
        ] {
            assert!(!allowed(url));
        }
    }

    #[test]
    fn full_photos_are_bounded_in_bytes_and_pixels() {
        assert_eq!(within(&[1u8; 8][..], 8).map(|b| b.len()), Some(8));
        assert_eq!(within(&[1u8; 9][..], 8), None);
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(2000, 1000)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let shown = full_preview(png.get_ref()).unwrap();
        assert_eq!(shown.frames[0].buffer().dimensions(), (1280, 640));
        assert!(matches!(
            full_preview(b"<html>"),
            Err(FullPhotoError::Failed)
        ));
    }

    #[test]
    fn stored_answers_replace_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let p = Portraits::new(dir.path());
        assert!(p.base("../x@s.whatsapp.net").is_none());
        assert!(p.base("status@broadcast").is_none());
        let base = p.base("123@s.whatsapp.net").unwrap();
        assert!(read(&base).is_none());

        store(&base, Some((b"jpeg bytes", "42")));
        assert!(matches!(read(&base), Some((Stored::Picture(b), _)) if b == b"jpeg bytes"));
        assert_eq!(std::fs::read_to_string(with(&base, "id")).unwrap(), "42");

        // The full-size one counts only while it's of the same picture.
        assert!(read_full(&base).is_none());
        store_full(&base, b"big jpeg", "42");
        assert_eq!(read_full(&base).as_deref(), Some(&b"big jpeg"[..]));
        store(&base, Some((b"new jpeg", "43")));
        assert!(read_full(&base).is_none());

        store(&base, None);
        assert!(!with(&base, "full").exists());
        assert!(matches!(read(&base), Some((Stored::Nothing, _))));
        assert!(!with(&base, "id").exists());
    }
}
