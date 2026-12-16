//! A passive removal witness for one exact held companion. It is never
//! constructed from a generic logout, notification, QR fallback or EOF.
use std::time::Duration;

use whatsapp_rust::{Jid, RunCompletionReason, Server, bot::BotRunOutcome, prelude::Client};

use crate::{
    SelectedStore, link_end,
    protocol_store::WorkerStore,
    text::{Routes, direct},
    wire::Scope,
};

pub(crate) struct TerminalRemoval(());

impl TerminalRemoval {
    pub(crate) fn observed(result: Option<&BotRunOutcome>) -> Option<Self> {
        let Some(BotRunOutcome::Completed(RunCompletionReason::AutoReconnectDisabled {
            protocol_error: Some(reason),
            ..
        })) = result
        else {
            return None;
        };
        link_end::is_device_removal(reason).then_some(Self(()))
    }
}

pub(crate) struct Witness {
    slot: i32,
    device: Jid,
    account: Scope,
}

fn ordinary_login(jid: &Jid) -> bool {
    jid.server == Server::Pn
        && jid.device != 0
        && jid.agent == 0
        && jid.integrator == 0
        && direct(jid).is_some()
        && !jid.user.as_str().starts_with('0')
        && jid.user.as_str().parse::<u64>().is_ok()
}

impl Witness {
    pub(crate) fn capture(client: &Client, routes: &Routes, slot: i32, saved: Jid) -> Option<Self> {
        // On reconnect this is captured before the single admitted dial.
        // On a fresh pairing it is captured only after the durable Linked
        // check. The pinned Noise login sends this saved PN and device slot.
        let witness = Self {
            slot,
            device: saved,
            account: routes.account_scope(client)?,
        };
        (slot > 0 && ordinary_login(&witness.device) && witness.current(client, routes))
            .then_some(witness)
    }

    fn exact(&self, device: &Jid) -> bool {
        ordinary_login(device) && device == &self.device
    }

    fn current(&self, client: &Client, routes: &Routes) -> bool {
        client
            .pn()
            .as_ref()
            .is_some_and(|device| self.exact(device))
            && routes.account_scope(client) == Some(self.account)
    }

    pub(crate) async fn record(
        self,
        _removal: TerminalRemoval,
        client: &Client,
        routes: &Routes,
        store: &SelectedStore,
        held: &WorkerStore,
    ) {
        if store.id != self.slot || held.verify_cwd().is_err() || !self.current(client, routes) {
            return;
        }
        let Ok(Ok(saved)) =
            tokio::time::timeout(Duration::from_secs(2), store.database.list_devices()).await
        else {
            return;
        };
        if !matches!(saved.as_slice(), [row] if row.id == self.slot && row.linked
            && row.pn.as_ref().is_some_and(|pn| self.exact(pn)))
            || !self.current(client, routes)
        {
            return;
        }
        let device = self.device.to_string();
        let commitment = routes.digest(
            b"authenticated-companion-device-removal/v1",
            &[&self.account, device.as_bytes(), &self.slot.to_be_bytes()],
        );
        // No rename of the store and no SDK request. Studio independently
        // verifies the presence of a completed matching receipt before it
        // offers a separately confirmed local archive.
        let _ = held.record_observed_removal(commitment);
    }
}
