//! Ephemeral result view. Only already-saved names can be displayed.
use std::time::Duration;

use eframe::egui;
use wasabi_backend::{application::Ticket, whatsapp_text::group_details::KnownRoster};

use super::super::wire::{MAX_JOIN_REQUESTS, join_requests_remaining};

pub(super) struct Names {
    until_ns: u64,
    len: usize,
    ticket: Ticket<KnownRoster>,
}

impl Names {
    pub(super) fn new(until_ns: u64, len: usize, ticket: Ticket<KnownRoster>) -> Self {
        Self {
            until_ns,
            len,
            ticket,
        }
    }

    pub(super) fn poll(&self) -> Option<ResultView> {
        if join_requests_remaining(self.until_ns).is_none() {
            return Some(ResultView::Expired);
        }
        Some(match self.ticket.poll()? {
            Ok(names) if names.len() == self.len => ResultView::snapshot(
                self.until_ns,
                names
                    .into_iter()
                    .map(|row| row.map(|saved| saved.label))
                    .collect(),
            ),
            _ => ResultView::Unavailable,
        })
    }
}

pub(super) enum ResultView {
    Snapshot {
        until_ns: u64,
        labels: Vec<Option<String>>,
    },
    TooMany,
    Unavailable,
    Expired,
}

impl ResultView {
    pub(super) fn snapshot(until_ns: u64, labels: Vec<Option<String>>) -> Self {
        if labels.len() <= MAX_JOIN_REQUESTS && join_requests_remaining(until_ns).is_some() {
            Self::Snapshot { until_ns, labels }
        } else {
            Self::Expired
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        if matches!(self, Self::Snapshot { until_ns, .. } if join_requests_remaining(*until_ns).is_none())
        {
            *self = Self::Expired;
        }
        ui.strong("Pending join requests");
        match self {
            Self::Snapshot { until_ns, labels } => {
                // Recheck just before painting; a stale result never redraws.
                let Some(remaining) = join_requests_remaining(*until_ns) else {
                    *self = Self::Expired;
                    return;
                };
                ui.ctx()
                    .request_repaint_after(Duration::from_nanos(remaining));
                ui.weak(
                    "Last loaded from WhatsApp. Names appear only for contacts already saved here.",
                );
                if labels.is_empty() {
                    ui.label("WhatsApp returned no pending requests.");
                    return;
                }
                ui.label(format!("{} pending requests returned", labels.len()));
                egui::ScrollArea::vertical()
                    .id_salt("linked-pending-join-requests")
                    .max_height(230.0)
                    .show(ui, |ui| {
                        for (index, label) in labels.iter().enumerate() {
                            let name = label.as_deref().unwrap_or("Name unavailable");
                            ui.add(
                                egui::Label::new(format!("{}. {}", index + 1, name))
                                    .selectable(false),
                            );
                        }
                    });
            }
            Self::TooMany => {
                ui.label(format!("WhatsApp returned more than {MAX_JOIN_REQUESTS} requests. No partial list is shown."));
            }
            Self::Unavailable => {
                ui.label("Couldn’t verify the group, your current admin access, or its pending requests.");
            }
            Self::Expired => {
                ui.label("This snapshot expired. Return to group info to load it again.");
            }
        }
    }
}
