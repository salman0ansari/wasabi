//! Shared authoritative SQLite enqueue. A reviewed-draft policy changes
//! eligibility inside the same transaction, not the canonical projections.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use wasabi_application::{
    local_workspace::enqueue::{ExactDraftIntent, ReviewedDraftQueueStore, ReviewedEnqueueOutcome},
    outbox::{EnqueueOutcome, OutboxError, Result},
};
use wasabi_domain::{DraftRevision, Enqueue, State};

use crate::{CipherStore, db_int, decode_state, next_revision, read_draft, unavailable};

#[derive(Clone, Copy)]
pub(super) enum DraftCondition {
    OptionalClear,
    MustMatch,
}

/// This is assembled only after the transaction succeeds. A replay never
/// carries any claim about the current draft row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommittedEnqueue {
    New {
        cleared_revision: Option<DraftRevision>,
    },
    Previous {
        state: State,
    },
}

impl CommittedEnqueue {
    fn ordinary(self) -> EnqueueOutcome {
        match self {
            Self::New { cleared_revision } => EnqueueOutcome {
                state: State::Queued,
                inserted: true,
                draft_cleared: cleared_revision.is_some(),
            },
            Self::Previous { state } => EnqueueOutcome {
                state,
                inserted: false,
                draft_cleared: false,
            },
        }
    }

    fn reviewed(self) -> Result<ReviewedEnqueueOutcome> {
        match self {
            Self::New {
                cleared_revision: Some(cleared_revision),
            } => Ok(ReviewedEnqueueOutcome::Queued { cleared_revision }),
            Self::Previous { state } => Ok(ReviewedEnqueueOutcome::PreviouslyQueued { state }),
            Self::New {
                cleared_revision: None,
            } => Err(OutboxError::Unavailable),
        }
    }
}

impl ReviewedDraftQueueStore for CipherStore {
    fn enqueue_exact_reviewed_draft(
        &mut self,
        intent: ExactDraftIntent,
    ) -> Result<ReviewedEnqueueOutcome> {
        self.ready()?;
        let intent = intent.into_enqueue();
        let generation = self.validate(intent.scope)?;
        enqueue_in_store(
            &mut self.conn,
            generation,
            intent,
            DraftCondition::MustMatch,
        )?
        .reviewed()
    }
}

pub(super) fn enqueue(
    store: &mut CipherStore,
    intent: Enqueue,
    requirement: DraftCondition,
) -> Result<EnqueueOutcome> {
    let generation = store.validate(intent.scope)?;
    enqueue_in_store(&mut store.conn, generation, intent, requirement)
        .map(CommittedEnqueue::ordinary)
}

fn enqueue_in_store(
    conn: &mut Connection,
    generation: i64,
    intent: Enqueue,
    requirement: DraftCondition,
) -> Result<CommittedEnqueue> {
    let chat = intent.scope.chat.as_bytes();
    let operation = intent.operation.as_bytes();
    let draft_revision = intent.draft_revision.map(|revision| db_int(revision.get()));
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let previous = tx
        .query_row(
            "SELECT b.generation, b.chat, b.body, b.draft_revision, o.state, o.refusal
               FROM bubbles b JOIN outbox o ON o.operation = b.operation
              WHERE b.operation = ?1",
            [operation],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                ))
            },
        )
        .optional()
        .map_err(unavailable)?;
    if let Some((old_generation, old_chat, old_body, old_draft_revision, state, refusal)) = previous
    {
        if old_generation != generation
            || old_chat != chat
            || old_body != intent.body.as_str()
            || old_draft_revision != draft_revision
        {
            return Err(OutboxError::Conflict);
        }
        return Ok(CommittedEnqueue::Previous {
            state: decode_state(state, refusal)?,
        });
    }

    // An exact earlier operation is resolved above before this check; a new
    // draft may already be present and is never cleared by duplicate lookup.
    if let DraftCondition::MustMatch = requirement {
        let exact = read_draft(&tx, generation, chat)?.is_some_and(|draft| {
            Some(draft.revision) == intent.draft_revision
                && draft.body.as_ref() == Some(&intent.body)
        });
        if !exact {
            return Err(OutboxError::StaleDraft);
        }
    }

    tx.execute(
        "INSERT INTO bubbles(generation, chat, operation, body, draft_revision)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            generation,
            chat,
            operation,
            intent.body.as_str(),
            draft_revision
        ],
    )
    .map_err(unavailable)?;
    let sequence = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO outbox(generation, chat, operation, bubble_seq, state) VALUES (?1, ?2, ?3, ?4, 0)",
        params![generation, chat, operation, sequence],
    )
    .map_err(unavailable)?;
    tx.execute(
        "INSERT INTO chat_summary(generation, chat, last_bubble) VALUES (?1, ?2, ?3)
         ON CONFLICT(generation, chat) DO UPDATE SET last_bubble = ?3",
        params![generation, chat, sequence],
    )
    .map_err(unavailable)?;

    let mut cleared_revision = None;
    if let Some(revision) = intent.draft_revision
        && read_draft(&tx, generation, chat)?.is_some_and(|draft| {
            draft.revision == revision && draft.body.as_ref() == Some(&intent.body)
        })
    {
        // Keep the next, empty revision as a tombstone. Otherwise a stale
        // revision could match an unrelated draft re-created after clearing.
        let next = next_revision(Some(revision))?;
        let changed = tx
            .execute(
                "UPDATE drafts SET body = NULL, revision = ?1 WHERE generation = ?2 AND chat = ?3",
                params![db_int(next.get()), generation, chat],
            )
            .map_err(unavailable)?;
        if matches!(requirement, DraftCondition::MustMatch)
            && (changed != 1
                || !read_draft(&tx, generation, chat)?
                    .is_some_and(|draft| draft.revision == next && draft.body.is_none()))
        {
            return Err(OutboxError::StaleDraft);
        }
        // Keep the original optional lane semantics; only the strict lane
        // can promote this exact verified revision into a review receipt.
        cleared_revision = Some(next);
    }
    if matches!(requirement, DraftCondition::MustMatch) && cleared_revision.is_none() {
        return Err(OutboxError::StaleDraft);
    }
    tx.commit().map_err(unavailable)?;
    Ok(CommittedEnqueue::New { cleared_revision })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasabi_domain::{AccountId, ChatId, DirectText, LinkGeneration, OperationId, Scope};

    fn scope() -> Scope {
        Scope {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(2).unwrap(),
            chat: ChatId::new([3; 16]).unwrap(),
        }
    }

    fn intent(number: u8, expected: u64, body: &str) -> Enqueue {
        Enqueue {
            scope: scope(),
            operation: OperationId::new([number; 16]).unwrap(),
            draft_revision: DraftRevision::new(expected),
            body: DirectText::new(body.into()).unwrap(),
        }
    }

    fn fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        db.execute_batch(crate::SCHEMA).unwrap();
        db.execute(
            "INSERT INTO drafts (generation,chat,revision,body) VALUES (2,?1,7,'owned original text')",
            [scope().chat.as_bytes()],
        ).unwrap();
        db
    }

    fn counts(db: &Connection) -> (i64, i64, i64) {
        db.query_row(
            "SELECT
                (SELECT count(*) FROM bubbles),
                (SELECT count(*) FROM outbox),
                (SELECT count(*) FROM chat_summary)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    }

    #[test]
    fn authoritative_stale_revision_or_body_never_inserts_but_normal_lane_retains_its_semantics() {
        let mut db = fixture();
        for candidate in [
            intent(7, 6, "owned original text"),
            intent(8, 7, "wrong text"),
            intent(9, 0, "owned original text"),
        ] {
            assert_eq!(
                enqueue_in_store(&mut db, 2, candidate, DraftCondition::MustMatch),
                Err(OutboxError::StaleDraft)
            );
        }
        assert_eq!(counts(&db), (0, 0, 0));
        let legacy = enqueue_in_store(
            &mut db,
            2,
            intent(9, 6, "ordinary independent text"),
            DraftCondition::OptionalClear,
        )
        .unwrap();
        assert_eq!(
            legacy.ordinary(),
            EnqueueOutcome {
                state: State::Queued,
                inserted: true,
                draft_cleared: false
            }
        );
        assert_eq!(counts(&db), (1, 1, 1));
        let earlier = read_draft(&db, 2, scope().chat.as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(earlier.revision.get(), 7);
        assert_eq!(earlier.body.unwrap().as_str(), "owned original text");
    }

    #[test]
    fn atomic_failure_rolls_back_and_exact_replay_preserves_the_newer_draft_and_prior_state() {
        let mut db = fixture();
        let original = intent(11, 7, "owned original text");
        db.execute_batch(
            "CREATE TEMP TRIGGER reject_summary BEFORE INSERT ON main.chat_summary
             BEGIN SELECT RAISE(ABORT, 'synthetic projection failure'); END;",
        )
        .unwrap();
        assert_eq!(
            enqueue_in_store(&mut db, 2, original.clone(), DraftCondition::MustMatch),
            Err(OutboxError::Unavailable)
        );
        assert_eq!(counts(&db), (0, 0, 0));
        let unchanged = read_draft(&db, 2, scope().chat.as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.revision.get(), 7);
        assert_eq!(unchanged.body.unwrap().as_str(), "owned original text");
        db.execute_batch("DROP TRIGGER reject_summary").unwrap();

        let stored =
            enqueue_in_store(&mut db, 2, original.clone(), DraftCondition::MustMatch).unwrap();
        assert_eq!(
            stored.reviewed(),
            Ok(ReviewedEnqueueOutcome::Queued {
                cleared_revision: DraftRevision::new(8).unwrap()
            })
        );
        assert_eq!(counts(&db), (1, 1, 1));
        let cleared = read_draft(&db, 2, scope().chat.as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(cleared.revision.get(), 8);
        assert!(cleared.body.is_none());

        // A separate later edit and explicit local cancellation are not
        // mutated by receipt reconciliation with the original reviewed key.
        db.execute("UPDATE drafts SET revision=9, body='newer owned text'", [])
            .unwrap();
        db.execute("UPDATE outbox SET state=6", []).unwrap();
        let replay = enqueue_in_store(&mut db, 2, original, DraftCondition::MustMatch).unwrap();
        assert_eq!(
            replay.reviewed(),
            Ok(ReviewedEnqueueOutcome::PreviouslyQueued {
                state: State::Cancelled
            })
        );
        assert_eq!(
            enqueue_in_store(
                &mut db,
                2,
                intent(11, 9, "newer owned text"),
                DraftCondition::MustMatch
            ),
            Err(OutboxError::Conflict)
        );
        let preserved = read_draft(&db, 2, scope().chat.as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(preserved.revision.get(), 9);
        assert_eq!(preserved.body.unwrap().as_str(), "newer owned text");
        assert_eq!(counts(&db), (1, 1, 1));
    }

    #[test]
    fn altered_tombstone_cannot_issue_a_positive_clear_receipt() {
        let mut db = fixture();
        db.execute_batch(
            "CREATE TEMP TRIGGER alter_clear AFTER UPDATE ON main.drafts
               WHEN NEW.body IS NULL
               BEGIN UPDATE drafts SET body='synthetic competing value'
                 WHERE generation=NEW.generation AND chat=NEW.chat; END;",
        )
        .unwrap();
        assert_eq!(
            enqueue_in_store(
                &mut db,
                2,
                intent(1, 7, "owned original text"),
                DraftCondition::MustMatch
            ),
            Err(OutboxError::StaleDraft),
        );
        assert_eq!(counts(&db), (0, 0, 0));
        let current = read_draft(&db, 2, scope().chat.as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(current.revision, DraftRevision::new(7).unwrap());
        assert_eq!(current.body.unwrap().as_str(), "owned original text");
    }
}
