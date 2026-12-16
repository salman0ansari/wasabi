//! Linked star app-state writes. Nothing here sends a chat message or
//! projects a star without the separate authenticated observation.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::sync::watch;
use whatsapp_rust::{MessageRef, prelude::Client};

use crate::{
    group_details::{connected, fresh_metadata},
    protocol_store::WorkerStore,
    relations::local,
    text::{Routes, direct, group_can_post},
    wire::{
        Mutation, MutationAction, OwnGroupStar, Scope, SettingOutcome, StarChange, StarCommand,
        StarTarget,
    },
};

const MAX_LOCAL_VETOES: usize = 512;
type Target = (Scope, Scope, Scope);

#[derive(Default)]
struct Mark {
    newest: Option<(i64, bool)>,
    removed: bool,
}

#[derive(Default)]
struct Book {
    seen: BTreeMap<Target, Mark>,
    closed: bool,
}

// Synchronous veto before the lossy handoff to Studio. Only the durable
// actor's exact reviewed observation can authorize a transition or clear a
// hold; this mailbox can only invalidate a review.
#[derive(Default)]
pub(crate) struct Observations(Mutex<Book>);

impl Observations {
    fn update(&self, target: Target, edit: impl FnOnce(&mut Mark)) {
        if let Ok(mut book) = self.0.lock()
            && !book.closed
        {
            if book.seen.len() >= MAX_LOCAL_VETOES && !book.seen.contains_key(&target) {
                book.closed = true;
                book.seen.clear();
            } else {
                edit(book.seen.entry(target).or_default());
            }
        }
    }

    pub(crate) fn observe(&self, account: Scope, change: StarChange) {
        if change.group_own {
            self.update((account, change.peer, change.target.key), |mark| {
                if mark.newest.is_none_or(|(at, value)| {
                    change.version_ms > at || (change.version_ms == at && value && !change.starred)
                }) {
                    mark.newest = Some((change.version_ms, change.starred));
                }
            });
        }
    }

    pub(crate) fn lifecycle(&self, account: Scope, event: &Mutation) {
        if event.group && event.own && matches!(&event.action, MutationAction::Revoke) {
            self.update((account, event.peer, event.target), |mark| {
                mark.removed = true
            });
        }
    }

    pub(crate) fn pause(&self) {
        if let Ok(mut book) = self.0.lock() {
            book.closed = true;
            book.seen.clear();
        }
    }

    fn permits(&self, target: Target, previous: Option<(i64, bool)>) -> bool {
        self.0.lock().is_ok_and(|book| {
            !book.closed
                && book.seen.get(&target).is_none_or(|mark| {
                    !mark.removed
                        && mark.newest.is_none_or(|seen| {
                            previous.is_some_and(|reviewed| reviewed.0 > seen.0 || reviewed == seen)
                        })
                })
        })
    }
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    account: Scope,
    command: StarCommand,
    store: Option<Arc<WorkerStore>>,
    gap: watch::Receiver<bool>,
) -> SettingOutcome {
    let StarCommand {
        peer,
        route,
        proof,
        starred,
        ..
    } = command;
    match proof {
        StarTarget::ReceivedDirect(mut proof) => {
            let Some(chat) = routes.open_chat_route(&account, &peer, false, route) else {
                return SettingOutcome::NotStarted;
            };
            if !connected(&client, &routes, account) || local(&client, &chat) {
                return SettingOutcome::NotStarted;
            }
            let Some(id) = routes.open_direct_message_id(&account, &peer, &chat, &mut proof) else {
                return SettingOutcome::NotStarted;
            };
            // The original direct proof and wire semantics are unchanged.
            drop(proof);
            let Ok(target) = MessageRef::new(&chat, id, Some(&chat), false) else {
                return SettingOutcome::NotStarted;
            };
            write(&client, &target, starred).await
        }
        StarTarget::OwnGroup(proof) => {
            let Some(store) = store else {
                return SettingOutcome::NotStarted;
            };
            let context = GroupContext {
                client: &client,
                routes: &routes,
                account,
                store: &store,
                gap: &gap,
            };
            context.submit(peer, route, proof, starred).await
        }
    }
}

fn group_item(routes: &Routes, account: Scope, peer: Scope, key: Scope) -> Scope {
    routes.digest(
        b"own-group-message-star-in-flight/v1",
        &[&account, &peer, &key],
    )
}

pub(crate) fn committed(store: &WorkerStore, routes: &Routes, account: Scope, change: StarChange) {
    let seen = Some((change.version_ms, change.starred));
    if change.group_own
        && routes
            .group_stars
            .permits((account, change.peer, change.target.key), seen)
    {
        let item = group_item(routes, account, change.peer, change.target.key);
        // This just clears a matched local hold, never starts an action.
        let _ = store.group_own_star_pending(account, item, seen);
    }
}

struct GroupContext<'a> {
    client: &'a Client,
    routes: &'a Routes,
    account: Scope,
    store: &'a WorkerStore,
    gap: &'a watch::Receiver<bool>,
}

impl GroupContext<'_> {
    async fn submit(
        &self,
        peer: Scope,
        sealed_route: Vec<u8>,
        proof: OwnGroupStar,
        starred: bool,
    ) -> SettingOutcome {
        use SettingOutcome::{AwaitObservation, NotStarted, Unknown};
        let account = self.account;
        let OwnGroupStar {
            key,
            capsule,
            previous,
            destination,
        } = proof;
        let target_key = (account, peer, key);
        let active = || {
            !*self.gap.borrow()
                && connected(self.client, self.routes, account)
                && matches!(self.store.group_leave_attempted(peer), Ok(false))
        };
        let current = || active() && self.routes.group_stars.permits(target_key, previous);
        if !current() {
            return NotStarted;
        }
        let Some(chat) = self
            .routes
            .open_chat_route(&account, &peer, true, sealed_route)
        else {
            return NotStarted;
        };
        let Some(id) = self
            .routes
            .open_own_id(&account, &peer, &key, true, capsule)
        else {
            return NotStarted;
        };
        let Ok(target) = MessageRef::new(&chat, id, None, true) else {
            return NotStarted;
        };
        let item = group_item(self.routes, account, peer, key);
        match self.store.group_own_star_pending(account, item, previous) {
            Ok(false) => (),
            Ok(true) | Err(_) => return Unknown,
        }

        // An explicit operation only. Do not query an inferred alias, trust
        // previous posting authority, or use the SDK send path.
        let Some(stamp) = self.routes.group_echo.observation_stamp() else {
            return NotStarted;
        };
        let Some((metadata, mine)) = fresh_metadata(self.client, self.routes, account, &chat).await
        else {
            return NotStarted;
        };
        let still_reviewed =
            || current() && self.routes.group_echo.observation_stamp() == Some(stamp);
        if !group_can_post(
            &metadata,
            &chat,
            destination.observed_subject.as_deref(),
            true,
        ) || metadata
            .participants
            .get(mine)
            .is_none_or(|member| direct(&member.jid).as_ref() != Some(&member.jid))
            || !still_reviewed()
        {
            return NotStarted;
        }
        let Some(now) = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|time| i64::try_from(time.as_millis()).ok())
            .filter(|now| *now > 0)
        else {
            return NotStarted;
        };
        if previous.is_some_and(|(version, _)| version >= now) {
            return NotStarted;
        }
        let Ok(fence) = self
            .store
            .reserve_group_own_star(account, item, now, starred)
        else {
            return Unknown;
        };
        if !still_reviewed() {
            let _ = fence.release();
            return NotStarted;
        }

        // The normal pinned API gets the exact original typed key, not text,
        // a reconstructed participant, or a new message. Never replay on
        // timeout, restart, missing update, or an SDK result.
        if matches!(write(self.client, &target, starred).await, AwaitObservation) && active() {
            AwaitObservation
        } else {
            Unknown
        }
    }
}

async fn write(client: &Client, target: &MessageRef<'_>, starred: bool) -> SettingOutcome {
    let write = async {
        let actions = client.chat_actions();
        if starred {
            actions.star_message(target).await
        } else {
            actions.unstar_message(target).await
        }
    };
    match tokio::time::timeout(Duration::from_secs(90), write).await {
        Ok(Ok(())) => SettingOutcome::AwaitObservation,
        _ => SettingOutcome::Unknown,
    }
}
