-- 0 remains the raw pre-claim phase. This separate marker is never a
-- transport outcome and preserves the original outbox/message request row.
ALTER TABLE outbox ADD COLUMN canceled_local_ms INTEGER
    CHECK (
        canceled_local_ms IS NULL OR (
            canceled_local_ms >= 0 AND phase = 0 AND attempt = 0
            AND leased_ms IS NULL AND deadline_ms IS NULL
        )
    );

-- A terminal marker may not be removed or rewritten as a retry. This does
-- not alter existing physical profile deletion policies.
CREATE TRIGGER outbox_canceled_local_once
BEFORE UPDATE OF canceled_local_ms ON outbox
WHEN OLD.canceled_local_ms IS NOT NULL
     AND NEW.canceled_local_ms IS NOT OLD.canceled_local_ms
BEGIN
    SELECT RAISE(ABORT, 'local cancellation is terminal');
END;
