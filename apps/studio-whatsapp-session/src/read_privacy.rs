//! Explicit own-account observation only. The ordinary privacy GET
//! returns all categories; expose just readreceipts and never publish the
//! reply to the SDK's local receipt gate, other settings or Studio storage.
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
    text::Routes,
    wire::{ReadPrivacyObservation, ReadPrivacyValue, Scope},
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

fn server(node: &NodeRef<'_>, name: &str) -> bool {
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
    if !connected(&client, &routes, scope) {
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
    if !connected(&client, &routes, scope) {
        return None;
    }
    ReadPrivacyObservation::new(value)
}
