//! Explicit own-account GET and one confirmed readreceipts-only SET.
//! The standard GET returns all categories; only readreceipts can cross the
//! pipe. It never publishes the result to the SDK gate or any app store.
use std::{fmt, sync::Arc, time::Duration};

use whatsapp_rust::{
    Server,
    prelude::Client,
    request::InfoQuery,
    wacore::iq::{
        privacy::{PrivacyCategory, PrivacySettingsSpec, PrivacyValue},
        spec::IqSpec,
    },
    wacore_binary::{NodeRef, node::ValueRef},
};

use crate::{
    group_details::{connected, string_attr},
    protocol_store::WorkerStore,
    text::Routes,
    wire::{
        ReadPrivacyAccess, ReadPrivacyChange, ReadPrivacyChangeOutcome, ReadPrivacyObservation,
        ReadPrivacyValue, Scope,
    },
};

const MAX_CATEGORIES: usize = 32;

struct OwnPrivacy(PrivacySettingsSpec);

#[derive(Debug)]
struct InvalidPrivacyReply;

impl fmt::Display for InvalidPrivacyReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unverified own read receipt privacy")
    }
}

impl std::error::Error for InvalidPrivacyReply {}

pub(crate) fn server(node: &NodeRef<'_>, name: &str) -> bool {
    match node.get_attr(name) {
        Some(ValueRef::String(value)) => value.as_ref() == "s.whatsapp.net",
        Some(ValueRef::Jid(jid)) => {
            jid.user.is_empty()
                && jid.server == Server::Pn
                && jid.agent == 0
                && jid.device == 0
                && jid.integrator == 0
        }
        None => false,
    }
}

impl IqSpec for OwnPrivacy {
    type Response = ReadPrivacyValue;
    type Error = InvalidPrivacyReply;

    fn build_iq(&self) -> InfoQuery<'static> {
        self.0.build_iq()
    }

    fn uses_contextual_response(&self) -> bool {
        true
    }

    fn parse_response_with_context(
        &self,
        response: &NodeRef<'_>,
        request: &NodeRef<'_>,
    ) -> Result<Self::Response, Self::Error> {
        let id = string_attr(request, "id").ok_or(InvalidPrivacyReply)?;
        if !(1..=128).contains(&id.len())
            || request.tag() != "iq"
            || string_attr(request, "type") != Some("get")
            || !server(request, "to")
            || string_attr(response, "id") != Some(id)
        {
            return Err(InvalidPrivacyReply);
        }
        self.parse_response(response)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        if response.tag() != "iq"
            || string_attr(response, "type") != Some("result")
            || !server(response, "from")
        {
            return Err(InvalidPrivacyReply);
        }
        let [privacy] = response.children().ok_or(InvalidPrivacyReply)? else {
            return Err(InvalidPrivacyReply);
        };
        let rows = privacy.children().ok_or(InvalidPrivacyReply)?;
        if privacy.tag() != "privacy" || !(1..=MAX_CATEGORIES).contains(&rows.len()) {
            return Err(InvalidPrivacyReply);
        }
        let mut exact = false;
        for row in rows {
            let name = string_attr(row, "name").ok_or(InvalidPrivacyReply)?;
            let value = string_attr(row, "value").ok_or(InvalidPrivacyReply)?;
            if row.tag() != "category"
                || !(1..=48).contains(&name.len())
                || !(1..=48).contains(&value.len())
            {
                return Err(InvalidPrivacyReply);
            }
            if name == "readreceipts" {
                let count = |wanted: &str| {
                    row.attrs_iter()
                        .filter(|(key, _)| key.as_ref() == wanted)
                        .count()
                };
                if exact || row.content.is_some() || count("name") != 1 || count("value") != 1 {
                    return Err(InvalidPrivacyReply);
                }
                exact = true;
            }
        }
        if !exact {
            return Err(InvalidPrivacyReply);
        }
        let typed = self
            .0
            .parse_response(response)
            .map_err(|_| InvalidPrivacyReply)?;
        match typed.get_value(&PrivacyCategory::ReadReceipts) {
            Some(PrivacyValue::All) => Ok(ReadPrivacyValue::On),
            Some(PrivacyValue::None) => Ok(ReadPrivacyValue::Off),
            _ => Err(InvalidPrivacyReply),
        }
    }
}

pub(crate) async fn read(
    client: Arc<Client>,
    routes: Arc<Routes>,
    scope: Scope,
) -> Option<ReadPrivacyObservation> {
    fetch(&client, &routes, scope).await
}

async fn fetch(client: &Client, routes: &Routes, scope: Scope) -> Option<ReadPrivacyObservation> {
    if !connected(client, routes, scope) {
        return None;
    }
    // Same non-mutating IQ as Client::fetch_privacy_settings; the contextual
    // wrapper limits the projection and keeps normal authenticated routing.
    let value = tokio::time::timeout(
        Duration::from_secs(12),
        client.execute(OwnPrivacy(PrivacySettingsSpec::new())),
    )
    .await
    .ok()?
    .ok()?;
    if !connected(client, routes, scope) {
        return None;
    }
    ReadPrivacyObservation::new(value)
}

fn hold(routes: &Routes, scope: Scope) -> Scope {
    routes.digest(b"own-read-receipt-privacy-in-flight/v1", &[&scope])
}

pub(crate) fn edit_access(
    routes: &Routes,
    store: Option<&WorkerStore>,
    scope: Scope,
) -> ReadPrivacyAccess {
    match store.and_then(|store| store.read_privacy_pending(hold(routes, scope)).ok()) {
        Some(false) => ReadPrivacyAccess::Available,
        Some(true) => ReadPrivacyAccess::Pending,
        None => ReadPrivacyAccess::Unavailable,
    }
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    store: Arc<WorkerStore>,
    command: ReadPrivacyChange,
    reviewed: ReadPrivacyObservation,
) -> ReadPrivacyChangeOutcome {
    use ReadPrivacyChangeOutcome as Outcome;
    let scope = command.scope;
    let item = hold(&routes, scope);
    if !connected(&client, &routes, scope) {
        return Outcome::NotStarted;
    }
    if reviewed.remaining().is_none() || reviewed.value == command.value {
        return Outcome::Stale;
    }
    match edit_access(&routes, Some(&store), scope) {
        ReadPrivacyAccess::Available => (),
        ReadPrivacyAccess::Pending => return Outcome::Unknown,
        ReadPrivacyAccess::Unavailable => return Outcome::NotStarted,
    }
    // No server compare-and-set: reread only for this explicit confirmation.
    // Checking an old cached value would allow an unnoticed remote change.
    let Some(current) = fetch(&client, &routes, scope).await else {
        return Outcome::NotStarted;
    };
    if reviewed.remaining().is_none() || current.value != reviewed.value {
        return Outcome::Stale;
    }
    let Ok(fence) = store.reserve_read_privacy(scope, item, reviewed.value, command.value) else {
        return Outcome::NotStarted;
    };
    if !connected(&client, &routes, scope)
        || current.remaining().is_none()
        || reviewed.remaining().is_none()
    {
        let _ = fence.release();
        return Outcome::NotStarted;
    }
    let value = match command.value {
        ReadPrivacyValue::On => PrivacyValue::All,
        ReadPrivacyValue::Off => PrivacyValue::None,
    };
    // Use the normal typed setter, not a direct IQ, so the SDK keeps its
    // captured-connection guard and updates the local receipt gate only
    // on success. No other category can be selected here.
    if !matches!(
        tokio::time::timeout(
            Duration::from_secs(12),
            client.set_privacy_setting(PrivacyCategory::ReadReceipts, value),
        )
        .await,
        Ok(Ok(_))
    ) {
        return Outcome::Unknown;
    }
    // Neither the requested value nor even a successful SET is UI state.
    // The separate exact GET is the only source of the displayed result.
    let Some(observed) = fetch(&client, &routes, scope).await else {
        return Outcome::Unknown;
    };
    if observed.value != command.value
        || !connected(&client, &routes, scope)
        || fence.release().is_err()
    {
        return Outcome::Unknown;
    }
    Outcome::Observed(observed)
}
