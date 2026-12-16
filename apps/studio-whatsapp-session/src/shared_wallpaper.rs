//! The authenticated ordinary DM carrier behind ChatThemeUpdate. Observe
//! committed live Messages to check its original shape before any theme
//! projection unwraps or normalizes it. No requests, downloads or writes.
use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

use tokio::sync::watch;
use whatsapp_rust::{
    prelude::{
        Client, Event, EventHandler, EventInterest, EventKind, InboundMessage, ProtoMessage, wa,
    },
    types::{
        events::BatchOrigin,
        message::{EditAttribute, MessageCategory},
    },
};

use crate::{
    group_details::connected,
    relations::local,
    text::{Routes, direct, length_delimited},
    wire::{MAX_BATCH, MAX_SHARED_WALLPAPERS, Scope, SharedWallpaper},
};

const CLOCK_SKEW_MS: i64 = 300_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ready {
    account: Scope,
    after_ms: i64,
}

impl Ready {
    pub(crate) fn current(account: Scope) -> Option<Self> {
        Some(Self {
            account,
            after_ms: wall_ms()?,
        })
    }
}

fn wall_ms() -> Option<i64> {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

struct Change {
    peer: Scope,
    order: Option<i64>,
    wallpaper: Option<SharedWallpaper>,
}

#[derive(Default)]
pub(crate) struct Snapshot {
    ready: Option<Ready>,
    entries: BTreeMap<Scope, Change>,
    gap: bool,
}

impl Snapshot {
    fn begin(&mut self, ready: Ready) {
        if self.ready != Some(ready) {
            *self = Self {
                ready: Some(ready),
                ..Self::default()
            };
        }
    }

    fn incomplete(&mut self) {
        self.entries.clear();
        self.gap = true;
    }

    fn record(&mut self, change: Change) {
        if self.gap {
            return;
        }
        let Some(old) = self.entries.get_mut(&change.peer) else {
            if self.entries.len() == MAX_SHARED_WALLPAPERS {
                self.incomplete();
            } else {
                self.entries.insert(change.peer, change);
            }
            return;
        };
        match (old.order, change.order) {
            (Some(earlier), Some(later)) if later > earlier => *old = change,
            (Some(earlier), Some(later)) if later == earlier => {
                if old.wallpaper != change.wallpaper {
                    old.wallpaper = None; // conflicting equal versions cannot resurrect a choice
                }
            }
            (Some(_), None) => *old = change, // cannot order this setting; withhold for this link
            _ => (),
        }
    }

    pub(crate) fn for_account(&self, account: Scope) -> Vec<SharedWallpaper> {
        if self.gap || self.ready.is_none_or(|ready| ready.account != account) {
            return Vec::new();
        }
        self.entries
            .values()
            .filter_map(|row| row.wallpaper)
            .collect()
    }
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) ready: watch::Receiver<Option<Ready>>,
    pub(crate) latest: watch::Sender<Snapshot>,
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::Messages])
    }

    fn handle_event(&self, event: Arc<Event>) {
        let Event::Messages(batch) = &*event else {
            return;
        };
        if !batch.hook_committed || batch.origin != BatchOrigin::Live {
            return; // Never materialize history, offline drain, PDO or newsletter replay.
        }
        let (Some(client), Some(ready)) = (self.client.upgrade(), *self.ready.borrow()) else {
            return;
        };
        if !connected(&client, &self.routes, ready.account) {
            return;
        }
        if batch.messages.len() > MAX_BATCH {
            self.latest.send_modify(|s| {
                s.begin(ready);
                s.incomplete();
            });
            return;
        }
        for item in batch.messages.iter() {
            if let Some(change) = project(&client, &self.routes, ready, item) {
                self.latest.send_modify(|s| {
                    s.begin(ready);
                    s.record(change);
                });
            }
        }
    }
}

fn project(
    client: &Client,
    routes: &Routes,
    ready: Ready,
    item: &InboundMessage,
) -> Option<Change> {
    use wa::message::protocol_message::Type::ChatThemeSetting;
    let protocol = item.message.protocol_message.as_option()?;
    if protocol.r#type != Some(ChatThemeSetting) {
        return None;
    }
    let setting = protocol.chat_theme_setting.as_option()?;
    let info = &item.info;
    let src = &info.source;
    let chat = direct(&src.chat)?;
    if src.is_group
        || src.is_from_me
        || src.broadcast_list_owner.is_some()
        || direct(&src.sender).as_ref() != Some(&chat)
        || local(client, &chat)
        || src
            .sender_alt
            .as_ref()
            .is_some_and(|alt| direct(alt).is_none_or(|address| local(client, &address)))
        || src.recipient.is_some()
        || src.recipient_alt.is_some()
        || info.is_status_stanza
        || info.is_offline
        || info.bot_info.is_some()
        || info.device_sent_meta.is_some()
        || info.unavailable_request_id.is_some()
        || !matches!(info.category, MessageCategory::Empty)
        || !matches!(info.edit, EditAttribute::Empty)
        || item.edit_origin.is_some()
        || item.comment_target.is_some()
        || item.ephemeral_expiration.is_some_and(|n| n != 0)
        || info.meta_info.as_ref().is_some_and(|meta| {
            meta.is_group_status
                || meta.scheduled.is_some()
                || meta.session_scope.is_some()
                || meta.thread_message_id.is_some()
                || meta.target_id.is_some()
                || meta.target_chat.is_some()
                || meta.target_sender.is_some()
        })
        || !crate::relations::message_id(info.id.as_str())
    {
        return None;
    }
    let envelope_ms = info.timestamp.as_millis();
    if envelope_ms <= ready.after_ms || envelope_ms > wall_ms()?.saturating_add(CLOCK_SKEW_MS) {
        return None;
    }
    let len = setting.encoded_len();
    if len > 4 * 1024 || protocol.encoded_len() != 2 + length_delimited(30, len) {
        return None; // Not the pinned top-level setting.
    }
    let context_len = match item.message.message_context_info.as_option() {
        Some(ctx) => length_delimited(35, crate::polls::ordinary_context(ctx)?),
        None => 0,
    };
    if item.message.encoded_len() != context_len + length_delimited(12, protocol.encoded_len()) {
        return None; // Never unwrap an ephemeral, protected or mixed carrier.
    }
    let peer = routes.peer(&ready.account, &chat.to_string());
    let order = setting
        .setting_timestamp_ms
        .filter(|stamp| *stamp > 0 && stamp.abs_diff(envelope_ms) <= CLOCK_SKEW_MS as u64);
    // A clear, partial/image setting, or unusable solid replaces the offer
    // without revealing any opaque catalog id, URL, doodle, key or image.
    let wallpaper = order.and_then(|version_ms| solid(setting, peer, version_ms));
    Some(Change {
        peer,
        order,
        wallpaper,
    })
}

fn solid(
    setting: &wa::message::ChatThemeSetting,
    peer: Scope,
    version_ms: i64,
) -> Option<SharedWallpaper> {
    use wa::message::chat_theme_setting::Wallpaper::SolidColor;
    if setting.clear_theme == Some(true) {
        return None;
    }
    let SolidColor(wall) = setting.wallpaper.as_ref()? else {
        return None;
    };
    if wall.is_doodle_enabled == Some(true)
        || wall.doodle_light_argb.is_some()
        || wall.doodle_dark_argb.is_some()
    {
        return None;
    }
    let wall = SharedWallpaper {
        peer,
        version_ms,
        light: wall.background_light_argb?,
        dark: wall.background_dark_argb?,
    };
    wall.supported().then_some(wall)
}
