//! One saved directory contact only. No free-form address or network lookup.
use std::collections::BTreeMap;

use eframe::egui::{self, Id, Ui};
use wasabi_backend::whatsapp_text::{contacts::LinkedDirectory, group_details::SavedMember};

use super::super::{star_action::fresh_activation, wire::RosterMember};

pub(super) struct Picker {
    filter: String,
    candidates: Vec<SavedMember>,
    ambiguous: bool,
}

impl Picker {
    pub(super) fn new(directory: LinkedDirectory, roster: &[RosterMember]) -> Option<Self> {
        if directory.contacts_incomplete {
            return None;
        }
        let mut unique = BTreeMap::new();
        for row in directory.rows {
            if let (Some(choice), Some(ending)) = (row.group_member, row.phone_ending)
                && ending.len() == 4
                && ending.bytes().all(|b| b.is_ascii_digit())
            {
                let key = (row.caption.to_lowercase(), ending.clone());
                unique
                    .entry(key)
                    .and_modify(|prior| *prior = None)
                    .or_insert_with(|| {
                        Some(SavedMember {
                            choice,
                            label: row.caption,
                            ending,
                        })
                    });
            }
        }
        let ambiguous = unique.values().any(Option::is_none);
        let candidates = unique
            .into_values()
            .flatten()
            .filter(|saved| {
                !roster
                    .iter()
                    .filter_map(|row| row.directory_peer)
                    .any(|peer| saved.choice.matches_directory_peer(peer))
            })
            .collect();
        Some(Self {
            filter: String::new(),
            candidates,
            ambiguous,
        })
    }

    pub(super) fn member(&self, index: usize) -> Option<&SavedMember> {
        self.candidates.get(index)
    }

    pub(super) fn show(&mut self, ui: &mut Ui, id: Id, armed: bool) -> Option<usize> {
        ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .id(id)
                .char_limit(80)
                .desired_width(435.0)
                .hint_text("Filter saved contacts"),
        );
        if self.ambiguous {
            ui.weak("Contacts with the same name and phone ending aren’t selectable.");
        }
        let query = self.filter.trim().to_lowercase();
        let listed: Vec<_> = self
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, member)| {
                query.is_empty()
                    || member.label.to_lowercase().contains(&query)
                    || member.ending.contains(&query)
            })
            .collect();
        if listed.is_empty() {
            ui.weak("No matching saved contacts outside this roster.");
        }
        let mut pick = None;
        egui::ScrollArea::vertical()
            .id_salt("linked-add-member-rows")
            .max_height(235.0)
            .show_rows(ui, 24.0, listed.len(), |ui, range| {
                for (index, member) in &listed[range] {
                    ui.push_id(index, |ui| {
                        ui.horizontal(|ui| {
                            // Reserve the disambiguating ending before the
                            // truncated label, even for very long names.
                            ui.weak(format!("Ends in {}", member.ending));
                            let button =
                                ui.add_enabled(armed, egui::Button::new(&member.label).truncate());
                            if fresh_activation(ui.ctx(), &button) && pick.is_none() {
                                pick = Some(*index);
                            }
                        })
                    });
                }
            });
        pick
    }
}
