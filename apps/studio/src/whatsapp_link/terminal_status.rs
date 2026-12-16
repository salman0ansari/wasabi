//! Actionable local copy for the companion's allowlisted terminal verdict.
//! A countdown merely informs and gates a new explicit Start; it never dials.
use std::time::Duration;

use eframe::egui::Ui;

use super::wire::LinkEnd;

pub(super) fn notice(end: LinkEnd) -> &'static str {
    match end {
        LinkEnd::DeviceRemoved => "WhatsApp reported that this linked device was removed.",
        LinkEnd::SessionReplaced => "Another session replaced this connection.",
        LinkEnd::AuthenticationRefused => "WhatsApp refused this connection’s authentication.",
        LinkEnd::AccountLocked => "WhatsApp reported that the account or device was locked.",
        LinkEnd::ClientOutdated => "WhatsApp refused this client version.",
        LinkEnd::ServiceUnavailable => "WhatsApp reported a temporary service problem.",
        LinkEnd::ConnectionInterrupted => "The connection was interrupted.",
        LinkEnd::StreamClosed => "The connection closed.",
        LinkEnd::IdentityUnverified => {
            "Wasabi couldn’t verify the account identity for this connection."
        }
        LinkEnd::RateLimited => "WhatsApp rate-limited this connection.",
        LinkEnd::TemporaryRestriction(_) => "WhatsApp reported a temporary restriction.",
    }
}

pub(super) fn caption(end: LinkEnd) -> (&'static str, &'static str) {
    match end {
        LinkEnd::DeviceRemoved => (
            "Link removed",
            "WhatsApp reported this linked device removed",
        ),
        LinkEnd::SessionReplaced => (
            "Replaced",
            "Another session replaced this WhatsApp connection",
        ),
        LinkEnd::ClientOutdated => ("Update needed", "WhatsApp refused this client version"),
        LinkEnd::RateLimited | LinkEnd::TemporaryRestriction(_) => {
            ("Limit reported", "WhatsApp limited the last connection")
        }
        LinkEnd::ServiceUnavailable => ("Offline", "WhatsApp reported a service problem"),
        LinkEnd::ConnectionInterrupted => ("Offline", "WhatsApp connection interrupted"),
        LinkEnd::StreamClosed => ("Offline", "WhatsApp connection closed"),
        _ => ("Review", notice(end)),
    }
}

pub(super) fn details(ui: &mut Ui, end: LinkEnd) {
    match end {
        LinkEnd::DeviceRemoved | LinkEnd::AuthenticationRefused | LinkEnd::AccountLocked => {
            ui.label("Check WhatsApp and Linked Devices on your phone before trying again. Wasabi hasn’t started a new link.");
        }
        LinkEnd::SessionReplaced => {
            ui.label("Check which session you want to use before reconnecting.");
        }
        LinkEnd::ClientOutdated => {
            ui.label("Update Wasabi and its companion together before trying again.");
        }
        LinkEnd::ServiceUnavailable => {
            ui.label("Try connecting again manually when WhatsApp is available.");
        }
        LinkEnd::ConnectionInterrupted | LinkEnd::StreamClosed => {
            ui.label("Check your connection and try again when you’re ready. A closed connection doesn’t confirm unlink.");
        }
        LinkEnd::IdentityUnverified => {
            ui.label("Check the account and its linked devices on your phone before trying again.");
        }
        LinkEnd::RateLimited | LinkEnd::TemporaryRestriction(None) => {
            ui.label("No verified wait time is available. Check WhatsApp on your phone or wait before trying again.");
        }
        LinkEnd::TemporaryRestriction(Some(wait)) => match wait.remaining() {
            Some(left) if !left.is_zero() => {
                let seconds = left.as_nanos().div_ceil(1_000_000_000);
                let hours = seconds / 3600;
                let minutes = seconds / 60 % 60;
                let seconds = seconds % 60;
                ui.label(format!(
                    "Reported wait remaining: {hours:02}:{minutes:02}:{seconds:02}."
                ));
                ui.weak("You can try connecting manually after the wait. This isn’t a promise that access will be restored.");
                ui.ctx()
                    .request_repaint_after(left.min(Duration::from_secs(1)));
            }
            Some(_) => {
                ui.label("The reported wait elapsed. Check WhatsApp on your phone; access hasn’t been verified.");
            }
            None => {
                ui.label("Wasabi can’t verify the remaining wait. Check WhatsApp on your phone before trying again.");
            }
        },
    }
    ui.weak("Saved chats and drafts stay here. Wasabi won’t reconnect by itself.");
}
