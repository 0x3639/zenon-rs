//! Side-chain / extension consensus rejection tracking, anti-poisoning C3 classification,
//! and batch refusal helpers (`protocol/sidechain_rejection.go` + `ARCHITECTURE_UPGRADE_PLAN.md` §6.1).
//!
//! Uses `std::collections::hash_map::RandomState` (SipHash-1-3, C6 HashDoS protection) on
//! `RejectedCandidates`.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;

use tokio::time::{Duration, Instant};
use zenon_common::bytes::join_bytes;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{AccountHeader, Hash};
use zenon_nom::{AccountBlock, DetailedMomentum};
use zenon_vm::verifier::{VerifierError, MAX_MOMENTUM_CONTENT_BYTES};
use zenon_vm::VmError;

use crate::clock::NowFn;
use crate::error::ProtocolError;

pub(crate) use crate::error::fmt_hash_height;

/// How long the bridge remembers a side-chain candidate it rejected on a
/// consensus check (`rejectedCandidateTTL`).
pub const REJECTED_CANDIDATE_TTL: Duration = Duration::from_secs(3600);

/// Bound on remembered rejected candidates (`rejectedCandidateCap`); the oldest
/// entry is evicted when full.
pub const REJECTED_CANDIDATE_CAP: usize = 4096;

const ED25519_PUBLIC_KEY_LEN: usize = 32;
const ED25519_SIGNATURE_LEN: usize = 64;

/// Formats an [`AccountHeader`] identically to Go's `fmt.Sprintf("%v", hdr)`.
#[inline]
pub(crate) fn fmt_account_header(hdr: AccountHeader) -> String {
    format!("{{{} {}}}", hdr.address, fmt_hash_height(hdr.hash_height))
}

fn verifier_matches(v: &VerifierError, pred: &impl Fn(&VerifierError) -> bool) -> bool {
    if pred(v) {
        return true;
    }
    if let VerifierError::DescendantVerify(inner) = v {
        return verifier_matches(inner, pred);
    }
    false
}

fn any_verifier_error(err: &ProtocolError, pred: impl Fn(&VerifierError) -> bool) -> bool {
    let mut cur = Some(err);
    while let Some(e) = cur {
        if let Some(v) = e.verifier_error() {
            if verifier_matches(v, &pred) {
                return true;
            }
        }
        cur = e.inner_proto();
    }
    false
}

/// Tags `err` with [`ProtocolError::Validation`] when it is a reproducible consensus verdict on
/// the momentum (`validationFailure`).
///
/// Everything else is returned unchanged, so it is never remembered and never quarantines the
/// peer: store errors, `VerifierError::Internal`, `VmError::VmRunPanic`,
/// `AutoReceiveFailedGenerationMismatch`, and `VerifierError::MTimestampInTheFuture`.
pub fn validation_failure(err: ProtocolError) -> ProtocolError {
    if any_verifier_error(&err, |v| {
        v.is_internal() || matches!(v, VerifierError::MTimestampInTheFuture)
    }) || err.is_vm_run_panic()
    {
        return err;
    }
    if any_verifier_error(&err, VerifierError::is_validation_error)
        || err.is_vm_error(VmError::AutoReceiveChangesHashMismatch)
        || err.is_vm_error(VmError::AutoReceiveHashMismatch)
        || err.is_vm_error(VmError::BlockPlasmaLimitReached)
        || err.is_vm_error(VmError::NotEnoughPlasma)
        || err.is_vm_error(VmError::NotEnoughTotalPlasma)
    {
        return ProtocolError::Validation {
            cause: Box::new(err),
        };
    }
    err
}

/// Verdicts that depend on what else the batch or the state holds rather than
/// on the candidate's own bytes (`contextVerdicts`): the same candidate can be
/// valid in a complete batch.
fn is_context_verdict(v: &VerifierError) -> bool {
    matches!(
        v,
        VerifierError::MPreviousMissing
            | VerifierError::AbPreviousMissing
            | VerifierError::AbMaMissing
            | VerifierError::AbFromBlockMissing
    )
}

/// Reports whether `cause` is a verdict the candidate's own bytes reproduce, so
/// that remembering those bytes is sound (`rememberable`).
pub fn rememberable(cause: &ProtocolError) -> bool {
    if cause.is_uncommitted_body() || cause.is_vm_run_panic() {
        return false;
    }
    !any_verifier_error(cause, is_context_verdict)
}

/// Reports whether `err` stems strictly from wire bytes **not** committed under `Momentum.Hash`
/// (`ARCHITECTURE_UPGRADE_PLAN.md` §6.1 / C3 anti-poisoning rule):
///
/// 1. `AccountBlock` body hash mismatch (`AbHashMissing` / `AbHashInvalid`) — delivered body does
///    not match `Content[i].hash`.
/// 2. Failures strictly in the **5 `AccountBlock` fields excluded from `AccountBlock.compute_hash()`**
///    (`public_key`, `signature`, `base_plasma`, `total_plasma`, `changes_hash`), including
///    `VmError::AutoReceiveChangesHashMismatch`.
/// 3. `Momentum.ChangesHash` mismatch (`VerifierError::MChangesHashInvalid`) whenever
///    `!detailed.momentum.content.0.is_empty()` — prevents an account owner from re-signing an
///    included block with an alternate valid signature so all per-block checks pass while poisoning
///    `Momentum.Hash` (`go-zenon-v1/internal/vm/supervisor/momentum_vm.go:238-242`).
///    When `detailed.momentum.content.0.is_empty()`, `MChangesHashInvalid` IS committed and poisons
///    `rejected_candidates`!
/// 4. V1 momentum (`version == 1`) carrying non-zero `NextFusionPrice` / `NextWorkPrice`
///    (excluded from V1 `Momentum.compute_hash()`).
/// 5. Account-blocks over the content byte bound: their size includes fields no hash covers.
/// 6. Any other content or recency verdict on account-blocks that are not what the momentum
///    lists (`wrapIfBodyTampered`).
pub fn is_uncommitted_body_error(detailed: &DetailedMomentum, err: &ProtocolError) -> bool {
    if err.is_uncommitted_body() {
        return true;
    }
    if err.is_vm_error(VmError::AutoReceiveChangesHashMismatch) {
        return true;
    }
    let has_content = !detailed.momentum.content.0.is_empty();
    let is_v1 = detailed.momentum.version == 1;
    any_verifier_error(err, |v| match v {
        VerifierError::AbHashMissing
        | VerifierError::AbHashInvalid
        | VerifierError::AbPublicKeyWrongAddress
        | VerifierError::AbPublicKeyMissing
        | VerifierError::AbPublicKeyMustBeZero
        | VerifierError::AbSignatureInvalid
        | VerifierError::AbSignatureMissing
        | VerifierError::AbSignatureMustBeZero
        | VerifierError::AbPlasmaMustBeZero => true,
        VerifierError::MChangesHashInvalid => has_content,
        VerifierError::MFusionPriceMismatch { .. } | VerifierError::MWorkPriceMismatch { .. } => {
            is_v1 || body_tampered(detailed)
        }
        VerifierError::MContentTooBig => content_oversized(detailed) || body_tampered(detailed),
        VerifierError::MStaleAcknowledgement { .. } => body_tampered(detailed),
        _ => false,
    })
}

/// Reports whether the account-blocks exceed the content byte bound.
fn content_oversized(detailed: &DetailedMomentum) -> bool {
    let mut left = MAX_MOMENTUM_CONTENT_BYTES;
    detailed.account_blocks.iter().any(|block| {
        let len = block.proto_encoded_len();
        let over = len > left;
        left = left.saturating_sub(len);
        over
    })
}

/// Reports whether an account-block or descendant is not what its hash names, or carries a key
/// or signature longer than any valid one.
fn body_tampered(detailed: &DetailedMomentum) -> bool {
    let tampered = |block: &AccountBlock| {
        block.compute_hash() != block.hash
            || block.public_key.len() > ED25519_PUBLIC_KEY_LEN
            || block.signature.len() > ED25519_SIGNATURE_LEN
    };
    detailed
        .account_blocks
        .iter()
        .any(|block| tampered(block) || block.descendant_blocks.0.iter().any(tampered))
}

/// Identifies a candidate by every byte the peer served for it: the momentum
/// and its account blocks as serialized, which includes the fields the hashes
/// do not cover (signatures, public keys, a block's changes-hash)
/// (`candidateKey`).
///
/// Returns `None` when the candidate cannot be serialized.
pub fn candidate_key(detailed: &DetailedMomentum) -> Option<Hash> {
    let mut parts: Vec<Vec<u8>> = Vec::with_capacity(1 + detailed.account_blocks.len());
    parts.push(detailed.momentum.serialize().ok()?);
    for block in &detailed.account_blocks {
        parts.push(block.serialize().ok()?);
    }
    let slices: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    Some(Hash::new(&join_bytes(&slices)))
}

/// A remembered rejection.
struct Rejection {
    until: Instant,
    /// The hash of the candidate alone decided the verdict.
    listed: bool,
}

/// Remembers candidate keys rejected on a consensus check, each until an expiry
/// read from the per-instance clock (`rejectedCandidates`).
///
/// Uses `RandomState` (SipHash-1-3, C6) and a leaf `L6` mutex held only for
/// map lookup/insert/eviction.
pub struct RejectedCandidates {
    ttl: Duration,
    cap: usize,
    now: NowFn,
    entries: Mutex<HashMap<Hash, Rejection, RandomState>>,
}

impl RejectedCandidates {
    /// Creates a new rejected-candidate memory (`newRejectedCandidates`).
    pub fn new(ttl: Duration, cap: usize, now: NowFn) -> Self {
        Self {
            ttl,
            cap,
            now,
            entries: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L6),
        }
    }

    /// Remembers `key` for `ttl` from now, refreshing an existing entry.
    pub fn add(&self, key: Hash) {
        self.add_verdict(key, false);
    }

    /// Like [`RejectedCandidates::add`], also remembering whether the hash of the candidate
    /// alone decided the verdict (`listed`).
    pub(crate) fn add_verdict(&self, key: Hash, listed: bool) {
        let now = (self.now)();
        let mut entries = self.entries.lock();
        entries.retain(|_, e| now < e.until);
        if !entries.contains_key(&key) && entries.len() >= self.cap {
            let oldest = entries.iter().min_by_key(|(_, e)| e.until).map(|(&k, _)| k);
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            }
        }
        let until = now + self.ttl;
        entries.insert(key, Rejection { until, listed });
    }

    /// Reports whether `key` is remembered and not yet expired.
    pub fn has(&self, key: Hash) -> bool {
        self.verdict(key).is_some()
    }

    /// The `listed` flag of `key`, if it is remembered and not yet expired.
    pub(crate) fn verdict(&self, key: Hash) -> Option<bool> {
        let now = (self.now)();
        let mut entries = self.entries.lock();
        let entry = entries.get(&key)?;
        if now >= entry.until {
            entries.remove(&key);
            return None;
        }
        Some(entry.listed)
    }

    /// Returns the number of entries currently stored (expired entries included
    /// until swept).
    pub fn len(&self) -> usize {
        self.entries.lock().len()
    }

    /// Reports whether no entries are currently stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::SteppedClock;
    use zenon_common::types::Address;
    use zenon_nom::{Momentum, MomentumContent, BLOCK_TYPE_USER_SEND};
    use zenon_vm::VmExecError;

    fn hash_of(b: u8) -> Hash {
        Hash::new(&[b])
    }

    /// Port of Go `sidechain_rejection_test.go::TestRejectedCandidatesExpireAndRefresh`.
    #[test]
    fn rejected_candidates_expire_and_refresh() {
        let clock = SteppedClock::new();
        let r = RejectedCandidates::new(Duration::from_secs(3600), 16, clock.now_fn());

        assert!(!r.has(hash_of(1)), "unknown hash reported as rejected");
        r.add(hash_of(1));
        assert!(r.has(hash_of(1)), "hash not remembered right after add");

        clock.advance(Duration::from_secs(3600 - 1));
        assert!(r.has(hash_of(1)), "hash forgotten before its ttl elapsed");

        // A repeat offer refreshes the expiry.
        r.add(hash_of(1));
        clock.advance(Duration::from_secs(3600 - 1));
        assert!(
            r.has(hash_of(1)),
            "refreshed hash forgotten before the new ttl elapsed"
        );

        clock.advance(Duration::from_secs(1));
        assert!(
            !r.has(hash_of(1)),
            "hash still remembered after its ttl elapsed"
        );
        assert_eq!(
            r.len(),
            0,
            "expired entry not removed on read, {} left",
            r.len()
        );
    }

    /// Port of Go `sidechain_rejection_test.go::TestRejectedCandidatesCapEvictsOldest`.
    #[test]
    fn rejected_candidates_cap_evicts_oldest() {
        let clock = SteppedClock::new();
        let r = RejectedCandidates::new(Duration::from_secs(3600), 3, clock.now_fn());
        for b in 1u8..=3 {
            r.add(hash_of(b));
            clock.advance(Duration::from_secs(60));
        }
        r.add(hash_of(4));
        assert_eq!(r.len(), 3, "cap not enforced, {} entries", r.len());
        assert!(!r.has(hash_of(1)), "oldest entry survived eviction");
        for b in 2u8..=4 {
            assert!(r.has(hash_of(b)), "entry {b} evicted instead of the oldest");
        }
    }

    /// Port of Go `sidechain_rejection_test.go::TestValidationFailureClassification`.
    #[test]
    fn validation_failure_classification() {
        let cases: Vec<(&str, ProtocolError, bool)> = vec![
            (
                "verifier verdict",
                ProtocolError::from(VerifierError::MChangesHashInvalid),
                true,
            ),
            (
                "wrapped verdict",
                ProtocolError::wrap(ProtocolError::from(VerifierError::MProducerInvalid), "ctx"),
                true,
            ),
            (
                "auto-receive mismatch",
                ProtocolError::wrap(
                    ProtocolError::from(VmError::AutoReceiveChangesHashMismatch),
                    "expected a but got b",
                ),
                true,
            ),
            (
                "auto-receive hash mismatch",
                ProtocolError::wrap(
                    ProtocolError::from(VmError::AutoReceiveHashMismatch),
                    "expected a but got b",
                ),
                true,
            ),
            (
                "contract-block cap",
                ProtocolError::from(VerifierError::MContractBlocksTooMany { count: 3, max: 2 }),
                true,
            ),
            (
                "block price too small",
                ProtocolError::from(VerifierError::MBlockPriceTooSmall),
                true,
            ),
            (
                "fusion price mismatch",
                ProtocolError::from(VerifierError::MFusionPriceMismatch { have: 1, want: 2 }),
                true,
            ),
            (
                "work price mismatch",
                ProtocolError::from(VerifierError::MWorkPriceMismatch { have: 1, want: 2 }),
                true,
            ),
            (
                "plasma bound",
                ProtocolError::from(VmError::NotEnoughPlasma),
                true,
            ),
            (
                "block plasma limit",
                ProtocolError::from(VmError::BlockPlasmaLimitReached),
                true,
            ),
            (
                "total plasma bound",
                ProtocolError::from(VmError::NotEnoughTotalPlasma),
                true,
            ),
            (
                "clock-dependent verdict",
                ProtocolError::from(VerifierError::MTimestampInTheFuture),
                false,
            ),
            (
                "verifier internal",
                ProtocolError::from(zenon_vm::verifier::internal_error("store")),
                false,
            ),
            (
                "descendant wrapping internal",
                ProtocolError::from(VerifierError::descendant_verify(
                    zenon_vm::verifier::internal_error("store"),
                )),
                false,
            ),
            ("vm panic", ProtocolError::from(VmError::VmRunPanic), false),
            (
                "vm exec panic",
                ProtocolError::from(VmExecError::vm_panic("boom")),
                false,
            ),
            ("raw store error", ProtocolError::msg("redb: closed"), false),
        ];

        for (name, err, want_validation) in cases {
            let orig_text = err.to_string();
            let got = validation_failure(err.clone());
            let tagged = got.is_validation_tagged();
            assert_eq!(
                tagged, want_validation,
                "{name}: tagged={tagged}, want {want_validation}"
            );
            assert_eq!(
                got.to_string(),
                orig_text,
                "{name}: wrapped error changed its text: {:?}",
                got.to_string()
            );
            if want_validation {
                let unwrapped = got
                    .inner_proto()
                    .expect("validation error must unwrap to its cause");
                assert_eq!(
                    unwrapped.to_string(),
                    orig_text,
                    "{name}: wrapped error lost its cause"
                );
            } else {
                assert!(
                    !got.is_validation_tagged(),
                    "{name}: non-validation error must not be tagged"
                );
            }
        }
    }

    /// Port of Go `sidechain_rejection_test.go::TestRememberableExcludesContextVerdicts`.
    #[test]
    fn rememberable_excludes_context_verdicts() {
        let clock = SteppedClock::new();
        let rejected = RejectedCandidates::new(Duration::from_secs(3600), 8, clock.now_fn());
        let candidate = DetailedMomentum {
            momentum: Momentum {
                version: 1,
                chain_identifier: 1,
                height: 2,
                ..Momentum::default()
            },
            account_blocks: Vec::new(),
        };

        for verdict in [
            VerifierError::MPreviousMissing,
            VerifierError::AbPreviousMissing,
            VerifierError::AbMaMissing,
            VerifierError::AbFromBlockMissing,
        ] {
            let wrapped = ProtocolError::wrap(ProtocolError::from(verdict.clone()), "ctx");
            assert!(
                !rememberable(&wrapped),
                "{verdict} depends on the batch or the state and must not be remembered"
            );
            let vf = validation_failure(wrapped);
            let out = crate::chain_bridge::reject_if_validation_with(&rejected, &candidate, vf);
            assert!(
                !out.is_side_chain_rejected() && !out.is_uncommitted_body(),
                "{verdict} must come back untyped, got {out}"
            );
            assert_eq!(
                out.verifier_error(),
                Some(&verdict),
                "{verdict} must preserve its cause, got {out}"
            );
            assert_eq!(rejected.len(), 0, "{verdict} was remembered");
        }

        for verdict in [
            ProtocolError::from(VerifierError::MChangesHashInvalid),
            ProtocolError::from(VerifierError::MProducerInvalid),
            ProtocolError::from(VmError::AutoReceiveHashMismatch),
            ProtocolError::SideChainKnownInvalid { listed: false },
        ] {
            assert!(
                rememberable(&verdict),
                "{verdict} is a verdict on the candidate's bytes and must be remembered"
            );
        }
    }

    /// Port of Go `sidechain_rejection_test.go::TestCandidateKeyCoversUnhashedFields`.
    #[test]
    fn candidate_key_covers_unhashed_fields() {
        let block = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            signature: vec![1],
            ..AccountBlock::default()
        };
        let momentum = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 2,
            signature: vec![1],
            ..Momentum::default()
        };
        let genuine = DetailedMomentum {
            momentum: momentum.clone(),
            account_blocks: vec![block.clone()],
        };
        let key = candidate_key(&genuine).expect("genuine candidate must serialize");
        let again = candidate_key(&genuine).expect("candidate key must be deterministic");
        assert_eq!(again, key, "the key must be deterministic");

        let mut tampered_momentum = momentum.clone();
        tampered_momentum.signature = vec![2];
        let k = candidate_key(&DetailedMomentum {
            momentum: tampered_momentum,
            account_blocks: genuine.account_blocks.clone(),
        })
        .unwrap();
        assert_ne!(k, key, "a different momentum signature must change the key");

        type BlockTamper = (&'static str, fn(&mut AccountBlock));
        let tampers: [BlockTamper; 2] = [
            ("changes-hash", |b| b.changes_hash = Hash::new(&[9])),
            ("signature", |b| b.signature = vec![2]),
        ];
        for (name, tamper) in tampers {
            let mut tampered = block.copy();
            tamper(&mut tampered);
            assert_eq!(
                tampered.compute_hash(),
                block.compute_hash(),
                "{name}: the block hash must not cover the tampered field for this test to mean anything"
            );
            let k = candidate_key(&DetailedMomentum {
                momentum: momentum.clone(),
                account_blocks: vec![tampered],
            })
            .unwrap();
            assert_ne!(k, key, "{name}: a tampered block must change the key");
        }
    }

    /// go-zenon-v1 `TestExecuteMomentumOversizedExecProtoIsBodyDeliveryError`: account-blocks
    /// over the byte bound are a failure of the delivered body, since the momentum hash does not
    /// fix their size. Too many of them, or too much plasma, is a verdict on the momentum.
    #[test]
    fn oversized_account_blocks_are_a_body_failure() {
        let clock = SteppedClock::new();
        let rejected = RejectedCandidates::new(Duration::from_secs(3600), 16, clock.now_fn());
        let with_data = |len: usize| {
            let mut block = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                height: 1,
                data: vec![0; len],
                ..AccountBlock::default()
            };
            block.hash = block.compute_hash();
            DetailedMomentum {
                momentum: Momentum {
                    version: 2,
                    height: 3,
                    content: MomentumContent(vec![block.header()]),
                    ..Momentum::default()
                },
                account_blocks: vec![block],
            }
        };
        let too_big = || validation_failure(ProtocolError::from(VerifierError::MContentTooBig));

        let oversized = with_data(MAX_MOMENTUM_CONTENT_BYTES);
        let err = crate::chain_bridge::reject_if_validation_with(&rejected, &oversized, too_big());
        assert!(err.is_uncommitted_body(), "got {err}");
        assert!(err.quarantines_peer());
        assert_eq!(rejected.len(), 0, "a body failure was remembered");

        let mut tampered = with_data(8);
        tampered.account_blocks[0].amount = zenon_common::math::WireInt::from_u64(1);
        let err = crate::chain_bridge::reject_if_validation_with(&rejected, &tampered, too_big());
        assert!(err.is_uncommitted_body(), "got {err}");
        assert_eq!(rejected.len(), 0, "a tampered body was remembered");

        let err =
            crate::chain_bridge::reject_if_validation_with(&rejected, &with_data(8), too_big());
        assert!(err.is_side_chain_rejected(), "got {err}");
        assert_eq!(rejected.len(), 1);
    }

    /// C3 / §6.1 anti-poisoning contract:
    /// - `MChangesHashInvalid` with `Content.is_empty()` -> poisoning `SideChainRejected`
    /// - `MChangesHashInvalid` with `!Content.is_empty()` -> non-poisoning `UncommittedBody`
    /// - `AccountBlock.ChangesHash` / `AbSignatureInvalid` -> non-poisoning `UncommittedBody`
    /// - `VmRunPanic` -> neither poisons nor quarantines
    #[test]
    fn c3_anti_poisoning_split_disposition() {
        let clock = SteppedClock::new();
        let rejected = RejectedCandidates::new(Duration::from_secs(3600), 16, clock.now_fn());

        let empty_mom = DetailedMomentum {
            momentum: Momentum {
                version: 1,
                chain_identifier: 1,
                height: 2,
                hash: hash_of(2),
                ..Momentum::default()
            },
            account_blocks: Vec::new(),
        };
        let hdr = AccountHeader::new(
            Address([1u8; 20]),
            zenon_common::types::HashHeight::new(hash_of(9), 1),
        );
        let non_empty_mom = DetailedMomentum {
            momentum: Momentum {
                version: 1,
                chain_identifier: 1,
                height: 3,
                hash: hash_of(3),
                content: MomentumContent(vec![hdr]),
                ..Momentum::default()
            },
            account_blocks: vec![AccountBlock {
                version: 1,
                chain_identifier: 1,
                address: hdr.address,
                height: 1,
                hash: hdr.hash_height.hash,
                ..AccountBlock::default()
            }],
        };

        // Empty momentum + MChangesHashInvalid -> POISONS rejected_candidates & quarantines peer!
        let err_empty = crate::chain_bridge::reject_if_validation_with(
            &rejected,
            &empty_mom,
            validation_failure(ProtocolError::from(VerifierError::MChangesHashInvalid)),
        );
        assert!(err_empty.is_side_chain_rejected());
        assert!(err_empty.poisons_candidate_hash());
        assert!(err_empty.quarantines_peer());
        assert_eq!(rejected.len(), 1);

        // Non-empty momentum + MChangesHashInvalid (e.g. alternate valid signature!) ->
        // UncommittedBody: quarantines peer, NEVER poisons rejected_candidates!
        let err_non_empty = crate::chain_bridge::reject_if_validation_with(
            &rejected,
            &non_empty_mom,
            validation_failure(ProtocolError::from(VerifierError::MChangesHashInvalid)),
        );
        assert!(err_non_empty.is_uncommitted_body());
        assert!(!err_non_empty.poisons_candidate_hash());
        assert!(err_non_empty.quarantines_peer());
        assert_eq!(
            rejected.len(),
            1,
            "non-empty Momentum.ChangesHash mismatch must NOT poison rejected_candidates"
        );

        // AccountBlock unhashed field (AbSignatureInvalid / AutoReceiveChangesHashMismatch) ->
        // UncommittedBody: quarantines peer, NEVER poisons rejected_candidates!
        for cause in [
            ProtocolError::from(VerifierError::AbSignatureInvalid),
            ProtocolError::from(VmError::AutoReceiveChangesHashMismatch),
        ] {
            let err = crate::chain_bridge::reject_if_validation_with(
                &rejected,
                &non_empty_mom,
                validation_failure(cause),
            );
            assert!(err.is_uncommitted_body());
            assert!(!err.poisons_candidate_hash());
            assert!(err.quarantines_peer());
        }
        assert_eq!(rejected.len(), 1);

        // VmRunPanic -> NEVER poisons AND NEVER quarantines!
        let err_panic = crate::chain_bridge::reject_if_validation_with(
            &rejected,
            &non_empty_mom,
            validation_failure(ProtocolError::from(VmError::VmRunPanic)),
        );
        assert!(!err_panic.poisons_candidate_hash());
        assert!(!err_panic.quarantines_peer());
        assert_eq!(rejected.len(), 1);
    }
}
