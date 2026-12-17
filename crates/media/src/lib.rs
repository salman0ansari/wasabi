#![forbid(unsafe_code)]
//! Pure preflight and transfer evidence for local media. This crate owns no
//! files, connections, codecs, key material, UI, or message delivery state.

use std::num::NonZeroU64;
use wasabi_domain::{OperationId, Scope};

pub mod decoder_receipt;

/// Existing domain chat and operation IDs plus a bounded child ordinal. This
/// is local intent identity, never a file path, provider ID, or media locator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    scope: Scope,
    operation: OperationId,
    part: u8,
}

impl Binding {
    pub fn new(scope: Scope, operation: OperationId, part: u8) -> Option<Self> {
        (part < 32).then_some(Self {
            scope,
            operation,
            part,
        })
    }

    pub fn scope(self) -> Scope {
        self.scope
    }
    pub fn operation(self) -> OperationId {
        self.operation
    }
    pub fn part(self) -> u8 {
        self.part
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restrictions {
    Ordinary,
    ViewOnce,
    Expiring,
    AdvancedPrivacy,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Unlocked,
    Locked,
    Unknown,
}

/// Fresh account coordinator snapshot. The policy revision changes on every
/// access/privacy transition, even a move back to the previous visible state.
#[derive(Clone, Copy, Debug)]
pub struct Authority {
    pub scope: Scope,
    pub policy_revision: NonZeroU64,
    pub access: Access,
    pub restrictions: Restrictions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The user selected held, local input for this exact operation.
    LocalSelection,
    /// The local vault has a verified original received asset, not a locator.
    ReceivedOriginal,
    /// An already encrypted staged draft, not a user export source.
    VaultDraft,
    /// User export is not an app cache or standing staging authority.
    ExportedCopy,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// No decoding, sniffing beyond the opaque bytes, or rendering permitted.
    Document,
    Image {
        width: u32,
        height: u32,
    },
    Pcm {
        hz: u32,
        channels: u8,
        duration_ms: u32,
    },
    Video {
        width: u32,
        height: u32,
        fps: u8,
        duration_ms: u32,
    },
    Unknown,
}

/// Metadata is not authorization or a statement that the compressed input is
/// safe. The isolated decoder must independently enforce returned limits.
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub shape: Shape,
    pub encoded_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeLimits {
    pub frame_bytes: u64,
    pub max_frames: u64,
    pub total_bytes: u64,
}

const KIB: u64 = 1024;
const MIB: u64 = KIB * KIB;
const MAX_REVIEW_MS: u64 = 30_000;
const MAX_IMAGE_SIDE: u32 = 4096;
const MAX_VIDEO_SIDE: u32 = 1920;
const MAX_FRAME_BYTES: u64 = 16 * MIB;
const MAX_VIDEO_TOTAL: u64 = 512 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    WrongScope,
    StaleAuthority,
    Restricted,
    Expired,
    WrongOrigin,
    BadShape,
    Limit,
    UnexpectedEvidence,
    UploadUnavailable,
    AlreadyClaimed,
}

impl Spec {
    fn checked(self) -> Result<Option<DecodeLimits>, Refusal> {
        use Refusal::{BadShape, Limit};
        if self.encoded_bytes == 0 {
            return Err(Limit);
        }
        let dimensions = |w: u32, h: u32, max: u32| {
            if !(1..=max).contains(&w) || !(1..=max).contains(&h) {
                return Err(BadShape);
            }
            let rgba = u64::from(w)
                .checked_mul(u64::from(h))
                .and_then(|n| n.checked_mul(4))
                .filter(|size| *size <= MAX_FRAME_BYTES)
                .ok_or(Limit)?;
            Ok(rgba)
        };
        let rounded_frames = |per_second: u64, millis: u32| {
            per_second
                .checked_mul(u64::from(millis))
                .and_then(|n| n.checked_add(999))
                .map(|n| n / 1000)
                .ok_or(Limit)
        };
        let (encoded_limit, decode) = match self.shape {
            Shape::Unknown => return Err(BadShape),
            Shape::Document => (16 * MIB, None),
            Shape::Image { width, height } => {
                let frame = dimensions(width, height, MAX_IMAGE_SIDE)?;
                (
                    8 * MIB,
                    Some(DecodeLimits {
                        frame_bytes: frame,
                        max_frames: 1,
                        total_bytes: frame,
                    }),
                )
            }
            Shape::Pcm {
                hz,
                channels,
                duration_ms,
            } => {
                if ![8_000, 12_000, 16_000, 24_000, 48_000].contains(&hz)
                    || !(1..=2).contains(&channels)
                    || !(1..=120_000).contains(&duration_ms)
                {
                    return Err(BadShape);
                }
                let frames = rounded_frames(u64::from(hz), duration_ms)?;
                let stride = u64::from(channels) * 2;
                let bytes = frames.checked_mul(stride).ok_or(Limit)?;
                (
                    8 * MIB,
                    Some(DecodeLimits {
                        frame_bytes: stride,
                        max_frames: frames,
                        total_bytes: bytes,
                    }),
                )
            }
            Shape::Video {
                width,
                height,
                fps,
                duration_ms,
            } => {
                if !(1..=30).contains(&fps) || !(1..=15_000).contains(&duration_ms) {
                    return Err(BadShape);
                }
                let frame = dimensions(width, height, MAX_VIDEO_SIDE)?;
                let frames = rounded_frames(u64::from(fps), duration_ms)?;
                let total = frame
                    .checked_mul(frames)
                    .filter(|size| *size <= MAX_VIDEO_TOTAL)
                    .ok_or(Limit)?;
                (
                    16 * MIB,
                    Some(DecodeLimits {
                        frame_bytes: frame,
                        max_frames: frames,
                        total_bytes: total,
                    }),
                )
            }
        };
        if self.encoded_bytes > encoded_limit {
            return Err(Limit);
        }
        Ok(decode)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ReviewedRequest {
    pub binding: Binding,
    pub origin: Origin,
    pub spec: Spec,
    /// An app monotonic/boottime deadline, never a wall-clock timestamp.
    pub until_ms: u64,
}

#[derive(Debug)]
struct Permit {
    binding: Binding,
    policy_revision: NonZeroU64,
    encoded_bytes: u64,
    // This deadline authorizes this particular local copy/decode/export,
    // not the lifetime of content already committed to the encrypted vault.
    review_at_ms: u64,
    until_ms: u64,
}

fn check_authority(
    binding: Binding,
    revision: NonZeroU64,
    current: Authority,
) -> Result<(), Refusal> {
    if current.scope != binding.scope {
        return Err(Refusal::WrongScope);
    }
    if current.policy_revision != revision {
        return Err(Refusal::StaleAuthority);
    }
    if current.access != Access::Unlocked || current.restrictions != Restrictions::Ordinary {
        return Err(Refusal::Restricted);
    }
    Ok(())
}

impl Permit {
    fn issue(
        request: ReviewedRequest,
        authority: Authority,
        now_ms: u64,
    ) -> Result<(Self, Option<DecodeLimits>), Refusal> {
        check_authority(request.binding, authority.policy_revision, authority)?;
        if !request
            .until_ms
            .checked_sub(now_ms)
            .is_some_and(|n| (1..=MAX_REVIEW_MS).contains(&n))
        {
            return Err(Refusal::Expired);
        }
        let limits = request.spec.checked()?;
        Ok((
            Self {
                binding: request.binding,
                policy_revision: authority.policy_revision,
                encoded_bytes: request.spec.encoded_bytes,
                review_at_ms: now_ms,
                until_ms: request.until_ms,
            },
            limits,
        ))
    }

    fn check(&self, exact: Binding, current: Authority, now_ms: u64) -> Result<(), Refusal> {
        if exact != self.binding {
            return Err(Refusal::WrongScope);
        }
        check_authority(self.binding, self.policy_revision, current)?;
        if !(self.review_at_ms..self.until_ms).contains(&now_ms) {
            return Err(Refusal::Expired);
        }
        Ok(())
    }
}

pub struct DraftPlan(Permit);

impl DraftPlan {
    pub fn review(
        request: ReviewedRequest,
        current: Authority,
        now_ms: u64,
    ) -> Result<Self, Refusal> {
        if request.origin != Origin::LocalSelection {
            return Err(Refusal::WrongOrigin);
        }
        Permit::issue(request, current, now_ms).map(|(permit, _)| Self(permit))
    }

    /// Call before copying immutable bytes into the account's encrypted vault.
    pub fn allows_copy(
        &self,
        exact: Binding,
        current: Authority,
        now_ms: u64,
    ) -> Result<u64, Refusal> {
        self.0.check(exact, current, now_ms)?;
        Ok(self.0.encoded_bytes)
    }

    /// A trusted storage adapter reports the committed object. The type is
    /// not encryption proof against an untrusted adapter or arbitrary bytes.
    pub fn record_encrypted_commit(
        self,
        evidence: ReportedVaultCommit,
        current: Authority,
        now_ms: u64,
    ) -> Result<Staged, Refusal> {
        self.0.check(self.0.binding, current, now_ms)?;
        if evidence.binding != self.0.binding
            || evidence.policy_revision != self.0.policy_revision
            || evidence.verified_bytes != self.0.encoded_bytes
        {
            return Err(Refusal::UnexpectedEvidence);
        }
        Ok(Staged {
            binding: evidence.binding,
            policy_revision: evidence.policy_revision,
            artifact: evidence.artifact,
            bytes: evidence.verified_bytes,
        })
    }
}

pub struct PreviewPlan {
    permit: Permit,
    limits: DecodeLimits,
    origin: Origin,
    shape: Shape,
}

impl PreviewPlan {
    pub fn review(
        request: ReviewedRequest,
        current: Authority,
        now_ms: u64,
    ) -> Result<Self, Refusal> {
        if !matches!(
            request.origin,
            Origin::LocalSelection | Origin::ReceivedOriginal
        ) {
            return Err(Refusal::WrongOrigin);
        }
        let (permit, limits) = Permit::issue(request, current, now_ms)?;
        Ok(Self {
            permit,
            limits: limits.ok_or(Refusal::BadShape)?,
            origin: request.origin,
            shape: request.spec.shape,
        })
    }

    /// Recheck before scheduling a decoder or accepting a late preview. This
    /// permits bounded transient display, not cache, export or upload.
    pub fn decode_limits(
        &self,
        exact: Binding,
        current: Authority,
        now_ms: u64,
    ) -> Result<DecodeLimits, Refusal> {
        self.permit.check(exact, current, now_ms)?;
        Ok(self.limits)
    }
}

pub struct ExportPlan(Permit);

impl ExportPlan {
    pub fn review(
        request: ReviewedRequest,
        current: Authority,
        now_ms: u64,
    ) -> Result<Self, Refusal> {
        if request.origin != Origin::ReceivedOriginal {
            return Err(Refusal::WrongOrigin);
        }
        Permit::issue(request, current, now_ms).map(|(permit, _)| Self(permit))
    }

    /// Limit for a later explicitly chosen, no-clobber local write. The media
    /// crate accepts no paths and cannot perform or report an export.
    pub fn new_copy_limit(
        self,
        exact: Binding,
        current: Authority,
        now_ms: u64,
    ) -> Result<u64, Refusal> {
        self.0.check(exact, current, now_ms)?;
        Ok(self.0.encoded_bytes)
    }
}

/// Opaque commitment supplied by the vault. This module neither computes a
/// digest nor claims that an arbitrary caller-chosen digest is authenticated.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ArtifactCommitment([u8; 32]);

impl ArtifactCommitment {
    pub fn new(value: [u8; 32]) -> Option<Self> {
        (value != [0; 32]).then_some(Self(value))
    }
}

pub struct ReportedVaultCommit {
    pub binding: Binding,
    pub policy_revision: NonZeroU64,
    pub artifact: ArtifactCommitment,
    pub verified_bytes: u64,
}

pub struct Staged {
    binding: Binding,
    policy_revision: NonZeroU64,
    artifact: ArtifactCommitment,
    bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadCapability {
    Unavailable,
    /// Test-only or independently qualified exact one-body provider contract.
    ProvenOneBody,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferState {
    Staged,
    Dispatching,
    AwaitingEvidence,
    NotStarted,
    Unknown,
    Uploaded,
}

/// Single-use in-memory upload review issued separately from draft staging.
/// Persisting an authorized outbox action remains the coordinator's job.
pub struct UploadReview {
    binding: Binding,
    artifact: ArtifactCommitment,
    policy_revision: NonZeroU64,
    reviewed_ms: u64,
    until_ms: u64,
}

/// Emitted only by a trusted transport adapter from the exact accepted upload,
/// never from a timeout, error text, pathname, or UI-predicted success.
pub struct UploadAcceptance {
    pub binding: Binding,
    pub artifact: ArtifactCommitment,
}

pub enum UploadObservation {
    ProvenNotStarted,
    HandedOff,
    Unknown,
    Accepted(UploadAcceptance),
}

/// A media upload cannot transition the message outbox, synthesize a tick or
/// assert receipt/read/delivery. It supplies at most a separately authorized
/// exact attachment fact for the message-layer coordinator.
pub struct Transfer {
    staged: Staged,
    state: TransferState,
}

impl From<Staged> for Transfer {
    fn from(staged: Staged) -> Self {
        Self {
            staged,
            state: TransferState::Staged,
        }
    }
}

impl Transfer {
    pub fn state(&self) -> TransferState {
        self.state
    }
    pub fn exact_encoded_bytes(&self) -> u64 {
        self.staged.bytes
    }

    /// The application coordinator calls this only for a distinct explicit
    /// Send intent. A local file review/staging receipt is never this consent.
    pub fn review_upload(
        &self,
        exact: Binding,
        reviewed_artifact: ArtifactCommitment,
        current: Authority,
        now_ms: u64,
        until_ms: u64,
    ) -> Result<UploadReview, Refusal> {
        check_authority(self.staged.binding, self.staged.policy_revision, current)?;
        if self.state != TransferState::Staged {
            return Err(Refusal::AlreadyClaimed);
        }
        if exact != self.staged.binding || reviewed_artifact != self.staged.artifact {
            return Err(Refusal::UnexpectedEvidence);
        }
        if !until_ms
            .checked_sub(now_ms)
            .is_some_and(|n| (1..=MAX_REVIEW_MS).contains(&n))
        {
            return Err(Refusal::Expired);
        }
        Ok(UploadReview {
            binding: exact,
            artifact: reviewed_artifact,
            policy_revision: current.policy_revision,
            reviewed_ms: now_ms,
            until_ms,
        })
    }

    pub fn claim(
        &mut self,
        review: UploadReview,
        current: Authority,
        now_ms: u64,
        cap: UploadCapability,
    ) -> Result<(), Refusal> {
        check_authority(self.staged.binding, self.staged.policy_revision, current)?;
        if self.state != TransferState::Staged {
            return Err(Refusal::AlreadyClaimed);
        }
        if review.binding != self.staged.binding || review.artifact != self.staged.artifact {
            return Err(Refusal::UnexpectedEvidence);
        }
        if review.policy_revision != current.policy_revision {
            return Err(Refusal::StaleAuthority);
        }
        if !(review.reviewed_ms..review.until_ms).contains(&now_ms) {
            return Err(Refusal::Expired);
        }
        if cap != UploadCapability::ProvenOneBody {
            return Err(Refusal::UploadUnavailable);
        }
        self.state = TransferState::Dispatching;
        Ok(())
    }

    pub fn interrupted(&mut self) {
        if matches!(
            self.state,
            TransferState::Dispatching | TransferState::AwaitingEvidence
        ) {
            self.state = TransferState::Unknown;
        }
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        current: Authority,
        observation: UploadObservation,
    ) -> Result<(), Refusal> {
        use TransferState::*;
        if binding != self.staged.binding {
            return Err(Refusal::UnexpectedEvidence);
        }
        check_authority(self.staged.binding, self.staged.policy_revision, current)?;
        self.state = match (self.state, observation) {
            (Dispatching, UploadObservation::ProvenNotStarted) => NotStarted,
            (Dispatching | AwaitingEvidence, UploadObservation::HandedOff) => AwaitingEvidence,
            (Dispatching | AwaitingEvidence | Unknown, UploadObservation::Unknown)
            | (Unknown, UploadObservation::HandedOff) => Unknown,
            (Uploaded, UploadObservation::HandedOff | UploadObservation::Unknown) => Uploaded,
            (NotStarted, UploadObservation::ProvenNotStarted) => NotStarted,
            (
                Dispatching | AwaitingEvidence | Unknown | Uploaded,
                UploadObservation::Accepted(a),
            ) if a.binding == self.staged.binding && a.artifact == self.staged.artifact => Uploaded,
            _ => return Err(Refusal::UnexpectedEvidence),
        };
        Ok(())
    }

    pub fn uploaded_for(&self, exact: Binding, current: Authority) -> bool {
        self.state == TransferState::Uploaded
            && self.staged.binding == exact
            && check_authority(self.staged.binding, self.staged.policy_revision, current).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasabi_domain::{AccountId, ChatId, LinkGeneration};

    fn scope(account: u8, generation: u64, chat: u8) -> Scope {
        Scope {
            account: AccountId::new([account; 16]).unwrap(),
            generation: LinkGeneration::new(generation).unwrap(),
            chat: ChatId::new([chat; 16]).unwrap(),
        }
    }

    fn binding(scope: Scope, operation: u8, part: u8) -> Binding {
        Binding::new(scope, OperationId::new([operation; 16]).unwrap(), part).unwrap()
    }

    fn authority() -> Authority {
        Authority {
            scope: scope(1, 1, 2),
            policy_revision: NonZeroU64::new(1).unwrap(),
            access: Access::Unlocked,
            restrictions: Restrictions::Ordinary,
        }
    }

    fn req(origin: Origin) -> ReviewedRequest {
        ReviewedRequest {
            origin,
            binding: binding(authority().scope, 3, 0),
            spec: Spec {
                shape: Shape::Image {
                    width: 640,
                    height: 480,
                },
                encoded_bytes: 100,
            },
            until_ms: 30_001,
        }
    }

    fn commit() -> ReportedVaultCommit {
        ReportedVaultCommit {
            binding: req(Origin::LocalSelection).binding,
            policy_revision: authority().policy_revision,
            artifact: ArtifactCommitment::new([4; 32]).unwrap(),
            verified_bytes: 100,
        }
    }

    fn receipt() -> UploadAcceptance {
        UploadAcceptance {
            binding: commit().binding,
            artifact: commit().artifact,
        }
    }

    fn stage() -> Transfer {
        DraftPlan::review(req(Origin::LocalSelection), authority(), 1)
            .unwrap()
            .record_encrypted_commit(commit(), authority(), 2)
            .unwrap()
            .into()
    }

    fn reviewed(transfer: &Transfer) -> UploadReview {
        transfer
            .review_upload(commit().binding, commit().artifact, authority(), 2, 28)
            .unwrap()
    }

    fn claim(transfer: &mut Transfer) {
        let review = reviewed(transfer);
        transfer
            .claim(review, authority(), 3, UploadCapability::ProvenOneBody)
            .unwrap()
    }

    #[test]
    fn distinct_origins_never_grant_a_different_purpose() {
        for origin in [
            Origin::LocalSelection,
            Origin::ReceivedOriginal,
            Origin::VaultDraft,
            Origin::ExportedCopy,
            Origin::Unknown,
        ] {
            assert_eq!(
                DraftPlan::review(req(origin), authority(), 1).is_ok(),
                origin == Origin::LocalSelection
            );
            assert_eq!(
                PreviewPlan::review(req(origin), authority(), 1).is_ok(),
                matches!(origin, Origin::LocalSelection | Origin::ReceivedOriginal)
            );
            assert_eq!(
                ExportPlan::review(req(origin), authority(), 1).is_ok(),
                origin == Origin::ReceivedOriginal
            );
        }
    }

    #[test]
    fn stale_or_restricted_context_cannot_copy_decode_or_export() {
        for policy in [
            Restrictions::ViewOnce,
            Restrictions::Expiring,
            Restrictions::AdvancedPrivacy,
            Restrictions::Unknown,
        ] {
            let current = Authority {
                restrictions: policy,
                ..authority()
            };
            assert!(DraftPlan::review(req(Origin::LocalSelection), current, 1).is_err());
            assert!(PreviewPlan::review(req(Origin::ReceivedOriginal), current, 1).is_err());
            assert!(ExportPlan::review(req(Origin::ReceivedOriginal), current, 1).is_err());
        }
        let draft = DraftPlan::review(req(Origin::LocalSelection), authority(), 1).unwrap();
        for current in [
            Authority {
                scope: scope(5, 1, 2),
                ..authority()
            },
            Authority {
                scope: scope(1, 8, 2),
                ..authority()
            },
            Authority {
                scope: scope(1, 1, 9),
                ..authority()
            },
            Authority {
                access: Access::Unknown,
                ..authority()
            },
            Authority {
                access: Access::Locked,
                ..authority()
            },
            Authority {
                policy_revision: NonZeroU64::new(3).unwrap(),
                ..authority()
            },
        ] {
            assert!(draft.allows_copy(commit().binding, current, 5).is_err());
        }
        assert_eq!(
            draft.allows_copy(commit().binding, authority(), 0),
            Err(Refusal::Expired)
        );
        assert_eq!(
            draft.allows_copy(commit().binding, authority(), 30_001),
            Err(Refusal::Expired)
        );
        assert_eq!(
            draft.allows_copy(commit().binding, authority(), 30_000),
            Ok(100)
        );
        let req = ReviewedRequest {
            until_ms: 30_002,
            ..req(Origin::LocalSelection)
        };
        assert!(DraftPlan::review(req, authority(), 1).is_err());
    }

    #[test]
    fn conservative_shape_limits_and_opaque_documents() {
        for shape in [
            Shape::Unknown,
            Shape::Image {
                width: u32::MAX,
                height: 100,
            },
            Shape::Image {
                width: 4096,
                height: 4096,
            },
            Shape::Pcm {
                hz: 192_000,
                channels: 2,
                duration_ms: 1,
            },
            Shape::Pcm {
                hz: 48_000,
                channels: 0,
                duration_ms: 1,
            },
            Shape::Video {
                width: 1920,
                height: 1080,
                fps: 30,
                duration_ms: 15_000,
            },
        ] {
            assert!(
                Spec {
                    shape,
                    encoded_bytes: 1
                }
                .checked()
                .is_err()
            );
        }
        assert!(
            Spec {
                shape: Shape::Document,
                encoded_bytes: 16 * MIB + 1
            }
            .checked()
            .is_err()
        );
        assert!(
            Spec {
                shape: Shape::Document,
                encoded_bytes: 0
            }
            .checked()
            .is_err()
        );
        let document = ReviewedRequest {
            spec: Spec {
                shape: Shape::Document,
                encoded_bytes: 1,
            },
            ..req(Origin::ReceivedOriginal)
        };
        assert!(PreviewPlan::review(document, authority(), 1).is_err());
        assert_eq!(
            ExportPlan::review(document, authority(), 1)
                .unwrap()
                .new_copy_limit(document.binding, authority(), 2),
            Ok(1)
        );
        assert_eq!(
            Spec {
                shape: Shape::Pcm {
                    hz: 48_000,
                    channels: 2,
                    duration_ms: 1
                },
                encoded_bytes: 1
            }
            .checked()
            .unwrap()
            .unwrap()
            .total_bytes,
            192
        );
    }

    #[test]
    fn copy_preview_and_export_reject_retargeted_same_scope() {
        let original = req(Origin::LocalSelection);
        let received = req(Origin::ReceivedOriginal);
        let different = binding(authority().scope, 3, 1);
        let draft = DraftPlan::review(original, authority(), 1).unwrap();
        let preview = PreviewPlan::review(received, authority(), 1).unwrap();
        let export = ExportPlan::review(received, authority(), 1).unwrap();
        assert_eq!(
            draft.allows_copy(different, authority(), 2),
            Err(Refusal::WrongScope)
        );
        assert_eq!(
            preview.decode_limits(different, authority(), 2),
            Err(Refusal::WrongScope)
        );
        assert_eq!(
            export.new_copy_limit(different, authority(), 2),
            Err(Refusal::WrongScope)
        );
        assert_eq!(
            preview
                .decode_limits(received.binding, authority(), 2)
                .unwrap()
                .frame_bytes,
            640 * 480 * 4
        );
    }

    #[test]
    fn cannot_mint_staged_from_wrong_commit_or_review_epoch() {
        for evidence in [
            ReportedVaultCommit {
                verified_bytes: 101,
                ..commit()
            },
            ReportedVaultCommit {
                binding: binding(authority().scope, 4, 0),
                ..commit()
            },
            ReportedVaultCommit {
                binding: binding(authority().scope, 3, 1),
                ..commit()
            },
            ReportedVaultCommit {
                policy_revision: NonZeroU64::new(2).unwrap(),
                ..commit()
            },
        ] {
            assert!(
                DraftPlan::review(req(Origin::LocalSelection), authority(), 1)
                    .unwrap()
                    .record_encrypted_commit(evidence, authority(), 2)
                    .is_err()
            );
        }
        assert_eq!(stage().state(), TransferState::Staged);
        assert_eq!(stage().exact_encoded_bytes(), 100);
    }

    #[test]
    fn held_upload_capability_cannot_start_and_handoff_is_not_uploaded() {
        let mut transfer = stage();
        let review = reviewed(&transfer);
        assert_eq!(
            transfer.claim(review, authority(), 3, UploadCapability::Unavailable),
            Err(Refusal::UploadUnavailable)
        );
        assert_eq!(transfer.state(), TransferState::Staged);
        claim(&mut transfer);
        transfer
            .observe(commit().binding, authority(), UploadObservation::HandedOff)
            .unwrap();
        assert_eq!(transfer.state(), TransferState::AwaitingEvidence);
        assert!(!transfer.uploaded_for(commit().binding, authority()));
    }

    #[test]
    fn upload_requires_exact_live_separately_reviewed_artifact() {
        let mut transfer = stage();
        let key = commit().binding;
        let other = ArtifactCommitment::new([99; 32]).unwrap();
        assert!(matches!(
            transfer.review_upload(key, other, authority(), 2, 28),
            Err(Refusal::UnexpectedEvidence)
        ));
        assert!(matches!(
            transfer.review_upload(key, commit().artifact, authority(), 2, 30_003),
            Err(Refusal::Expired)
        ));
        let review = reviewed(&transfer);
        assert_eq!(
            transfer.claim(review, authority(), 28, UploadCapability::ProvenOneBody),
            Err(Refusal::Expired)
        );
        let review = reviewed(&transfer);
        let stale = Authority {
            policy_revision: NonZeroU64::new(2).unwrap(),
            ..authority()
        };
        assert_eq!(
            transfer.claim(review, stale, 5, UploadCapability::ProvenOneBody),
            Err(Refusal::StaleAuthority)
        );
        assert_eq!(transfer.state(), TransferState::Staged);
    }

    #[test]
    fn interruption_never_reclaims_and_only_exact_acceptance_reconciles() {
        let mut transfer = stage();
        claim(&mut transfer);
        transfer.interrupted();
        let key = commit().binding;
        assert_eq!(transfer.state(), TransferState::Unknown);
        assert!(matches!(
            transfer.review_upload(key, commit().artifact, authority(), 2, 28),
            Err(Refusal::AlreadyClaimed)
        ));
        assert_eq!(
            transfer.observe(key, authority(), UploadObservation::ProvenNotStarted),
            Err(Refusal::UnexpectedEvidence)
        );
        let wrong = UploadAcceptance {
            artifact: ArtifactCommitment::new([5; 32]).unwrap(),
            ..receipt()
        };
        assert_eq!(
            transfer.observe(key, authority(), UploadObservation::Accepted(wrong)),
            Err(Refusal::UnexpectedEvidence)
        );
        assert!(
            transfer
                .observe(key, authority(), UploadObservation::Accepted(receipt()))
                .is_ok()
        );
        assert!(transfer.uploaded_for(key, authority()));
        assert!(!transfer.uploaded_for(binding(authority().scope, 3, 1), authority()));
        assert!(!transfer.uploaded_for(
            key,
            Authority {
                access: Access::Locked,
                ..authority()
            }
        ));
        transfer.interrupted();
        assert!(transfer.uploaded_for(key, authority()));
    }

    #[test]
    fn proven_pre_handoff_refusal_does_not_replay_automatically() {
        let mut transfer = stage();
        claim(&mut transfer);
        let key = commit().binding;
        transfer
            .observe(key, authority(), UploadObservation::ProvenNotStarted)
            .unwrap();
        assert_eq!(transfer.state(), TransferState::NotStarted);
        assert!(matches!(
            transfer.review_upload(key, commit().artifact, authority(), 2, 28),
            Err(Refusal::AlreadyClaimed)
        ));
        assert!(
            transfer
                .observe(key, authority(), UploadObservation::Accepted(receipt()))
                .is_err()
        );
    }
}
