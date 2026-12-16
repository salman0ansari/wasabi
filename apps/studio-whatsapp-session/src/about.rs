//! Own-account About only. The documented current SDK operation checks
//! MEX SUCCESS; the legacy status IQ does not update the modern phone About.
use std::{sync::Arc, time::Duration};
use whatsapp_rust::{TextStatusExpiry, prelude::Client};

use crate::{
    group_details::connected,
    protocol_store::WorkerStore,
    text::Routes,
    wire::{AboutAction, AboutCommand, AboutOutcome},
};

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    store: Arc<WorkerStore>,
    command: AboutCommand,
) -> AboutOutcome {
    use AboutOutcome::{Acknowledged, NotStarted, Unknown};
    let scope = command.scope;
    let live = || connected(&client, &routes, scope);
    if !command.valid() || !live() {
        return NotStarted;
    }
    let item = routes.digest(b"own-about-in-flight/v1", &[&scope]);
    match store.about_pending(item) {
        Ok(false) => (),
        Ok(true) => return Unknown,
        Err(_) => return NotStarted,
    }
    let Ok(fence) = store.reserve_about(scope, item, matches!(&command.action, AboutAction::Clear))
    else {
        return NotStarted;
    };
    if !live() {
        let _ = fence.release();
        return NotStarted;
    }
    let operation = async {
        let profile = client.profile();
        match command.action {
            AboutAction::Set(text) => {
                profile
                    .set_text_status(&text, None, TextStatusExpiry::Never)
                    .await
            }
            AboutAction::Clear => profile.clear_text_status().await,
        }
    };
    match tokio::time::timeout(Duration::from_secs(25), operation).await {
        Ok(Ok(())) if live() => {
            let _ = fence.release();
            Acknowledged
        }
        _ => Unknown, // No repeat or inverted update; the hold is body-free.
    }
}
