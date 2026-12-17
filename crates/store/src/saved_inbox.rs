//! Indexed local saved-direct inbox over verified original projections.
//! Queries never select message bodies, captions, addresses, or provider IDs.

use rusqlite::{Connection, params};
use wasabi_application::{
    saved_inbox::{
        PAGE_SIZE, Result, SavedInboxError, SavedInboxStore, SavedListQuery, SavedRouteCheck,
        SavedRoutePage, StoredDirectRoute,
    },
    session::LinkOwner,
};
use wasabi_domain::{
    ChatId, Scope,
    inbound::{AuthorId, DirectRoute},
};

use crate::{CipherStore, db_int};

impl SavedInboxStore for CipherStore {
    fn list_saved(&mut self, query: SavedListQuery) -> Result<SavedRoutePage> {
        let owner = query.owner();
        if owner.account != self.account || owner.generation != self.generation {
            return Err(SavedInboxError::StaleAuthority);
        }
        self.ready().map_err(|_| SavedInboxError::Unavailable)?;
        list_routes(&self.conn, owner, query.after())
    }

    fn still_saved(&mut self, check: SavedRouteCheck) -> Result<bool> {
        let route = check.route();
        let generation = self
            .validate(route.scope())
            .map_err(|_| SavedInboxError::StaleAuthority)?;
        self.ready().map_err(|_| SavedInboxError::Unavailable)?;
        exact_route(&self.conn, generation, route)
    }
}

/// Only these two constant predicates are possible. The planner can use the
/// existing ordered PK range for both pages; no unbounded global recency sort.
const HEAD: &str = "WHERE generation = ?1 ORDER BY chat LIMIT ?2";
const AFTER: &str = "WHERE generation = ?1 AND chat > ?3 ORDER BY chat LIMIT ?2";
const PREFIX: &str = "WITH candidates AS MATERIALIZED (
    SELECT generation, chat, sender, recipient, latest, created_ms FROM incoming_recent ";
const PROJECTION: &str = ")
    SELECT c.chat, r.peer, r.local,
           CASE WHEN m.seq IS NULL THEN NULL ELSE c.created_ms END
      FROM candidates c
      LEFT JOIN incoming_direct_routes r
        ON r.generation = c.generation AND r.chat = c.chat
       AND r.peer = c.sender AND r.local = c.recipient
      LEFT JOIN incoming_direct m
        ON m.seq = c.latest AND m.generation = r.generation AND m.chat = r.chat
       AND m.sender = r.peer AND m.recipient = r.local AND m.created_ms = c.created_ms
     ORDER BY c.chat";

fn list_routes(
    conn: &Connection,
    owner: LinkOwner,
    after: Option<ChatId>,
) -> Result<SavedRoutePage> {
    let generation = db_int(owner.generation.get());
    let limit = i64::try_from(PAGE_SIZE + 1).map_err(|_| SavedInboxError::Unavailable)?;
    let sql = [
        PREFIX,
        if after.is_some() { AFTER } else { HEAD },
        PROJECTION,
    ]
    .concat();
    let mut stmt = conn.prepare(&sql).map_err(unavailable)?;
    let mut candidates = if let Some(after) = after {
        stmt.query(params![generation, limit, after.as_bytes()])
            .map_err(unavailable)?
    } else {
        stmt.query(params![generation, limit])
            .map_err(unavailable)?
    };
    let mut rows = Vec::with_capacity(PAGE_SIZE);
    let mut last = None;
    let mut next_after = None;
    for ordinal in 0..=PAGE_SIZE {
        let Some(row) = candidates.next().map_err(unavailable)? else {
            break;
        };
        if ordinal == PAGE_SIZE {
            next_after = Some(last.ok_or(SavedInboxError::Unavailable)?);
            break;
        }
        let chat =
            ChatId::new(row.get(0).map_err(unavailable)?).ok_or(SavedInboxError::Unavailable)?;
        last = Some(chat);
        let stamp: Option<i64> = row.get(3).map_err(unavailable)?;
        let Some(last_saved_ms) = stamp.filter(|stamp| *stamp > 0) else {
            // No matching original row; do not promote this projection or
            // recover a participant/name from an alternate namespace.
            continue;
        };
        let peer =
            AuthorId::new(row.get(1).map_err(unavailable)?).ok_or(SavedInboxError::Unavailable)?;
        let local =
            AuthorId::new(row.get(2).map_err(unavailable)?).ok_or(SavedInboxError::Unavailable)?;
        let scope = Scope {
            account: owner.account,
            generation: owner.generation,
            chat,
        };
        let route = DirectRoute::new(scope, local, peer).ok_or(SavedInboxError::Unavailable)?;
        rows.push(StoredDirectRoute {
            route,
            last_saved_ms,
        });
    }
    Ok(SavedRoutePage { rows, next_after })
}

pub(super) fn exact_route(conn: &Connection, generation: i64, route: DirectRoute) -> Result<bool> {
    let scope = route.scope();
    conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM incoming_direct_routes r
               JOIN incoming_recent c
                 ON c.generation = r.generation AND c.chat = r.chat
                AND c.sender = r.peer AND c.recipient = r.local
               JOIN incoming_direct m
                 ON m.seq = c.latest AND m.generation = r.generation AND m.chat = r.chat
                AND m.sender = r.peer AND m.recipient = r.local AND m.created_ms = c.created_ms
              WHERE r.generation = ?1 AND r.chat = ?2 AND r.peer = ?3 AND r.local = ?4
         )",
        params![
            generation,
            scope.chat.as_bytes(),
            route.peer().as_bytes(),
            route.local().as_bytes()
        ],
        |row| row.get(0),
    )
    .map_err(unavailable)
}

fn unavailable(_: rusqlite::Error) -> SavedInboxError {
    SavedInboxError::Unavailable
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasabi_domain::{AccountId, LinkGeneration};

    fn owner(g: u64) -> LinkOwner {
        LinkOwner {
            account: AccountId::new([4; 16]).unwrap(),
            generation: LinkGeneration::new(g).unwrap(),
        }
    }

    fn saved(db: &Connection, owner: LinkOwner, n: u8, t: i64) -> DirectRoute {
        let generation = db_int(owner.generation.get());
        let chat = ChatId::new([n; 16]).unwrap();
        let peer = AuthorId::new([7; 16]).unwrap();
        let local = AuthorId::new([8; 16]).unwrap();
        db.execute(
            "INSERT INTO incoming_direct_routes(generation,chat,peer,local) VALUES(?1,?2,?3,?4)",
            params![
                generation,
                chat.as_bytes(),
                peer.as_bytes(),
                local.as_bytes()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO incoming_direct(generation,chat,sender,recipient,remote_key,created_ms,body)
             VALUES(?1,?2,?3,?4,?6,?5,'synthetic body never selected')",
            params![generation, chat.as_bytes(), peer.as_bytes(), local.as_bytes(), t, &[1u8;16]],
        ).unwrap();
        db.execute(
            "INSERT INTO incoming_recent(generation,chat,sender,recipient,latest,created_ms)
             VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                generation,
                chat.as_bytes(),
                peer.as_bytes(),
                local.as_bytes(),
                db.last_insert_rowid(),
                t
            ],
        )
        .unwrap();
        DirectRoute::new(
            Scope {
                account: owner.account,
                generation: owner.generation,
                chat,
            },
            local,
            peer,
        )
        .unwrap()
    }

    fn setup() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        db.execute_batch(crate::inbound::SCHEMA).unwrap();
        db
    }

    #[test]
    fn exact_saved_routes_use_stable_bounded_local_order_and_never_fake_recency() {
        let db = setup();
        let link = owner(2);
        for n in (1u8..=70).rev() {
            saved(&db, link, n, i64::from(101 - n));
        }
        let another = owner(3);
        saved(&db, another, 1, 222);
        let first = list_routes(&db, link, None).unwrap();
        assert_eq!(first.rows.len(), PAGE_SIZE);
        assert_eq!(first.rows[0].route.scope().chat.as_bytes(), &[1; 16]);
        assert_eq!(first.rows[0].last_saved_ms, 100);
        let last = first.next_after.unwrap();
        assert_eq!(last.as_bytes(), &[64; 16]);
        let second = list_routes(&db, link, Some(last)).unwrap();
        assert_eq!(second.rows.len(), 6);
        assert_eq!(second.rows[0].route.scope().chat.as_bytes(), &[65; 16]);
        assert_eq!(second.rows[5].route.scope().chat.as_bytes(), &[70; 16]);
        assert!(second.next_after.is_none());
        assert_eq!(list_routes(&db, another, None).unwrap().rows.len(), 1);
    }

    #[test]
    fn missing_correlated_original_never_becomes_a_candidate_or_a_selected_thread() {
        let db = setup();
        let owner = owner(2);
        let valid = saved(&db, owner, 1, 70);
        let other = saved(&db, owner, 2, 41);
        assert!(exact_route(&db, 2, valid).unwrap());
        let wrong = DirectRoute::new(
            valid.scope(),
            valid.local(),
            AuthorId::new([9; 16]).unwrap(),
        )
        .unwrap();
        assert!(!exact_route(&db, 2, wrong).unwrap());

        // Deliberately invalidate a projection in an owned in-memory snapshot.
        // A loose join on seq alone would leak a row from the other route.
        db.pragma_update(None, "foreign_keys", false).unwrap();
        db.execute(
            "UPDATE incoming_recent SET latest = 2, created_ms = 41 WHERE chat = ?1 AND generation = 2",
            [valid.scope().chat.as_bytes()],
        ).unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        let page = list_routes(&db, owner, None).unwrap();
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].route, other);
        assert!(!exact_route(&db, 2, valid).unwrap());
        assert!(exact_route(&db, 2, other).unwrap());
    }
}
