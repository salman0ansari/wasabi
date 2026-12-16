//! An explicitly requested older page. Growing a reading window never
//! changes the cached latest page, inbox previews, or composer draft.

use super::{Chat, ContextView, DurableText, Model, Row, Ticket, TimelineRead};

const PAGE: usize = 50;
const MAX_WINDOW: usize = 300;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Boundary {
    pub chat: u64,
    oldest: u64,
    // Outer Some means a reading window is already open. Inner Some carries
    // the stable ID of an exact-message context rather than an earlier page.
    view: Option<Option<u64>>,
}

pub(super) struct EarlierRead {
    pub boundary: Boundary,
    limit: usize,
    ticket: Ticket<Vec<Row>>,
}

#[derive(Default)]
pub(super) struct EarlierState {
    reached: Option<Boundary>,
    restore_viewport: Option<u64>,
}

impl DurableText {
    fn boundary(&self, latest: &Chat) -> Option<(Boundary, usize)> {
        let (current, view) = self
            .context_chat(latest.id)
            .map_or((latest, None), |(chat, anchor)| (chat, Some(anchor)));
        Some((
            Boundary {
                chat: latest.id,
                oldest: current.messages.first()?.id,
                view,
            },
            current.messages.len(),
        ))
    }

    pub(crate) fn earlier_control(&self, latest: &Chat) -> Option<Result<(), &'static str>> {
        if self.linked_date_open(latest.id) {
            return None; // Keep this explicit day jump's read-only window bounded.
        }
        let (boundary, count) = self.boundary(latest)?;
        Some(if self.navigation.earlier.reached == Some(boundary) {
            Err("No earlier messages")
        } else if count >= MAX_WINDOW {
            Err("300 messages loaded. Search for earlier messages.")
        } else {
            Ok(())
        })
    }

    pub(crate) fn load_earlier(&mut self, latest: &Chat) {
        if self.history_pending(latest.id) || !matches!(self.earlier_control(latest), Some(Ok(())))
        {
            return;
        }
        let Some((boundary, count)) = self.boundary(latest) else {
            return;
        };
        let limit = PAGE.min(MAX_WINDOW - count);
        self.navigation.error = None;
        match self
            .app
            .page(latest.id as i64, Some(boundary.oldest as i64), limit)
        {
            Ok(ticket) => {
                self.navigation.pending = Some(TimelineRead::Earlier(EarlierRead {
                    boundary,
                    limit,
                    ticket,
                }));
            }
            Err(_) => {
                self.navigation.error =
                    Some((latest.id, "Couldn't request earlier messages. Try again."))
            }
        }
    }

    pub(crate) fn take_viewport_restore(&mut self) -> Option<u64> {
        self.navigation.earlier.restore_viewport.take()
    }

    pub(super) fn poll_earlier(&mut self, model: &Model) -> bool {
        let Some(TimelineRead::Earlier(read)) = &self.navigation.pending else {
            return false;
        };
        let Some(result) = read.ticket.poll() else {
            return true;
        };
        let (boundary, limit) = (read.boundary, read.limit);
        self.navigation.pending = None;
        let latest = model.selected();
        let Some((_, current_count)) = self
            .boundary(latest)
            .filter(|(current, _)| *current == boundary)
        else {
            self.navigation.error = Some((
                boundary.chat,
                "History changed. Load earlier messages again.",
            ));
            return false;
        };
        let rows = match result {
            Ok(rows) => rows,
            Err(_) => {
                self.navigation.error =
                    Some((boundary.chat, "Couldn't load earlier messages. Try again."));
                return false;
            }
        };
        if rows.is_empty() {
            self.navigation.earlier.reached = Some(boundary);
            return false;
        }
        if current_count + rows.len() > MAX_WINDOW
            || rows.iter().any(|row| {
                row.id <= 0
                    || row.id as u64 >= boundary.oldest
                    || row.conversation as u64 != boundary.chat
            })
            || !rows.windows(2).all(|pair| pair[0].id > pair[1].id)
        {
            self.navigation.error = Some((
                boundary.chat,
                "The earlier page didn't match the current reading window.",
            ));
            return false;
        }
        let count = rows.len();
        let mut window = self.navigation.view.take().unwrap_or_else(|| {
            let chat = Chat {
                id: latest.id,
                name: latest.name.clone(),
                initials: latest.initials.clone(),
                about: latest.about.clone(),
                unread: latest.unread,
                group: latest.group,
                pinned: latest.pinned,
                muted: latest.muted,
                messages: latest.messages.clone(),
                draft: String::new(),
                reply_to: None,
            };
            let phases = chat
                .messages
                .iter()
                .filter_map(|row| {
                    self.phases
                        .get(&row.id)
                        .copied()
                        .map(|delivery| (row.id, delivery))
                })
                .collect();
            let images = chat
                .messages
                .iter()
                .filter(|row| self.image_rows.contains(&row.id))
                .map(|row| row.id)
                .collect();
            ContextView {
                chat,
                anchor: None,
                linked_find_highlight: None,
                linked_date: false,
                checkpoint_on_latest: true,
                phases,
                images,
            }
        });
        let mut messages = Vec::with_capacity(count + window.chat.messages.len());
        for row in rows.into_iter().rev() {
            window.phases.insert(row.id as u64, row.delivery);
            if row.image.is_some() {
                window.images.insert(row.id as u64);
            }
            messages.push(super::super::project_row(row));
        }
        // The strict descending order and exclusive bound above make ID
        // equality impossible at the join; the existing page is preserved.
        messages.append(&mut window.chat.messages);
        window.chat.messages = messages;
        if count < limit {
            self.navigation.earlier.reached = Some(Boundary {
                chat: boundary.chat,
                oldest: window.chat.messages[0].id,
                view: Some(window.anchor),
            });
        }
        self.navigation.earlier.restore_viewport = Some(boundary.chat);
        self.navigation.view = Some(window);
        false
    }
}
