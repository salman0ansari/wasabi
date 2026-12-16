//! One explicit, neutral inventory read of the already-held companion account.
//! The standard device-list IQ does not provide device names or last-active
//! time. Other devices are only counted, never exposed as routable targets.
use std::{collections::BTreeSet, fmt, sync::Arc, time::Duration};

use ring::rand::{SecureRandom, SystemRandom};
use whatsapp_rust::{
    Jid, Server,
    prelude::Client,
    request::InfoQuery,
    wacore::iq::{
        spec::IqSpec,
        usync::{CompleteDeviceListSpec, DeviceListSpec},
    },
    wacore_binary::{NodeContentRef, NodeRef, node::ValueRef},
};

use crate::{
    SelectedStore,
    group_details::{connected, string_attr},
    read_privacy::server,
    text::{Routes, direct},
    wire::{DeviceSnapshot, MAX_DEVICE_ENTRIES, Scope},
};

const RESPONSE_ATTRS: [&str; 6] = ["type", "from", "id", "to", "t", "xmlns"];

struct OwnDevices {
    spec: CompleteDeviceListSpec,
    own: Jid,
    current: Jid,
    sid: String,
}

#[derive(Debug)]
struct InvalidInventory;

impl fmt::Display for InvalidInventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unverified linked device inventory")
    }
}

impl std::error::Error for InvalidInventory {}

fn bounded_attrs(node: &NodeRef<'_>, allowed: &[&str]) -> bool {
    node.attrs_iter().take(allowed.len() + 1).count() <= allowed.len()
        && node.attrs_iter().all(|(key, value)| {
            allowed.contains(&key.as_ref())
                && match value {
                    ValueRef::String(text) => text.len() <= 128,
                    ValueRef::Jid(jid) => jid.user.len() <= 32,
                }
        })
        && allowed.iter().all(|name| {
            node.attrs_iter()
                .filter(|(key, _)| key.as_ref() == *name)
                .take(2)
                .count()
                <= 1
        })
}

fn exact_address(node: &NodeRef<'_>, key: &str, expected: &Jid) -> bool {
    match node.get_attr(key) {
        Some(ValueRef::Jid(jid)) => {
            jid.server == expected.server
                && jid.user.as_ref() == expected.user.as_str()
                && jid.agent == expected.agent
                && jid.device == expected.device
                && jid.integrator == expected.integrator
        }
        Some(ValueRef::String(raw)) => expected.display_eq(raw.as_ref()),
        None => false,
    }
}

fn optional_equal(node: &NodeRef<'_>, name: &str, expected: &str) -> bool {
    node.get_attr(name).is_none() || string_attr(node, name) == Some(expected)
}

fn ok_device_status(node: &NodeRef<'_>) -> bool {
    node.tag() == "result"
        && bounded_attrs(node, &[])
        && match node.children() {
            None => node.content.is_none(),
            Some([]) => true,
            Some([state]) => {
                state.tag() == "devices"
                    && bounded_attrs(state, &["refresh"])
                    && state.content.is_none()
            }
            _ => false,
        }
}

impl OwnDevices {
    fn new(current: Jid) -> Option<Self> {
        let own = direct(&current)?;
        let mut entropy = [0; 16];
        SystemRandom::new().fill(&mut entropy).ok()?;
        let sid = format!("{:032x}", u128::from_be_bytes(entropy));
        // The pinned normal unhinted DevicesV2 query is one account and one
        // final page. No device-hash/delta hint, catalogue sync or retry.
        let spec = DeviceListSpec::new(vec![own.clone()], sid.clone()).require_complete_response();
        Some(Self {
            spec,
            own,
            current,
            sid,
        })
    }

    fn checked_count(&self, response: &NodeRef<'_>) -> Option<u8> {
        if response.tag() != "iq"
            || !bounded_attrs(response, &RESPONSE_ATTRS)
            || string_attr(response, "type") != Some("result")
            || !server(response, "from")
            || !optional_equal(response, "xmlns", "usync")
            || (response.get_attr("to").is_some()
                && !exact_address(response, "to", &self.current)
                && !exact_address(response, "to", &self.own))
        {
            return None;
        }
        let [usync] = response.children()? else {
            return None;
        };
        if usync.tag() != "usync"
            || !bounded_attrs(usync, &["sid", "mode", "context", "index", "last"])
            || !optional_equal(usync, "sid", &self.sid)
            || !optional_equal(usync, "mode", "query")
            || !optional_equal(usync, "context", "message")
            || !optional_equal(usync, "index", "0")
            || !optional_equal(usync, "last", "true")
        {
            return None;
        }
        // The SDK documents a standalone result without paging attributes.
        // When present, continuation metadata still must match the one-shot
        // request. Never treat an omitted list or partial page as empty.
        let list = match usync.children()? {
            [list] => list,
            [result, list] if ok_device_status(result) => list,
            [list, result] if ok_device_status(result) => list,
            _ => return None,
        };
        if list.tag() != "list" || !bounded_attrs(list, &[]) {
            return None;
        }
        let [user] = list.children()? else {
            return None;
        };
        if user.tag() != "user"
            || !bounded_attrs(user, &["jid", "pn_jid"])
            || !exact_address(user, "jid", &self.own)
            || (user.get_attr("pn_jid").is_some() && !exact_address(user, "pn_jid", &self.own))
        {
            return None;
        }
        let [devices] = user.children()? else {
            return None;
        };
        if devices.tag() != "devices" || !bounded_attrs(devices, &[]) {
            return None;
        }
        let (list, key_indexes) = match devices.children()? {
            [list, keys] if list.tag() == "device-list" => (list, keys),
            [keys, list] if list.tag() == "device-list" => (list, keys),
            _ => return None,
        };
        if !bounded_attrs(list, &["hash"])
            || key_indexes.tag() != "key-index-list"
            || !bounded_attrs(key_indexes, &["ts", "expected_ts"])
            || !matches!(key_indexes.content.as_ref(), Some(NodeContentRef::Bytes(bytes))
                if (1..=4096).contains(&bytes.len()))
        {
            return None;
        }
        let rows = list.children()?;
        if !(2..=usize::from(MAX_DEVICE_ENTRIES)).contains(&rows.len())
            || rows.iter().any(|row| {
                row.tag() != "device"
                    || row.content.is_some()
                    || !bounded_attrs(row, &["id", "key-index", "is_hosted"])
            })
        {
            return None;
        }

        // Validate before allocating the provider's typed projection. The
        // complete spec rejects omitted devices/unsigned companion lists.
        // This is a server-reported snapshot, not a signature trust audit.
        let parsed = self.spec.parse_response(response).ok()?;
        let [reported] = parsed.device_lists.as_slice() else {
            return None;
        };
        if reported.user != self.own
            || !parsed.lid_mappings.is_empty()
            || reported.devices.len() != rows.len()
        {
            return None;
        }

        let mut seen = BTreeSet::new();
        for row in &reported.devices {
            if !seen.insert(row.device)
                || (row.device == 0 || row.device == self.current.device) && row.is_hosted
            {
                return None;
            }
        }
        if !seen.contains(&0) || !seen.contains(&self.current.device) {
            return None;
        }
        u8::try_from(rows.len().checked_sub(2)?).ok()
    }
}

impl IqSpec for OwnDevices {
    type Response = u8;
    type Error = InvalidInventory;

    fn build_iq(&self) -> InfoQuery<'static> {
        self.spec.build_iq()
    }

    fn uses_contextual_response(&self) -> bool {
        true
    }

    fn handles_iq_errors(&self) -> bool {
        // Errors are an unavailable observation, never an action or retry.
        true
    }

    fn parse_response_with_context(
        &self,
        response: &NodeRef<'_>,
        request: &NodeRef<'_>,
    ) -> Result<u8, InvalidInventory> {
        let id = string_attr(request, "id").ok_or(InvalidInventory)?;
        if !(1..=128).contains(&id.len())
            || request.tag() != "iq"
            || string_attr(request, "type") != Some("get")
            || !server(request, "to")
            || string_attr(request, "xmlns") != Some("usync")
            || !bounded_attrs(response, &RESPONSE_ATTRS)
            || string_attr(response, "id") != Some(id)
        {
            return Err(InvalidInventory);
        }
        self.parse_response(response)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<u8, InvalidInventory> {
        self.checked_count(response).ok_or(InvalidInventory)
    }
}

pub(crate) fn current(client: &Client, routes: &Routes, scope: Scope) -> Option<Jid> {
    if !connected(client, routes, scope) {
        return None;
    }
    let device = client.pn()?;
    (device.server == Server::Pn
        && device.agent == 0
        && device.integrator == 0
        && device.device != 0
        && direct(&device).is_some())
    .then_some(device)
}

async fn matches_store(store: &SelectedStore, device: &Jid) -> Option<()> {
    let saved = store.database.list_devices().await.ok()?;
    matches!(saved.as_slice(), [row] if row.id == store.id && row.linked
        && row.pn.as_ref().is_some_and(|pn| pn == device && pn.agent == device.agent))
    .then_some(())
}

pub(crate) async fn read(
    client: Arc<Client>,
    routes: Arc<Routes>,
    scope: Scope,
    device: Jid,
    store: SelectedStore,
) -> Option<DeviceSnapshot> {
    // Load only the same held protocol database's device summary. The
    // connection was allowed one authenticated dial and has no reconnect.
    let still_current = || current(&client, &routes, scope).as_ref() == Some(&device);
    let operation = async {
        matches_store(&store, &device).await?;
        if !still_current() {
            return None;
        }
        let count = client
            .execute(OwnDevices::new(device.clone())?)
            .await
            .ok()?;
        // Age starts at the response, before a possible delayed local check.
        let snapshot = DeviceSnapshot::observed(count)?;
        matches_store(&store, &device).await?;
        (still_current() && snapshot.remaining().is_some()).then_some(snapshot)
    };
    tokio::time::timeout(Duration::from_secs(12), operation)
        .await
        .ok()
        .flatten()
}
