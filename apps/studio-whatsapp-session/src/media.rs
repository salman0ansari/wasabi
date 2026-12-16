//! Only freshly committed supported attachments leave a short-lived, one-use
//! reference here. Nothing capable of issuing a CDN request crosses to Studio.
use std::{
    collections::{BTreeSet, VecDeque},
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
    prelude::{InboundMessage, MessageExt, ProtoMessage, wa},
};

use crate::{
    group_voice,
    text::{Routes, length_delimited, ordinary_video, ordinary_viewable_png, static_sticker},
    wire::{
        MAX_VOICE_PLAY_BYTES, MAX_VOICE_PLAY_SECONDS, MediaKey, MediaKind, MediaLookup,
        MediaPurpose, Mutation, MutationAction, Scope, Text,
    },
};

pub(crate) const CAPACITY: usize = 32;
const LIFETIME: Duration = Duration::from_secs(15 * 60);
const HIDDEN_VOICE_CAP: usize = 256;

#[derive(Clone, Copy)]
pub(crate) struct MemoryScope {
    account: Scope,
    peer: Scope,
    group: bool,
    reference: Scope,
    purpose: MediaPurpose,
    group_voice: Option<group_voice::Claim>,
}

impl MemoryScope {
    pub(crate) fn voice(self) -> bool {
        self.purpose == MediaPurpose::PlayVoice
    }

    pub(crate) fn group_voice(self) -> Option<group_voice::Claim> {
        self.group_voice
    }

    pub(crate) fn current(self, client: &Client, routes: &Routes) -> bool {
        self.group_voice
            .is_none_or(|claim| claim.live(client, routes))
    }

    fn voice_key(self) -> (Scope, Scope, Scope) {
        (self.account, self.peer, self.reference)
    }

    pub(crate) fn revoked(self, account: Scope, events: &[Mutation]) -> bool {
        self.account == account
            && events.iter().any(|event| {
                !event.own
                    && event.peer == self.peer
                    && event.group == self.group
                    && event.target == self.reference
                    && (matches!(&event.action, MutationAction::Revoke)
                        || self.voice()
                            && !self.group
                            && matches!(&event.action, MutationAction::RemovedForMe))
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
    preview: Option<MemoryScope>,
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

fn ordinary_voice(message: &wa::Message, bytes: u64) -> bool {
    let Some(audio) = message.audio_message.as_option() else {
        return false;
    };
    if !(1..=MAX_VOICE_PLAY_BYTES).contains(&bytes)
        || audio.ptt != Some(true)
        || audio.file_length != Some(bytes)
        || audio.view_once == Some(true)
        || audio
            .seconds
            .is_some_and(|seconds| !(1..=MAX_VOICE_PLAY_SECONDS).contains(&seconds))
        || message.is_view_once()
        || message.is_forwarded()
        || audio
            .context_info
            .as_option()
            .is_some_and(|info| info.encoded_len() != 0)
    {
        return false;
    }
    let meta = match message.message_context_info.as_option() {
        None => 0,
        Some(meta) => {
            let Some(size) = crate::polls::ordinary_context(meta) else {
                return false;
            };
            length_delimited(35, size)
        }
    };
    message.encoded_len() == length_delimited(8, audio.encoded_len()) + meta
}

impl Capability {
    pub(crate) fn withhold_voice(&mut self) {
        if self.preview.is_some_and(MemoryScope::voice) {
            self.preview = None;
        }
    }

    pub(crate) fn capture(
        client: &Client,
        routes: &Routes,
        scope: Scope,
        lookup: MediaLookup,
        row: &Text,
        incoming: &InboundMessage,
    ) -> Option<Self> {
        let message = &incoming.message;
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
        let preview = row.reference.as_ref().and_then(|key| {
            if key.forwarded
                || key.quote.is_some()
                || key.reply_capsule.is_some()
                || key.identity == [0; 32]
            {
                return None;
            }
            let (purpose, group_voice) = match lookup.kind {
                MediaKind::ImagePng if ordinary_viewable_png(message, lookup.bytes) => {
                    (MediaPurpose::ViewPng, None)
                }
                MediaKind::VoiceOpus if ordinary_voice(message, lookup.bytes) => {
                    let proof = if row.group_author.is_some() {
                        Some(group_voice::Claim::capture(
                            client, routes, scope, row, incoming,
                        )?)
                    } else {
                        None
                    };
                    (MediaPurpose::PlayVoice, proof)
                }
                _ => return None,
            };
            Some(MemoryScope {
                account: scope,
                peer: lookup.key.0,
                group: row.group_author.is_some(),
                reference: key.identity,
                purpose,
                group_voice,
            })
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

    fn supports(&self, purpose: MediaPurpose, group_author: Option<Scope>) -> bool {
        match purpose {
            MediaPurpose::Save => self.may_save,
            MediaPurpose::ViewPng => self.preview_scope(purpose).is_some(),
            MediaPurpose::PlayVoice => self.preview_scope(purpose).is_some_and(|scope| {
                scope.group_voice().map(group_voice::Claim::actor) == group_author
            }),
        }
    }

    pub(crate) fn preview_scope(&self, purpose: MediaPurpose) -> Option<MemoryScope> {
        self.preview.filter(|scope| scope.purpose == purpose)
    }

    pub(crate) async fn fetch(
        self,
        client: Arc<Client>,
        routes: Arc<Routes>,
        preview: Option<MemoryScope>,
    ) -> Option<Vec<u8>> {
        let current = || {
            self.expires > Instant::now()
                && client.is_logged_in()
                && client.is_socket_connected()
                && routes.account_scope(&client) == Some(self.scope)
                && preview.is_none_or(|scope| scope.current(&client, &routes))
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
pub(crate) struct Cache {
    entries: VecDeque<Capability>,
    voice_hidden: BTreeSet<(Scope, Scope, Scope)>,
    voice_closed: bool,
}

impl Cache {
    pub(crate) fn prune(&mut self) {
        let now = Instant::now();
        self.entries.retain(|entry| entry.expires > now);
    }

    pub(crate) fn commit(&mut self, candidates: Vec<Capability>, committed: &[MediaKey]) {
        self.prune();
        for mut item in candidates {
            if self.voice_closed
                || item.preview.is_some_and(|scope| {
                    scope.voice() && self.voice_hidden.contains(&scope.voice_key())
                })
            {
                item.withhold_voice();
            }
            if !committed.contains(&item.lookup.key)
                || self
                    .entries
                    .iter()
                    .any(|prior| prior.lookup.key == item.lookup.key)
            {
                continue;
            }
            if self.entries.len() == CAPACITY {
                self.entries.pop_front();
            }
            self.entries.push_back(item);
        }
    }

    pub(crate) fn find(
        &mut self,
        scope: Scope,
        lookup: MediaLookup,
        purpose: MediaPurpose,
        group_author: Option<Scope>,
    ) -> Option<&Capability> {
        self.prune();
        self.entries.iter().find(|entry| {
            entry.scope == scope && entry.lookup == lookup && entry.supports(purpose, group_author)
        })
    }

    pub(crate) fn voice_enabled(&self) -> bool {
        !self.voice_closed
    }

    pub(crate) fn voice_live(&self, scope: MemoryScope, client: &Client, routes: &Routes) -> bool {
        self.voice_enabled()
            && !self.voice_hidden.contains(&scope.voice_key())
            && scope.current(client, routes)
    }

    pub(crate) fn withhold_voice(&mut self) {
        self.voice_closed = true;
        self.voice_hidden.clear();
        for entry in &mut self.entries {
            entry.withhold_voice();
        }
        self.entries
            .retain(|entry| entry.preview.is_some() || entry.may_save);
    }

    pub(crate) fn revoke_previews(&mut self, account: Scope, events: &[Mutation]) {
        // Private removal of media isn't durable in the Workspace schema.
        // Don't resurrect a known hidden voice note from a later same-session commit.
        if !self.voice_closed {
            for event in events.iter().filter(|event| {
                !event.own
                    && (matches!(&event.action, MutationAction::Revoke)
                        || !event.group && matches!(&event.action, MutationAction::RemovedForMe))
            }) {
                let key = (account, event.peer, event.target);
                if self.voice_hidden.len() >= HIDDEN_VOICE_CAP && !self.voice_hidden.contains(&key)
                {
                    self.withhold_voice();
                    break;
                }
                self.voice_hidden.insert(key);
            }
        }
        for entry in &mut self.entries {
            if entry
                .preview
                .is_some_and(|scope| scope.revoked(account, events))
            {
                entry.preview = None;
            }
        }
        self.entries
            .retain(|entry| entry.preview.is_some() || entry.may_save);
    }

    pub(crate) fn take(
        &mut self,
        scope: Scope,
        lookup: MediaLookup,
        purpose: MediaPurpose,
        group_author: Option<Scope>,
    ) -> Option<Capability> {
        self.prune();
        let position = self.entries.iter().position(|entry| {
            entry.scope == scope && entry.lookup == lookup && entry.supports(purpose, group_author)
        })?;
        let entry = self.entries.get_mut(position)?;
        let grant = entry.clone();
        match purpose {
            MediaPurpose::Save => entry.may_save = false,
            MediaPurpose::ViewPng | MediaPurpose::PlayVoice => entry.preview = None,
        }
        if !entry.may_save && entry.preview.is_none() {
            self.entries.remove(position);
        }
        Some(grant)
    }
}
