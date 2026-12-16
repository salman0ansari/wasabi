//! One handoff to the pinned ordinary app-state verbs. The SDK can sync
//! the collection and rebuild only after a definite 409 conflict. No app
//! retry, connection recovery, or synthesized observation is started here.
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use whatsapp_rust::prelude::Client;

use crate::{
    relations::local,
    text::Routes,
    wire::{Scope, SetChat, Setting, SettingOutcome},
};

const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

fn valid_expiry(until: i64) -> bool {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| i64::try_from(now.as_millis()).ok())
        .is_some_and(|now| until > now && until.saturating_sub(now) <= WEEK_MS)
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    account: Scope,
    action: SetChat,
) -> SettingOutcome {
    let Some(chat) = routes.open_chat_route(&account, &action.peer, action.group, action.route)
    else {
        return SettingOutcome::NotStarted;
    };
    if !client.is_logged_in()
        || !client.is_socket_connected()
        || routes.account_scope(&client) != Some(account)
        || (!action.group && local(&client, &chat))
        || matches!(action.setting, Setting::MuteUntil(until) if !valid_expiry(until))
    {
        return SettingOutcome::NotStarted;
    }
    let apply = async {
        let actions = client.chat_actions();
        match action.setting {
            Setting::Archive(true) => actions.archive_chat(&chat, None).await,
            Setting::Archive(false) => actions.unarchive_chat(&chat, None).await,
            Setting::Pin(true) => actions.pin_chat(&chat).await,
            Setting::Pin(false) => actions.unpin_chat(&chat).await,
            Setting::MuteUntil(until) => actions.mute_chat_until(&chat, until).await,
            Setting::MuteIndefinitely => actions.mute_chat(&chat).await,
            Setting::Unmute => actions.unmute_chat(&chat).await,
            // Account chat mark only. Never send readMessages receipts.
            Setting::Read(value) => actions.mark_chat_as_read(&chat, value, None).await,
        }
    };
    match tokio::time::timeout(Duration::from_secs(90), apply).await {
        Ok(Ok(())) => SettingOutcome::AwaitObservation,
        _ => SettingOutcome::Unknown,
    }
}
