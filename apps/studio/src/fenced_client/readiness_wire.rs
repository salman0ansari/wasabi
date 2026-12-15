//! Exact framing for the optional, separately pinned closed preflight host.
use std::time::{Duration, Instant};

use crate::link_consent::AttemptGeneration;

use super::Error;

pub(super) const NAME: &str = "wasabi-closed-link-preflight-host";
pub(super) const READY: &[u8] = b"WASABI_FIXTURE_PREFLIGHT_V1 READY\n";
pub(super) const STOP: &[u8] = b"WASABI_FIXTURE_PREFLIGHT_V1 STOP\n";
pub(super) const STOPPED: &[u8] = b"WASABI_FIXTURE_PREFLIGHT_V1 STOPPED\n";
pub(super) const MAX_RESPONSE: usize = 82;
const DEADLINE: Duration = Duration::from_secs(2);

pub(super) fn request(generation: AttemptGeneration) -> String {
    format!(
        "WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT {}\n",
        generation.get()
    )
}

pub(super) struct Reply {
    generation: AttemptGeneration,
    bytes: String,
    matched: usize,
    until: Instant,
}
impl Reply {
    pub(super) fn new(generation: AttemptGeneration, now: Instant) -> Self {
        Self {
            generation,
            bytes: format!(
                "WASABI_FIXTURE_PREFLIGHT_V1 RESULT {} NO_SOCKET_OR_LOGIN DENIED\n",
                generation.get()
            ),
            matched: 0,
            until: now + DEADLINE,
        }
    }

    pub(super) fn feed(
        &mut self,
        fragment: Option<&[u8]>,
        now: Instant,
    ) -> Result<Option<AttemptGeneration>, Error> {
        if now >= self.until {
            return Err(Error::Timeout);
        }
        let Some(fragment) = fragment else {
            return Ok(None);
        };
        let end = self.matched + fragment.len();
        if fragment.is_empty() || self.bytes.as_bytes().get(self.matched..end) != Some(fragment) {
            return Err(Error::Protocol);
        }
        self.matched = end;
        Ok((end == self.bytes.len()).then_some(self.generation))
    }
}
