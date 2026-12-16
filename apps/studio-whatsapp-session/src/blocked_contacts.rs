//! Explicit own-account blocklist GET with bounded private projection.
//! Does not use the SDK startup cache or return a routable contact.
use std::{collections::BTreeSet, fmt, sync::Arc, time::Duration};

use whatsapp_rust::{
    Jid, Server,
    prelude::Client,
    request::InfoQuery,
    wacore::iq::{
        blocklist::{BlocklistEntry, GetBlocklistConditionalSpec, GetBlocklistOutcome},
        spec::IqSpec,
    },
    wacore_binary::NodeRef,
};

use crate::{
    group_details::{address_bounded, connected, string_attr},
    read_privacy::server,
    relations::local,
    text::{Routes, direct},
    wire::{BlockedContactsOutcome, BlockedContactsView, MAX_BLOCKED_CONTACTS, Scope, boot_ns},
};

struct BoundedList(GetBlocklistConditionalSpec);

enum ReadList {
    TooLarge,
    Items(Vec<BlocklistEntry>),
}

#[derive(Debug)]
struct InvalidList;

impl fmt::Display for InvalidList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unverified account blocklist")
    }
}

impl std::error::Error for InvalidList {}

impl IqSpec for BoundedList {
    type Response = ReadList;
    type Error = InvalidList;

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
        let id = string_attr(request, "id").ok_or(InvalidList)?;
        if !(1..=128).contains(&id.len())
            || request.tag() != "iq"
            || string_attr(request, "type") != Some("get")
            || !server(request, "to")
            || string_attr(response, "id") != Some(id)
        {
            return Err(InvalidList);
        }
        self.parse_response(response)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        if response.tag() != "iq"
            || string_attr(response, "type") != Some("result")
            || !server(response, "from")
        {
            return Err(InvalidList);
        }
        let children = response.children().ok_or(InvalidList)?;
        let rows = match children {
            [list] if list.tag() == "list" => {
                if list.content.is_some() && list.children().is_none() {
                    return Err(InvalidList);
                }
                list.children().unwrap_or_default()
            }
            direct if !direct.is_empty() => direct,
            _ => return Err(InvalidList), // A bare result is not an empty list.
        };
        // The SDK already decoded the standard IQ envelope. Bound additional
        // typed-list allocation and local mapping before using its item parser.
        if rows.len() > MAX_BLOCKED_CONTACTS {
            return Ok(ReadList::TooLarge);
        }
        if rows.iter().any(|item| {
            item.tag() != "item"
                || item.content.is_some()
                || item.attrs_iter().take(9).count() > 8
                || item
                    .attrs_iter()
                    .filter(|(key, _)| key.as_ref() == "jid")
                    .count()
                    != 1
                || !item.get_attr("jid").is_some_and(address_bounded)
        }) {
            return Err(InvalidList);
        }
        match self.0.parse_response(response).map_err(|_| InvalidList)? {
            GetBlocklistOutcome::Mismatch(list) if list.entries.len() == rows.len() => {
                Ok(ReadList::Items(list.entries))
            }
            _ => Err(InvalidList),
        }
    }
}

async fn exact_phone(client: &Client, listed: &Jid) -> Option<Jid> {
    if direct(listed).as_ref() != Some(listed) || local(client, listed) {
        return None;
    }
    match listed.server {
        Server::Pn => Some(listed.clone()),
        Server::Lid => {
            // The app's saved contact catalogue uses bare PN JIDs. Require
            // reciprocal local SDK evidence; never resolve an unknown online.
            let forward = client.get_lid_pn_entry(listed).await.ok()??;
            let lid = Jid::lid(forward.lid.as_ref());
            let phone = Jid::pn(forward.phone_number.as_ref());
            if &lid != listed || direct(&phone).as_ref() != Some(&phone) || local(client, &phone) {
                return None;
            }
            let reverse = client.get_lid_pn_entry(&phone).await.ok()??;
            (forward.lid == reverse.lid && forward.phone_number == reverse.phone_number)
                .then_some(phone)
        }
        _ => None,
    }
}

pub(crate) async fn read(
    client: Arc<Client>,
    routes: Arc<Routes>,
    scope: Scope,
) -> BlockedContactsOutcome {
    use BlockedContactsOutcome as Outcome;
    let check = async {
        if !connected(&client, &routes, scope) {
            return None;
        }
        let reply = client
            .execute(BoundedList(GetBlocklistConditionalSpec::unconditional()))
            .await
            .ok()?;
        let received_ns = boot_ns()?;
        if !connected(&client, &routes, scope) {
            return None;
        }
        let ReadList::Items(rows) = reply else {
            return Some(Outcome::TooLarge);
        };
        let mut peers = BTreeSet::new();
        let mut unnamed = false;
        for row in rows {
            if let Some(pn) = exact_phone(&client, &row.jid).await {
                peers.insert(routes.peer(&scope, &pn.to_string()));
            } else {
                unnamed = true;
            }
        }
        if !connected(&client, &routes, scope) {
            return None;
        }
        BlockedContactsView::observed(peers.into_iter().collect(), unnamed, received_ns)
            .map(Outcome::Observed)
    };
    tokio::time::timeout(Duration::from_secs(12), check)
        .await
        .ok()
        .flatten()
        .unwrap_or(Outcome::Unavailable)
}
