//! Explicit readiness consent in the closed fixture only. Acknowledging this
//! scoped request never grants account access or permission to link a device.
use std::{
    num::NonZeroU64,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use crate::link_workspace::{OwnedLinkWorkspace, ProfileCapability};

const CONFIRM_LIMIT: Duration = Duration::from_secs(45);
const START_LIMIT: Duration = Duration::from_secs(30);
static EPOCH: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
struct WindowScope([u8; 16]);
impl WindowScope {
    fn fresh() -> Result<Self, Rejection> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| Rejection::Unavailable)?;
        Ok(Self(nonce))
    }
}

/// Only the nonzero, one-shot epoch reaches the offline adapter. The
/// window/profile proof and full confirmation remain inside the App.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AttemptGeneration(NonZeroU64);
impl AttemptGeneration {
    pub(crate) fn get(self) -> u64 {
        self.0.get()
    }

    #[cfg(test)]
    pub(crate) fn fixture(value: u64) -> Self {
        Self(NonZeroU64::new(value).expect("test generation"))
    }

    fn next(counter: &AtomicU64) -> Result<Self, Rejection> {
        let previous = counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
                old.checked_add(1)
            })
            .map_err(|_| Rejection::Exhausted)?;
        Ok(Self(
            previous
                .checked_add(1)
                .and_then(NonZeroU64::new)
                .ok_or(Rejection::Exhausted)?,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    Disabled,
    NotForeground,
    AlreadyPending,
    Stale,
    Expired,
    Exhausted,
    Ownership,
    Unavailable,
    UnverifiedLauncher,
    StartFailed,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launch {
    Normal,
    OfflineSqlite,
    ClosedFixture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Foreground,
    #[cfg(test)]
    Startup,
    #[cfg(test)]
    RestoredSettings,
    #[cfg(test)]
    PageLoad,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    window: WindowScope,
    generation: AttemptGeneration,
}

/// Process-local and nonserializable. Confirming a later review or another
/// window always requires its own challenge, not a saved setting or flag.
pub(crate) struct Challenge(Scope);

enum State {
    Disabled,
    Idle,
    Review { scope: Scope, until: Instant },
    Starting { scope: Scope, until: Instant },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Disabled,
    Idle,
    AwaitingConfirmation,
    StartupRequested,
}

// Only the digest-verified closed preflight host may be used in the App.
// Validation must be non-launching;
// the typed submit step must be bounded and nonblocking. Its acknowledgment
// means request accepted, not that a Client authenticated or linked.
pub(crate) trait ReviewedAdapter {
    type Validated;

    fn validate(&mut self, generation: AttemptGeneration) -> Result<Self::Validated, Rejection>;
    fn submit(&mut self, validated: Self::Validated) -> Result<(), Rejection>;
}

pub(crate) struct Controller {
    window: Option<WindowScope>,
    profile: Option<ProfileCapability>,
    state: State,
}
impl Controller {
    #[cfg(test)]
    fn existing(_mode: Launch) -> Self {
        Self {
            window: None,
            profile: None,
            state: State::Disabled,
        }
    }

    #[cfg(test)]
    fn offline_probe(workspace: &OwnedLinkWorkspace) -> Result<Self, Rejection> {
        Self::closed_review(workspace)
    }

    /// Only the closed preview opens this, after a foreground button action.
    pub(crate) fn closed_review(workspace: &OwnedLinkWorkspace) -> Result<Self, Rejection> {
        let profile = workspace.capability();
        workspace
            .verify(&profile)
            .map_err(|_| Rejection::Ownership)?;
        Ok(Self {
            window: Some(WindowScope::fresh()?),
            profile: Some(profile),
            state: State::Idle,
        })
    }

    pub(crate) fn status(&self) -> Status {
        match self.state {
            State::Disabled => Status::Disabled,
            State::Idle => Status::Idle,
            State::Review { .. } => Status::AwaitingConfirmation,
            State::Starting { .. } => Status::StartupRequested,
        }
    }

    fn reject_non_user(&self, origin: Origin) -> Result<(), Rejection> {
        if matches!(self.state, State::Disabled) {
            Err(Rejection::Disabled)
        } else if origin != Origin::Foreground {
            Err(Rejection::NotForeground)
        } else {
            Ok(())
        }
    }

    fn verify_profile(
        &self,
        workspace: &OwnedLinkWorkspace,
        presented: Option<&ProfileCapability>,
    ) -> Result<(), Rejection> {
        let configured = self.profile.as_ref().ok_or(Rejection::Disabled)?;
        let presented = presented.ok_or(Rejection::Ownership)?;
        workspace
            .verify(configured)
            .map_err(|_| Rejection::Ownership)?;
        workspace
            .verify(presented)
            .map_err(|_| Rejection::Ownership)
    }

    pub(crate) fn expire(&mut self, now: Instant) -> bool {
        let elapsed = match self.state {
            State::Review { until, .. } | State::Starting { until, .. } => now >= until,
            _ => false,
        };
        if elapsed {
            self.state = State::Idle;
        }
        elapsed
    }

    pub(crate) fn begin(
        &mut self,
        origin: Origin,
        workspace: &OwnedLinkWorkspace,
        presented: Option<&ProfileCapability>,
        now: Instant,
    ) -> Result<Challenge, Rejection> {
        self.reject_non_user(origin)?;
        self.expire(now);
        if !matches!(self.state, State::Idle) {
            return Err(Rejection::AlreadyPending);
        }
        self.verify_profile(workspace, presented)?;
        let until = now
            .checked_add(CONFIRM_LIMIT)
            .ok_or(Rejection::Unavailable)?;
        let scope = Scope {
            window: self.window.ok_or(Rejection::Disabled)?,
            generation: AttemptGeneration::next(&EPOCH)?,
        };
        self.state = State::Review { scope, until };
        Ok(Challenge(scope))
    }

    fn review(
        &mut self,
        origin: Origin,
        challenge: &Challenge,
        now: Instant,
    ) -> Result<Instant, Rejection> {
        self.reject_non_user(origin)?;
        if self.window != Some(challenge.0.window) {
            return Err(Rejection::Stale);
        }
        if self.expire(now) {
            return Err(Rejection::Expired);
        }
        match self.state {
            State::Review { scope, until } if scope == challenge.0 => Ok(until),
            _ => Err(Rejection::Stale),
        }
    }

    pub(crate) fn cancel(
        &mut self,
        origin: Origin,
        challenge: &Challenge,
        now: Instant,
    ) -> Result<(), Rejection> {
        self.review(origin, challenge, now)?;
        self.state = State::Idle;
        Ok(())
    }

    pub(crate) fn confirm(
        &mut self,
        origin: Origin,
        workspace: &OwnedLinkWorkspace,
        presented: Option<&ProfileCapability>,
        challenge: &Challenge,
        clock: impl Fn() -> Instant,
        adapter: &mut (impl ReviewedAdapter + ?Sized),
    ) -> Result<(), Rejection> {
        let approval_until = self.review(origin, challenge, clock())?;
        // Burn this exact approval before ownership checks or any callback.
        // Other sessions, stale generations, and non-foreground events
        // already returned above and cannot destroy a newer approval.
        self.state = State::Idle;
        self.verify_profile(workspace, presented)?;
        if clock() >= approval_until {
            return Err(Rejection::Expired);
        }
        let validated = adapter.validate(challenge.0.generation)?;
        self.verify_profile(workspace, presented)?;
        let now = clock();
        if now >= approval_until {
            return Err(Rejection::Expired);
        }
        let until = now.checked_add(START_LIMIT).ok_or(Rejection::Unavailable)?;
        adapter.submit(validated)?;
        if clock() >= until {
            return Err(Rejection::Expired);
        }
        self.state = State::Starting {
            scope: challenge.0,
            until,
        };
        Ok(())
    }

    pub(crate) fn accept_refusal(
        &mut self,
        challenge: &Challenge,
        generation: AttemptGeneration,
        now: Instant,
    ) -> Result<(), Rejection> {
        if self.expire(now) {
            return Err(Rejection::Expired);
        }
        match self.state {
            State::Starting { scope, .. }
                if scope == challenge.0 && generation == scope.generation =>
            {
                self.state = State::Idle;
                Ok(())
            }
            _ => Err(Rejection::Stale),
        }
    }

    #[cfg(test)]
    fn fail_start(&mut self, challenge: &Challenge) -> Result<(), Rejection> {
        match self.state {
            State::Starting { scope, .. } if scope == challenge.0 => {
                self.state = State::Idle;
                Ok(())
            }
            _ => Err(Rejection::Stale),
        }
    }

    pub(crate) fn close(&mut self) {
        self.state = State::Disabled;
        self.profile = None;
        self.window = None;
    }
}

#[cfg(test)]
mod tests;
