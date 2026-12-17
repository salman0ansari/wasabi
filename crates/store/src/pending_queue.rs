//! Read a bounded window of the genuine local Queued state and reuse the
//! exact durable queued-only cancellation. No provider or timeline query.

use rusqlite::{Connection, params};
use wasabi_application::{
    local_workspace::pending_queue::{
        PAGE_SIZE, PendingQueueStore, QueueCancel, QueuePosition, QueueRead, StoredQueuedItem,
        StoredQueuedPage,
    },
    outbox::{OutboxError, OutboxStore, Result},
    saved_inbox::SavedInboxError,
};
use wasabi_domain::{DirectText, OperationId, Scope, inbound::DirectRoute};

use crate::{CipherStore, saved_inbox, unavailable};

// The existing partial index admits only actual Queued operations. Cut the
// candidate keys off before joining a single original body, including at
// most one lookahead. No latest-message or full account scan is needed.
const LIST: &str = "
    WITH candidate_keys AS MATERIALIZED (
        SELECT generation, chat, operation, bubble_seq
        FROM outbox INDEXED BY next_queued_in_order
        WHERE generation = ?1 AND chat = ?2 AND state = 0
          AND content IS NULL AND bubble_seq > ?3
        ORDER BY bubble_seq LIMIT ?4
    )
    SELECT q.bubble_seq, q.operation, b.body
    FROM candidate_keys q
    LEFT JOIN bubbles b
      ON b.seq = q.bubble_seq AND b.operation = q.operation
     AND b.generation = q.generation AND b.chat = q.chat
    ORDER BY q.bubble_seq";

impl PendingQueueStore for CipherStore {
    fn list_never_started(&mut self, request: QueueRead) -> Result<StoredQueuedPage> {
        let route = request.route();
        let generation = saved_route(self, route)?;
        list(&self.conn, generation, route.scope(), request.after())
    }

    fn cancel_never_started(&mut self, request: QueueCancel) -> Result<()> {
        let route = request.route();
        // This receiver is the same admitted serial writer for both calls;
        // the canonical transition independently rechecks scope, operation
        // and current durable Queued state, even if the row was claimed.
        saved_route(self, route)?;
        OutboxStore::cancel(self, route.scope(), request.operation())
    }
}

fn saved_route(store: &CipherStore, route: DirectRoute) -> Result<i64> {
    let generation = store.validate(route.scope())?;
    store.ready()?;
    let exists =
        saved_inbox::exact_route(&store.conn, generation, route).map_err(|error| match error {
            SavedInboxError::StaleAuthority | SavedInboxError::RouteNotSaved => {
                OutboxError::StaleScope
            }
            SavedInboxError::Unavailable => OutboxError::Unavailable,
        })?;
    if exists {
        Ok(generation)
    } else {
        Err(OutboxError::StaleScope)
    }
}

fn list(
    conn: &Connection,
    generation: i64,
    scope: Scope,
    after: Option<QueuePosition>,
) -> Result<StoredQueuedPage> {
    let limit = i64::try_from(PAGE_SIZE + 1).map_err(|_| OutboxError::Unavailable)?;
    let after = after.map_or(0, QueuePosition::get);
    let mut stmt = conn.prepare(LIST).map_err(unavailable)?;
    let mut cursor = stmt
        .query(params![generation, scope.chat.as_bytes(), after, limit])
        .map_err(unavailable)?;
    let mut rows = Vec::with_capacity(PAGE_SIZE);
    let mut has_more = false;
    while let Some(row) = cursor.next().map_err(unavailable)? {
        if rows.len() == PAGE_SIZE {
            has_more = true;
            break;
        }
        let position =
            QueuePosition::new(row.get(0).map_err(unavailable)?).ok_or(OutboxError::Unavailable)?;
        let operation =
            OperationId::new(row.get(1).map_err(unavailable)?).ok_or(OutboxError::Unavailable)?;
        let body =
            DirectText::new(row.get(2).map_err(unavailable)?).ok_or(OutboxError::Unavailable)?;
        rows.push(StoredQueuedItem {
            position,
            operation,
            body,
        });
    }
    Ok(StoredQueuedPage { rows, has_more })
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt};

    use super::*;
    use wasabi_application::{
        inbound,
        local_workspace::LocalWorkspace,
        session::{LinkOwner, SessionGate},
    };
    use wasabi_domain::{
        AccountId, ChatId, ContentId, Enqueue, LinkGeneration, Observation,
        inbound::{AuthorId, OriginalKey, ReceivedDirectText, RemoteMessageId},
    };

    fn scope(chat: u8, generation: u64) -> Scope {
        Scope {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(generation).unwrap(),
            chat: ChatId::new([chat; 16]).unwrap(),
        }
    }

    fn op(n: u8) -> OperationId {
        OperationId::new([n; 16]).unwrap()
    }

    fn seed(conn: &Connection, scope: Scope, n: u8, state: i64) {
        let generation = crate::db_int(scope.generation.get());
        conn.execute(
            "INSERT INTO bubbles(generation,chat,operation,body) VALUES(?1,?2,?3,?4)",
            params![
                generation,
                scope.chat.as_bytes(),
                op(n).as_bytes(),
                format!("owned queue fixture {n}")
            ],
        )
        .unwrap();
        let content = if state == 0 { None } else { Some([n + 20; 16]) };
        conn.execute(
            "INSERT INTO outbox(operation,generation,chat,bubble_seq,state,content) VALUES(?1,?2,?3,?4,?5,?6)",
            params![op(n).as_bytes(),generation,scope.chat.as_bytes(),conn.last_insert_rowid(),state,content.as_ref()],
        ).unwrap();
    }

    #[test]
    fn actual_partial_index_limits_keys_before_a_scoped_queued_only_body_window() {
        let db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        db.execute_batch(crate::SCHEMA).unwrap();
        let local = scope(3, 2);
        seed(&db, local, 1, 5); // Unknown; not counted or painted.
        seed(&db, scope(3, 4), 2, 0); // Other generation.
        seed(&db, scope(4, 2), 3, 0); // Another chat.
        for n in 4..=22 {
            seed(&db, local, n, 0);
        }
        let first = list(&db, 2, local, None).unwrap();
        assert_eq!(first.rows.len(), PAGE_SIZE);
        assert!(first.has_more);
        assert_eq!(first.rows[0].operation, op(4));
        assert_eq!(first.rows[0].body.as_str(), "owned queue fixture 4");
        assert_eq!(first.rows.last().unwrap().operation, op(19));
        let next = list(&db, 2, local, Some(first.rows.last().unwrap().position)).unwrap();
        assert_eq!(next.rows.len(), 3);
        assert_eq!(next.rows[0].operation, op(20));
        assert_eq!(next.rows[2].operation, op(22));
        assert!(!next.has_more);

        let mut eqp = db.prepare(&format!("EXPLAIN QUERY PLAN {LIST}")).unwrap();
        let steps = eqp
            .query_map(params![2, local.chat.as_bytes(), 0, 17], |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            steps
                .iter()
                .any(|step| step.contains("next_queued_in_order"))
        );
    }

    #[test]
    fn actual_same_writer_saved_route_can_cancel_the_unclaimed_row_once_not_unknown() {
        let home = tempfile::tempdir().unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = home.path().join("fixture.db");
        let selected = scope(3, 2);
        let owner = LinkOwner {
            account: selected.account,
            generation: selected.generation,
        };
        let local = AuthorId::new([4; 16]).unwrap();
        let peer = AuthorId::new([5; 16]).unwrap();
        let route = DirectRoute::new(selected, local, peer).unwrap();
        let mut db = CipherStore::create(&path, &[7; 32], owner.account, owner.generation).unwrap();
        let mut gate = SessionGate::new(owner);
        gate.unlock();
        let epoch = gate.begin_reconnect().unwrap();
        assert!(gate.observe_authenticated(&epoch, owner));
        inbound::capture(
            &mut db,
            &gate,
            &epoch,
            route,
            ReceivedDirectText::new_primary_ordinary(
                OriginalKey {
                    scope: selected,
                    sender: peer,
                    recipient: local,
                    message: RemoteMessageId::new([7; 16]).unwrap(),
                },
                DirectText::new("owned saved original".into()).unwrap(),
                5,
            )
            .unwrap(),
        )
        .unwrap();
        for n in [8, 9] {
            OutboxStore::enqueue(
                &mut db,
                Enqueue {
                    scope: selected,
                    operation: op(n),
                    body: DirectText::new(format!("owned queue {n}")).unwrap(),
                    draft_revision: None,
                },
            )
            .unwrap();
        }
        let started = OutboxStore::claim_next(&mut db, selected, ContentId::new([10; 16]).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(started.key.operation, op(8));
        OutboxStore::observe(&mut db, started.key, Observation::Unknown).unwrap();
        assert_eq!(
            OutboxStore::cancel(&mut db, selected, op(8)),
            Err(OutboxError::NotCancellable)
        );

        let mut workspace = LocalWorkspace::new(owner);
        workspace.admit_opened(db).unwrap();
        let inbox = workspace.list_inbox(None).unwrap();
        let (ticket, _visit) = workspace
            .open_choice(inbox.rows()[0].choice().unwrap())
            .unwrap()
            .into_parts();
        let pane = workspace
            .list_selected_never_started(&ticket, None)
            .unwrap();
        assert_eq!(pane.rows_for(&ticket).len(), 1);
        let queued = &pane.rows_for(&ticket)[0];
        assert_eq!(queued.body_for(&ticket).unwrap().as_str(), "owned queue 9");
        let choice = queued.choice_for(&ticket).unwrap();
        let cancelled = workspace
            .cancel_selected_never_started(&ticket, choice)
            .unwrap();
        assert!(cancelled.matches(&ticket, choice));
        assert_eq!(
            workspace.cancel_selected_never_started(&ticket, choice),
            Err(OutboxError::NotCancellable)
        );
        assert!(
            workspace
                .list_selected_never_started(&ticket, None)
                .unwrap()
                .rows_for(&ticket)
                .is_empty()
        );
    }
}
