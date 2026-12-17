//! The actual direct-send application boundary. The coordinator claims a
//! durable operation, the effect task owns its immutable request, and the
//! writer applies only the result for that original claim. No store borrow
//! or transaction crosses the adapter await.

use std::{future::poll_fn, task::Poll};
use wasabi_domain::{ContentId, FixedDispatchKey, Observation, ProvenRefusal, Scope, State};

use crate::{
    outbox::{DispatchClaim, Outbox, OutboxError, OutboxStore, Result},
    session::{DispatchPermit, SessionGate},
    whatsapp::{DispatchRequest, WhatsAppPort},
};

pub struct PreparedDirect {
    claim: DispatchClaim,
    permit: DispatchPermit,
}

pub struct DirectCompletion {
    key: FixedDispatchKey,
    observation: Observation,
    permit: DispatchPermit,
    polled: bool,
}

/// Uses an already selected local chat and a newly allocated content ID.
/// Production must additionally bind its exact persisted SDK ID before
/// effect execution; a synthetic adapter cannot establish that mapping.
pub fn claim_next(
    outbox: &mut Outbox<impl OutboxStore>,
    session: &SessionGate,
    scope: Scope,
    content: ContentId,
) -> Result<Option<PreparedDirect>> {
    if !session.online_for(scope) {
        return Err(OutboxError::StaleScope);
    }
    let Some(claim) = outbox.claim_next(scope, content)? else {
        return Ok(None);
    };
    if claim.key.scope != scope || claim.key.content != content {
        return Err(OutboxError::Conflict);
    }
    let Some(permit) = session.permit(claim.key) else {
        outbox.observe(
            claim.key,
            Observation::NotStarted(ProvenRefusal::AuthorityLost),
        )?;
        return Ok(None);
    };
    Ok(Some(PreparedDirect { claim, permit }))
}

impl PreparedDirect {
    /// Takes this claim exactly once. Cancellation after a potential poll,
    /// dropping a result, or process death leaves a durable unsettled
    /// operation; startup recovery quarantines it instead of resending it.
    /// The caller owns deadline/cancellation scheduling.
    pub async fn submit(self, adapter: &mut impl WhatsAppPort) -> DirectCompletion {
        let Self { claim, permit } = self;
        let key = claim.key;
        let mut polled = false;
        let mut observation = Observation::NotStarted(ProvenRefusal::AuthorityLost);
        if permit.live(key) {
            // The port contract forbids side effects until the returned
            // future's first poll. Check the same lease at each admission.
            let mut operation = adapter.submit_direct(DispatchRequest {
                key,
                body: claim.body,
            });
            let result = poll_fn(|cx| {
                if !permit.live(key) {
                    return Poll::Ready(None);
                }
                polled = true;
                operation.as_mut().poll(cx).map(Some)
            })
            .await;
            if polled {
                observation = result
                    .filter(|_| permit.live(key))
                    .and_then(|result| result.for_key(key))
                    .unwrap_or(Observation::Unknown);
            }
        }
        DirectCompletion {
            key,
            observation,
            permit,
            polled,
        }
    }
}

impl DirectCompletion {
    /// The writer still scopes this to the original generation and operation.
    /// A stale local result cannot confirm, revive, or redirect another row.
    pub fn commit(self, outbox: &mut Outbox<impl OutboxStore>) -> Result<State> {
        let observation = if self.polled && !self.permit.live(self.key) {
            Observation::Unknown
        } else {
            self.observation
        };
        outbox.observe(self.key, observation)
    }
}
