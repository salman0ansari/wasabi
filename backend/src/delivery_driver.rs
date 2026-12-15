//! Single-tick local outbox exercise. The only public sink is a caller-owned
//! script of fixture decisions. There is no background worker, transport,
//! clock, provider plug-in, account, or network configuration here.
use crate::{Delivery, Error, LeaseToken, MessageId, Outcome, Store};
use std::fmt;

pub(crate) const LEASE_MS: i64 = 30_000;
const MAX_ATTEMPTS: i64 = 3;
const RETRY_STEP_MS: i64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureStep {
    Accept,
    NoEffect,
    Reject,
    /// The outcome cannot be established.
    Unknown,
    /// Reuse the preceding receipt to exercise wrong-attempt handling.
    ReplayPrevious,
}

/// In-memory decisions in caller-supplied order. Running out of steps never
/// implies acceptance. The script is not persisted and sees no message body.
pub struct FixtureSink<'a> {
    remaining: &'a [FixtureStep],
    previous: Option<Receipt>,
}

impl<'a> FixtureSink<'a> {
    pub fn new(steps: &'a [FixtureStep]) -> Self {
        Self {
            remaining: steps,
            previous: None,
        }
    }

    pub fn remaining(&self) -> usize {
        self.remaining.len()
    }
}

#[derive(Clone, Copy)]
struct Receipt {
    token: LeaseToken,
    effect: Effect,
}

#[derive(Clone, Copy)]
enum Effect {
    Accepted,
    NotAccepted,
    PermanentlyRejected,
}

trait FixtureAdapter {
    fn apply(&mut self, token: LeaseToken) -> Option<Receipt>;
}

impl FixtureAdapter for FixtureSink<'_> {
    fn apply(&mut self, token: LeaseToken) -> Option<Receipt> {
        let (step, remaining) = self.remaining.split_first()?;
        self.remaining = remaining;
        let effect = match step {
            FixtureStep::Accept => Effect::Accepted,
            FixtureStep::NoEffect => Effect::NotAccepted,
            FixtureStep::Reject => Effect::PermanentlyRejected,
            FixtureStep::Unknown => return None,
            FixtureStep::ReplayPrevious => return self.previous,
        };
        let receipt = Receipt { token, effect };
        self.previous = Some(receipt);
        Some(receipt)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    Idle,
    Settled {
        message: MessageId,
        delivery: Delivery,
    },
}

/// Content-free errors suitable for logs. A failed final write does not imply
/// that the fixture effect failed or that the attempt can be replayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickError {
    ClaimFailed,
    LeaseLost { message: MessageId },
    FinishFailed { message: MessageId },
}

impl fmt::Display for TickError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClaimFailed => f.write_str("Could not claim a local delivery"),
            Self::LeaseLost { .. } => f.write_str("Local delivery lease no longer owns the row"),
            Self::FinishFailed { .. } => f.write_str("Could not settle the local delivery"),
        }
    }
}

impl std::error::Error for TickError {}

/// Exercise at most one eligible message at a caller-supplied virtual time.
/// A matching no-effect receipt may schedule a retry; exhaustion records a
/// terminal rejection. Every unknown or mismatched receipt is uncertain.
/// An unwind after claim leaves the lease intact. Expiry makes it uncertain,
/// not eligible for automatic replay.
pub fn tick(store: &mut Store, sink: &mut FixtureSink<'_>, now_ms: i64) -> Result<Tick, TickError> {
    tick_with(store, sink, now_ms)
}

fn tick_with(
    store: &mut Store,
    sink: &mut impl FixtureAdapter,
    now_ms: i64,
) -> Result<Tick, TickError> {
    let Some(claim) = store
        .claim_next(now_ms, LEASE_MS)
        .map_err(|_| TickError::ClaimFailed)?
    else {
        return Ok(Tick::Idle);
    };
    let message = claim.message.id;
    let token = claim.token;
    // Never pass a message, body, or target to the fixture adapter.
    drop(claim);

    let delivery = finish_with(store, token, sink, now_ms).map_err(|error| match error {
        Error::StaleLease => TickError::LeaseLost { message },
        _ => TickError::FinishFailed { message },
    })?;
    Ok(Tick::Settled { message, delivery })
}

#[cfg(target_os = "linux")]
pub(crate) fn finish_closed_fixture(
    store: &mut Store,
    token: LeaseToken,
    step: FixtureStep,
    now_ms: i64,
) -> crate::Result<Delivery> {
    finish_with(store, token, &mut FixtureSink::new(&[step]), now_ms)
}

fn finish_with(
    store: &mut Store,
    token: LeaseToken,
    sink: &mut impl FixtureAdapter,
    now_ms: i64,
) -> crate::Result<Delivery> {
    let outcome = classify(token, sink.apply(token), now_ms);
    store.finish(token, outcome, now_ms)?;
    Ok(match outcome {
        Outcome::Confirmed => Delivery::Confirmed,
        Outcome::NotSentRetryAt(_) => Delivery::RetryScheduled,
        Outcome::Rejected => Delivery::Rejected,
        Outcome::Uncertain => Delivery::Uncertain,
    })
}

fn classify(token: LeaseToken, receipt: Option<Receipt>, now_ms: i64) -> Outcome {
    let Some(receipt) = receipt.filter(|receipt| receipt.token == token) else {
        return Outcome::Uncertain;
    };
    match receipt.effect {
        Effect::Accepted => Outcome::Confirmed,
        Effect::PermanentlyRejected => Outcome::Rejected,
        Effect::NotAccepted if (1..MAX_ATTEMPTS).contains(&token.attempt) => now_ms
            .checked_add(token.attempt * RETRY_STEP_MS)
            .map_or(Outcome::Rejected, Outcome::NotSentRetryAt),
        Effect::NotAccepted => Outcome::Rejected,
    }
}

#[cfg(test)]
mod tests;
