//! Only freshly committed supported attachments leave a short-lived, one-use
//! reference here. Nothing capable of issuing a CDN request crosses to Studio.
use std::{
    collections::VecDeque,
    io::Cursor,
    sync::Arc,
    time::{Duration, Instant},
};

use whatsapp_rust::{
    Client, TokioRuntime,
    download::{
        DEFAULT_MEDIA_HOSTS, DownloadLimits, DownloadParams, Downloadable, MediaDownloader,
        MediaHost, MediaRoute, MediaType,
    },
    http::UreqHttpClient,
    prelude::wa,
};

use crate::{
    text::{Routes, ordinary_video, ordinary_viewable_png, static_sticker},
    wire::{MediaKey, MediaKind, MediaLookup, MediaPurpose, Mutation, MutationAction, Scope, Text},
};

pub(crate) const CAPACITY: usize = 32;
const LIFETIME: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy)]
pub(crate) struct PhotoScope {
    account: Scope,
    peer: Scope,
    group: bool,
    reference: Scope,
}

impl PhotoScope {
    pub(crate) fn revoked(self, account: Scope, events: &[Mutation]) -> bool {
        self.account == account
            && events.iter().any(|event| {
                !event.own
                    && event.peer == self.peer
                    && event.group == self.group
                    && event.target == self.reference
                    && matches!(&event.action, MutationAction::Revoke)
            })
    }
}

#[derive(Clone)]
pub(crate) struct Capability {
    scope: Scope,
    lookup: MediaLookup,
    expires: Instant,
    // The two deliberate actions may each use their own single budget.
    // Neither a fetch result nor private content is retained here.
    params: Arc<DownloadParams>,
    may_save: bool,
    preview: Option<PhotoScope>,
}

fn cdn_path(path: &str) -> bool {
    let route = path.split_once('?').map_or(path, |(route, _)| route);
    if !route.starts_with("/v/")
        || path.len() > 2048
        || !path
            .bytes()
            .all(|ch| ch.is_ascii_graphic() && !matches!(ch, b'\\' | b'#'))
        || route.split('/').any(|part| matches!(part, "." | ".."))
    {
        return false;
    }
    !route.as_bytes().windows(3).any(|p| {
        p.eq_ignore_ascii_case(b"%2e")
            || p.eq_ignore_ascii_case(b"%2f")
            || p.eq_ignore_ascii_case(b"%5c")
    })
}

impl Capability {
    pub(crate) fn capture(
        scope: Scope,
        lookup: MediaLookup,
        row: &Text,
        message: &wa::Message,
    ) -> Option<Self> {
        if !lookup.kind.supports_copy(lookup.bytes) {
            return None;
        }
        let (payload, ty): (&dyn Downloadable, MediaType) = match lookup.kind {
            MediaKind::ImageJpeg | MediaKind::ImagePng => {
                (message.image_message.as_option()?, MediaType::Image)
            }
            MediaKind::Pdf => (message.document_message.as_option()?, MediaType::Document),
            MediaKind::AudioOpus | MediaKind::VoiceOpus => {
                (message.audio_message.as_option()?, MediaType::Audio)
            }
            MediaKind::StickerWebp => {
                let sticker = static_sticker(message)?;
                if sticker.file_length != Some(lookup.bytes) {
                    return None;
                }
                (sticker, MediaType::Sticker)
            }
            MediaKind::VideoMp4 => {
                let video = ordinary_video(message)?;
                if video.file_length != Some(lookup.bytes) {
                    return None;
                }
                (video, MediaType::Video)
            }
        };
        let path = payload.direct_path().filter(|p| cdn_path(p))?;
        let params = DownloadParams::encrypted(
            path,
            payload.media_key()?,
            payload.file_sha256()?,
            payload.file_enc_sha256()?,
            lookup.bytes,
            ty,
        )
        .ok()?;
        let preview = row
            .reference
            .as_ref()
            .filter(|key| {
                lookup.kind == MediaKind::ImagePng
                    && !key.forwarded
                    && key.quote.is_none()
                    && key.reply_capsule.is_none()
                    && key.identity != [0; 32]
                    && ordinary_viewable_png(message, lookup.bytes)
            })
            .map(|key| PhotoScope {
                account: scope,
                peer: lookup.key.0,
                group: row.group_author.is_some(),
                reference: key.identity,
            });
        Some(Self {
            scope,
            lookup,
            expires: Instant::now() + LIFETIME,
            params: Arc::new(params),
            may_save: true,
            preview,
        })
    }

    fn supports(&self, purpose: MediaPurpose) -> bool {
        match purpose {
            MediaPurpose::Save => self.may_save,
            MediaPurpose::ViewPng => self.preview.is_some(),
        }
    }

    pub(crate) fn preview_scope(&self, purpose: MediaPurpose) -> Option<PhotoScope> {
        if purpose == MediaPurpose::ViewPng {
            self.preview
        } else {
            None
        }
    }

    pub(crate) async fn fetch(self, client: Arc<Client>, routes: Arc<Routes>) -> Option<Vec<u8>> {
        let current = || {
            self.expires > Instant::now()
                && client.is_logged_in()
                && client.is_socket_connected()
                && routes.account_scope(&client) == Some(self.scope)
        };
        if !current() {
            return None;
        }

        // Dedicated streaming TLS adapter, one documented SDK CDN origin, no
        // redirect, proxy, media-conn refresh, re-upload, or app-driven retry.
        // Encrypted body is CBC padded to the next block plus its 10-byte MAC.
        let wire = (self.lookup.bytes / 16 + 1) * 16 + 10;
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .proxy(None)
            .max_redirects(0)
            .max_idle_connections(0)
            .input_buffer_size(16 * 1024)
            .output_buffer_size(16 * 1024)
            .timeout_global(Some(Duration::from_secs(35)))
            .tls_config(UreqHttpClient::tls_config_builder().build())
            .build()
            .new_agent();
        let http = UreqHttpClient::with_agent(agent).with_max_body_bytes(wire + 1);
        let downloader = MediaDownloader::new(
            Arc::new(http),
            Arc::new(TokioRuntime),
            MediaRoute::new(vec![MediaHost::new(DEFAULT_MEDIA_HOSTS[0])]),
        );
        let mut staged = Vec::new();
        staged.try_reserve_exact(self.lookup.bytes as usize).ok()?;
        let result = downloader
            .download_to_writer(
                self.params.as_ref(),
                Cursor::new(staged),
                DownloadLimits::new(wire, self.lookup.bytes),
            )
            .await
            .ok()?
            .into_inner();
        (result.len() as u64 == self.lookup.bytes && current()).then_some(result)
    }
}

#[derive(Default)]
pub(crate) struct Cache(VecDeque<Capability>);

impl Cache {
    pub(crate) fn prune(&mut self) {
        let now = Instant::now();
        self.0.retain(|entry| entry.expires > now);
    }

    pub(crate) fn commit(&mut self, candidates: Vec<Capability>, committed: &[MediaKey]) {
        self.prune();
        for item in candidates {
            if !committed.contains(&item.lookup.key)
                || self
                    .0
                    .iter()
                    .any(|prior| prior.lookup.key == item.lookup.key)
            {
                continue;
            }
            if self.0.len() == CAPACITY {
                self.0.pop_front();
            }
            self.0.push_back(item);
        }
    }

    pub(crate) fn has(&mut self, scope: Scope, lookup: MediaLookup, purpose: MediaPurpose) -> bool {
        self.prune();
        self.0
            .iter()
            .any(|entry| entry.scope == scope && entry.lookup == lookup && entry.supports(purpose))
    }

    pub(crate) fn revoke_previews(&mut self, account: Scope, events: &[Mutation]) {
        for entry in &mut self.0 {
            if entry
                .preview
                .is_some_and(|scope| scope.revoked(account, events))
            {
                entry.preview = None;
            }
        }
        self.0
            .retain(|entry| entry.preview.is_some() || entry.may_save);
    }

    pub(crate) fn take(
        &mut self,
        scope: Scope,
        lookup: MediaLookup,
        purpose: MediaPurpose,
    ) -> Option<Capability> {
        self.prune();
        let position = self.0.iter().position(|entry| {
            entry.scope == scope && entry.lookup == lookup && entry.supports(purpose)
        })?;
        let entry = self.0.get_mut(position)?;
        let grant = entry.clone();
        match purpose {
            MediaPurpose::Save => entry.may_save = false,
            MediaPurpose::ViewPng => entry.preview = None,
        }
        if !entry.may_save && entry.preview.is_none() {
            self.0.remove(position);
        }
        Some(grant)
    }
}
