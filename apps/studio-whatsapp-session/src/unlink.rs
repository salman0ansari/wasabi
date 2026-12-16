//! Exactly this authenticated companion. No arbitrary device target, local
//! key deletion, fallback remote request, or replay.
use std::{sync::Arc, time::Duration};

use ring::rand::{SecureRandom, SystemRandom};
use whatsapp_rust::{DeregistrationOutcome, Jid, prelude::Client};

use crate::{
    SelectedStore,
    protocol_store::WorkerStore,
    text::{Routes, direct},
    wire::{Scope, UnlinkOutcome},
};

pub(crate) struct Offer {
    pub(crate) ticket: Scope,
    device: Jid,
}

impl Offer {
    pub(crate) fn current(client: &Client) -> Option<Self> {
        let device = client.pn()?;
        if device.device == 0 || direct(&device).is_none() {
            return None;
        }
        let mut ticket = [0; 32];
        SystemRandom::new().fill(&mut ticket).ok()?;
        (ticket != [0; 32]).then_some(Self { ticket, device })
    }

    pub(crate) async fn request(
        self,
        client: &Arc<Client>,
        routes: &Routes,
        scope: Scope,
        store: &SelectedStore,
        held: &WorkerStore,
    ) -> UnlinkOutcome {
        let matches_client = || {
            client.is_logged_in()
                && client.is_socket_connected()
                && routes.account_scope(client) == Some(scope)
                && client.pn().as_ref() == Some(&self.device)
        };
        if !matches_client() {
            return UnlinkOutcome::NotStarted;
        }
        // The held protocol store must still identify precisely this device,
        // not merely the same account stripped of web-device bits.
        let Ok(Ok(saved)) =
            tokio::time::timeout(Duration::from_secs(2), store.database.list_devices()).await
        else {
            return UnlinkOutcome::NotStarted;
        };
        if !matches!(saved.as_slice(), [row] if row.id==store.id && row.linked
                && row.pn.as_ref()==Some(&self.device))
            || !matches_client()
        {
            return UnlinkOutcome::NotStarted;
        }
        let device = self.device.to_string();
        let proof = routes.digest(
            b"authenticated-companion-unlink/v1",
            &[&scope, device.as_bytes(), &store.id.to_be_bytes()],
        );
        if held.fence_unlink(proof).is_err() || !matches_client() {
            return UnlinkOutcome::NotStarted;
        }
        // logout takes the client's own PN/device from its authenticated
        // snapshot, sends a normal single remove-companion IQ and then shuts
        // the SDK down. Even a logout event is NOT itself proof of removal.
        match tokio::time::timeout(Duration::from_secs(18), client.logout()).await {
            Ok(report) => match report.deregistration {
                DeregistrationOutcome::Confirmed => {
                    if held.record_confirmed_unlink(proof).is_ok() {
                        UnlinkOutcome::Confirmed
                    } else {
                        UnlinkOutcome::ConfirmedNotRecorded
                    }
                }
                DeregistrationOutcome::NotAttempted(_) => UnlinkOutcome::NotStarted,
                _ => UnlinkOutcome::Unknown,
            },
            Err(_) => UnlinkOutcome::Unknown,
        }
    }
}
