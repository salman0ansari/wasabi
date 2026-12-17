//! Inert receipt validation for the standalone bounded PNG process. This
//! module does not authorize a process, return pixels, or attest isolation.

use std::num::NonZeroU64;

use crate::{ArtifactCommitment, Authority, Binding, Origin, PreviewPlan, Refusal, Shape};

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const MAX_ENCODED: usize = 4 * 1024 * 1024;
const MAX_RGBA: usize = 4 * 1024 * 1024;
const MAX_SIDE: u32 = 1024;
const REPLY_HEADER_BYTES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewProcessAvailability {
    BlockedUntilIsolatedLauncherQualified,
}

/// The headless development process is not a production sandbox.
pub const fn preview_process_availability() -> PreviewProcessAvailability {
    PreviewProcessAvailability::BlockedUntilIsolatedLauncherQualified
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AttachmentIdentity {
    pub binding: Binding,
    pub origin: Origin,
    pub commitment: ArtifactCommitment,
}

/// Emitted by a trusted holder for the already-owned immutable bytes.
/// The commitment is opaque; this module does not compute or authenticate it.
pub struct ReportedHeldPng {
    identity: AttachmentIdentity,
    bytes: Vec<u8>,
}

impl ReportedHeldPng {
    pub fn from_trusted_holder(identity: AttachmentIdentity, bytes: Vec<u8>) -> Self {
        Self { identity, bytes }
    }
}

/// An app-allocated one-shot issue number binds the trusted broker's channel
/// association; the child wire itself does not carry or authenticate it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DecodeIssue {
    pub attachment: AttachmentIdentity,
    pub sequence: NonZeroU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptRefusal {
    Unavailable,
    Review(Refusal),
    WrongAttachment,
    BadImageShape,
    InputLimit,
    IncompleteChild,
    WrongIssue,
    InvalidFrame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildEnd {
    ExitZeroAndObservedEof,
    Unconfirmed,
}

/// The future trusted launcher must associate exactly one child and exact
/// pipes with this issue; arbitrary returned bytes cannot fabricate that
/// association. This is scope/evidence input, not an isolation certificate.
pub struct ReportedChildReceipt<'a> {
    pub issue: DecodeIssue,
    pub end: ChildEnd,
    pub frame: &'a [u8],
}

/// Inert geometry only; explicitly no pixels, preview lease, or cache handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InertRasterLayout {
    pub width: u32,
    pub height: u32,
    pub stride_bytes: usize,
    pub rgba_bytes: usize,
}

pub struct PreparedPng {
    plan: PreviewPlan,
    frozen: DecodeIssue,
    layout: InertRasterLayout,
    held: ReportedHeldPng,
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn inspected_png_header(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 33
        || bytes.get(..8)? != PNG_MAGIC
        || u32_at(bytes, 8)? != 13
        || bytes.get(12..16)? != b"IHDR"
        || bytes
            .get(24..29)
            .is_none_or(|b| b[0] != 8 || !matches!(b[1], 2 | 6) || b[2..] != [0, 0, 0])
    {
        return None;
    }
    Some((u32_at(bytes, 16)?, u32_at(bytes, 20)?))
}

impl PreparedPng {
    pub fn bind(
        plan: PreviewPlan,
        frozen: DecodeIssue,
        held: ReportedHeldPng,
        current: Authority,
        now_ms: u64,
    ) -> Result<Self, ReceiptRefusal> {
        let limits = plan
            .decode_limits(frozen.attachment.binding, current, now_ms)
            .map_err(ReceiptRefusal::Review)?;
        if frozen.attachment != held.identity || plan.origin != held.identity.origin {
            return Err(ReceiptRefusal::WrongAttachment);
        }
        let Shape::Image { width, height } = plan.shape else {
            return Err(ReceiptRefusal::BadImageShape);
        };
        if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
            return Err(ReceiptRefusal::BadImageShape);
        }
        let stride_bytes = (width as usize)
            .checked_mul(4)
            .ok_or(ReceiptRefusal::BadImageShape)?;
        let rgba_bytes = stride_bytes
            .checked_mul(height as usize)
            .filter(|n| *n <= MAX_RGBA)
            .ok_or(ReceiptRefusal::BadImageShape)?;
        if limits.max_frames != 1
            || limits.frame_bytes != rgba_bytes as u64
            || limits.total_bytes != rgba_bytes as u64
        {
            return Err(ReceiptRefusal::BadImageShape);
        }
        if !(1..=MAX_ENCODED).contains(&held.bytes.len())
            || held.bytes.len() as u64 != plan.permit.encoded_bytes
        {
            return Err(ReceiptRefusal::InputLimit);
        }
        if inspected_png_header(&held.bytes) != Some((width, height)) {
            return Err(ReceiptRefusal::BadImageShape);
        }
        Ok(Self {
            plan,
            frozen,
            layout: InertRasterLayout {
                width,
                height,
                stride_bytes,
                rgba_bytes,
            },
            held,
        })
    }

    pub fn candidate_encoded_len(&self) -> usize {
        self.held.bytes.len()
    }

    /// No production method makes the held bytes available to a child. The
    /// capability remains closed even if a synthetic receipt is well formed.
    pub fn authorize_process_launch(&self) -> Result<(), ReceiptRefusal> {
        Err(ReceiptRefusal::Unavailable)
    }

    /// Consumes the prepared selection even on failure. Only an exact clean
    /// response can yield shape evidence; pixels never leave this seam.
    pub fn inspect_receipt(
        self,
        receipt: ReportedChildReceipt<'_>,
        current: Authority,
        now_ms: u64,
    ) -> Result<InertRasterLayout, ReceiptRefusal> {
        self.plan
            .decode_limits(self.frozen.attachment.binding, current, now_ms)
            .map_err(ReceiptRefusal::Review)?;
        if receipt.issue != self.frozen {
            return Err(ReceiptRefusal::WrongIssue);
        }
        if receipt.end != ChildEnd::ExitZeroAndObservedEof {
            return Err(ReceiptRefusal::IncompleteChild);
        }
        let frame = receipt.frame;
        let layout = self.layout;
        if REPLY_HEADER_BYTES.checked_add(layout.rgba_bytes) != Some(frame.len())
            || frame.get(..4) != Some(b"WDR1")
            || u32_at(frame, 4) != Some(layout.width)
            || u32_at(frame, 8) != Some(layout.height)
            || u32_at(frame, 12) != Some(layout.rgba_bytes as u32)
        {
            return Err(ReceiptRefusal::InvalidFrame);
        }
        Ok(layout)
    }

    // A test-only protocol construction used for the golden contract check.
    // The standalone decoder alone accepts WDP1 on a trusted isolated pipe.
    #[cfg(test)]
    fn synthetic_request_parts(&self) -> ([u8; 8], &[u8]) {
        let mut header = [0; 8];
        header[..4].copy_from_slice(b"WDP1");
        header[4..].copy_from_slice(&(self.held.bytes.len() as u32).to_be_bytes());
        (header, &self.held.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Access, Restrictions, ReviewedRequest, Spec};
    use wasabi_domain::{AccountId, ChatId, LinkGeneration, OperationId, Scope};

    fn scope(generation: u64) -> Scope {
        Scope {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(generation).unwrap(),
            chat: ChatId::new([2; 16]).unwrap(),
        }
    }

    fn authority() -> Authority {
        Authority {
            scope: scope(1),
            policy_revision: NonZeroU64::new(1).unwrap(),
            access: Access::Unlocked,
            restrictions: Restrictions::Ordinary,
        }
    }

    fn bind(part: u8) -> Binding {
        Binding::new(scope(1), OperationId::new([3; 16]).unwrap(), part).unwrap()
    }

    fn identity() -> AttachmentIdentity {
        AttachmentIdentity {
            binding: bind(0),
            origin: Origin::LocalSelection,
            commitment: ArtifactCommitment::new([4; 32]).unwrap(),
        }
    }

    fn issued() -> DecodeIssue {
        DecodeIssue {
            attachment: identity(),
            sequence: NonZeroU64::new(1).unwrap(),
        }
    }

    // Only synthetic PNG header fields are needed for the broker's preflight.
    // Full decoder acceptance (CRC/IDAT/inflation) belongs to the worker check.
    fn held_header(width: u32, height: u32, kind: u8) -> Vec<u8> {
        let mut bytes = vec![0; 33];
        bytes[..8].copy_from_slice(PNG_MAGIC);
        bytes[8..12].copy_from_slice(&13_u32.to_be_bytes());
        bytes[12..16].copy_from_slice(b"IHDR");
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        bytes[24] = 8;
        bytes[25] = kind;
        bytes
    }

    fn reviewed(shape: Shape, origin: Origin, size: usize) -> PreviewPlan {
        PreviewPlan::review(
            ReviewedRequest {
                binding: bind(0),
                origin,
                spec: Spec {
                    shape,
                    encoded_bytes: size as u64,
                },
                until_ms: 100,
            },
            authority(),
            1,
        )
        .unwrap()
    }

    fn pending() -> PreparedPng {
        let held_bytes = held_header(2, 3, 6);
        let plan = reviewed(
            Shape::Image {
                width: 2,
                height: 3,
            },
            Origin::LocalSelection,
            held_bytes.len(),
        );
        PreparedPng::bind(
            plan,
            issued(),
            ReportedHeldPng::from_trusted_holder(identity(), held_bytes),
            authority(),
            2,
        )
        .unwrap()
    }

    fn reply(width: u32, height: u32, count: u32) -> Vec<u8> {
        let mut bytes = b"WDR1".to_vec();
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&count.to_be_bytes());
        bytes.resize(REPLY_HEADER_BYTES + count as usize, 0x55);
        bytes
    }

    fn observed<'a>(frame: &'a [u8]) -> ReportedChildReceipt<'a> {
        ReportedChildReceipt {
            issue: issued(),
            end: ChildEnd::ExitZeroAndObservedEof,
            frame,
        }
    }

    #[test]
    fn exact_synthetic_framing_yields_geometry_but_never_a_launch() {
        let prepared = pending();
        assert_eq!(prepared.candidate_encoded_len(), 33);
        let (header, body) = prepared.synthetic_request_parts();
        assert_eq!(&header, b"WDP1\0\0\0!");
        assert_eq!(&body[..8], PNG_MAGIC);
        assert_eq!(
            preview_process_availability(),
            PreviewProcessAvailability::BlockedUntilIsolatedLauncherQualified
        );
        assert_eq!(
            prepared.authorize_process_launch(),
            Err(ReceiptRefusal::Unavailable)
        );
        assert_eq!(
            prepared.inspect_receipt(observed(&reply(2, 3, 24)), authority(), 3),
            Ok(InertRasterLayout {
                width: 2,
                height: 3,
                stride_bytes: 8,
                rgba_bytes: 24
            }),
        );
    }

    #[test]
    fn cannot_swap_attachment_part_origin_or_commitment() {
        let shape = Shape::Image {
            width: 2,
            height: 3,
        };
        for alt in [
            AttachmentIdentity {
                binding: bind(1),
                ..identity()
            },
            AttachmentIdentity {
                origin: Origin::ReceivedOriginal,
                ..identity()
            },
            AttachmentIdentity {
                commitment: ArtifactCommitment::new([8; 32]).unwrap(),
                ..identity()
            },
        ] {
            let bytes = held_header(2, 3, 2);
            let plan = reviewed(shape, Origin::LocalSelection, bytes.len());
            assert!(matches!(
                PreparedPng::bind(
                    plan,
                    issued(),
                    ReportedHeldPng::from_trusted_holder(alt, bytes),
                    authority(),
                    2
                ),
                Err(ReceiptRefusal::WrongAttachment)
            ));
        }
        let bytes = held_header(2, 3, 2);
        let plan = reviewed(shape, Origin::ReceivedOriginal, bytes.len());
        assert!(matches!(
            PreparedPng::bind(
                plan,
                issued(),
                ReportedHeldPng::from_trusted_holder(identity(), bytes),
                authority(),
                2
            ),
            Err(ReceiptRefusal::WrongAttachment)
        ));
    }

    #[test]
    fn mismatched_hint_color_kind_and_over_cap_refuse_before_handoff() {
        for (shape, bytes) in [
            (
                Shape::Image {
                    width: 2,
                    height: 3,
                },
                held_header(3, 2, 6),
            ),
            (
                Shape::Image {
                    width: 2,
                    height: 3,
                },
                held_header(2, 3, 0),
            ),
            (
                Shape::Image {
                    width: 1025,
                    height: 1,
                },
                held_header(1025, 1, 6),
            ),
            (
                Shape::Pcm {
                    hz: 48_000,
                    channels: 1,
                    duration_ms: 20,
                },
                held_header(2, 3, 6),
            ),
        ] {
            let plan = reviewed(shape, Origin::LocalSelection, bytes.len());
            assert!(matches!(
                PreparedPng::bind(
                    plan,
                    issued(),
                    ReportedHeldPng::from_trusted_holder(identity(), bytes),
                    authority(),
                    2
                ),
                Err(ReceiptRefusal::BadImageShape)
            ));
        }
        let mut bytes = held_header(2, 3, 6);
        bytes.resize(MAX_ENCODED + 1, 0);
        let shape = Shape::Image {
            width: 2,
            height: 3,
        };
        let plan = reviewed(shape, Origin::LocalSelection, bytes.len());
        assert!(matches!(
            PreparedPng::bind(
                plan,
                issued(),
                ReportedHeldPng::from_trusted_holder(identity(), bytes),
                authority(),
                2
            ),
            Err(ReceiptRefusal::InputLimit)
        ));
    }

    #[test]
    fn end_and_issue_have_to_match_even_when_framing_is_valid() {
        let frame = reply(2, 3, 24);
        let wrong_issue = DecodeIssue {
            sequence: NonZeroU64::new(2).unwrap(),
            ..issued()
        };
        let wrong_child = ReportedChildReceipt {
            issue: wrong_issue,
            ..observed(&frame)
        };
        assert_eq!(
            pending().inspect_receipt(wrong_child, authority(), 3),
            Err(ReceiptRefusal::WrongIssue)
        );
        let unknown_end = ReportedChildReceipt {
            end: ChildEnd::Unconfirmed,
            ..observed(&frame)
        };
        assert_eq!(
            pending().inspect_receipt(unknown_end, authority(), 3),
            Err(ReceiptRefusal::IncompleteChild)
        );
    }

    #[test]
    fn exact_length_dimensions_magic_and_review_generation_required() {
        let mut extra = reply(2, 3, 24);
        extra.push(2);
        let mut short = reply(2, 3, 24);
        short.pop();
        let mut bad_magic = reply(2, 3, 24);
        bad_magic[0] = 0;
        for bad in [extra, short, bad_magic, reply(3, 2, 24), reply(2, 3, 20)] {
            assert_eq!(
                pending().inspect_receipt(observed(&bad), authority(), 3),
                Err(ReceiptRefusal::InvalidFrame)
            );
        }
        let frame = reply(2, 3, 24);
        let other_scope = Authority {
            scope: scope(2),
            ..authority()
        };
        let stale = Authority {
            policy_revision: NonZeroU64::new(2).unwrap(),
            ..authority()
        };
        let locked = Authority {
            access: Access::Locked,
            ..authority()
        };
        for (current, now_ms, reason) in [
            (other_scope, 3, Refusal::WrongScope),
            (stale, 3, Refusal::StaleAuthority),
            (locked, 3, Refusal::Restricted),
            (authority(), 100, Refusal::Expired),
        ] {
            assert_eq!(
                pending().inspect_receipt(observed(&frame), current, now_ms),
                Err(ReceiptRefusal::Review(reason))
            );
        }
    }
}
