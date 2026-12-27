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
use zenon_common::types::{AccountHeader, Hash, HashHeight};
use zenon_nom::{DetailedMomentum, BLOCK_TYPE_CONTRACT_RECEIVE};
use zenon_vm::verifier::{self, VerifierError};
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

/// Formats an [`AccountHeader`] identically to Go's `fmt.Sprintf("%v", hdr)`.
#[inline]
pub(crate) fn fmt_account_header(hdr: AccountHeader) -> String {
    format!("{{{} {}}}", hdr.address, fmt_hash_height(hdr.hash_height))
}

fn verifier_matches(v: &VerifierError, pred: &impl Fn(&VerifierError) -> bool) -> bool {
    if pred(v) {
        return true;
    }
    if let VerifierError::DescendantVerify(inner) | VerifierError::UncommittedBody(inner) = v {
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
/// peer: store errors, `VerifierError::Internal` and `VmError::VmRunPanic`. Failures of a single
/// account-block go through [`account_block_failure`].
pub fn validation_failure(err: ProtocolError) -> ProtocolError {
    if any_verifier_error(&err, VerifierError::is_internal) || err.is_vm_run_panic() {
        return err;
    }
    if any_verifier_error(&err, |v| v.is_validation_error() || v.is_uncommitted_body()) {
        return ProtocolError::Validation {
            cause: Box::new(err),
        };
    }
    err
}

/// Classifies the failure of an account-block of `momentum`.
///
/// Whatever is wrong with the block is held against the peer that delivered it, and never against
/// the hash of the momentum (go-zenon-v1 `UncommittedBodyError` around `ApplyBlock`). What this
/// node failed at itself is returned unchanged. That includes a contract receive it can't execute
/// to compare the results (go-zenon-v1 `AutoReceiveFailedGenerationMismatchError`).
pub fn account_block_failure(
    momentum: HashHeight,
    block_type: u64,
    err: ProtocolError,
) -> ProtocolError {
    if any_verifier_error(&err, VerifierError::is_internal) {
        return err;
    }
    let refused = any_verifier_error(&err, |v| v.is_validation_error() || v.is_uncommitted_body())
        || err.is_vm_error(VmError::AutoReceiveChangesHashMismatch)
        || err.is_vm_error(VmError::AutoReceiveHashMismatch)
        || (block_type != BLOCK_TYPE_CONTRACT_RECEIVE
            && (err.is_vm_refusal() || err.is_vm_run_panic()));
    if refused {
        ProtocolError::uncommitted_body(momentum, err)
    } else {
        err
    }
}

/// Reports whether `cause` stays the same for the same candidate. A momentum that is only ahead of
/// the clock can be valid later, and one whose body is to blame can arrive with another body.
pub(crate) fn is_lasting(cause: &ProtocolError) -> bool {
    if cause.is_uncommitted_body() || cause.is_vm_run_panic() {
        return false;
    }
    !any_verifier_error(cause, |v| {
        v.is_uncommitted_body()
            || is_block_context_verdict(v)
            || matches!(v, VerifierError::MTimestampInTheFuture)
    })
}

/// Reports whether `cause` is a verdict on `detailed` that is sound to remember (`rememberable`).
///
/// A missing parent is one only if the candidate is what its hash names. Other bytes say nothing
/// about the parent of that momentum (go-zenon-v1 `shouldBlacklistMomentumHash`).
pub fn rememberable(detailed: &DetailedMomentum, cause: &ProtocolError) -> bool {
    is_lasting(cause)
        && (detailed.momentum.compute_hash() == detailed.momentum.hash
            || !any_verifier_error(cause, |v| matches!(v, VerifierError::MPreviousMissing)))
}

/// Reports whether `err` stems strictly from wire bytes **not** committed under `Momentum.Hash`
/// (`ARCHITECTURE_UPGRADE_PLAN.md` §6.1 / C3 anti-poisoning rule):
///
/// 1. `AccountBlock` body hash mismatch (`AbHashMissing` / `AbHashInvalid`) — delivered body does
///    not match `Content[i].hash`.
/// 2. Failures strictly in the **5 `AccountBlock` fields excluded from `AccountBlock.compute_hash()`**
///    (`public_key`, `signature`, `base_plasma`, `total_plasma`, `changes_hash`), including
///    `VmError::AutoReceiveChangesHashMismatch`, and whatever else the verifier blames on such
///    bytes ([`VerifierError::UncommittedBody`]).
/// 3. `Momentum.ChangesHash` mismatch (`VerifierError::MChangesHashInvalid`) whenever
///    `!detailed.momentum.content.0.is_empty()` — prevents an account owner from re-signing an
///    included block with an alternate valid signature so all per-block checks pass while poisoning
///    `Momentum.Hash` (`go-zenon-v1/internal/vm/supervisor/momentum_vm.go:238-242`).
///    When `detailed.momentum.content.0.is_empty()`, `MChangesHashInvalid` IS committed and poisons
///    `rejected_candidates`!
/// 4. V1 momentum (`version == 1`) carrying non-zero `NextFusionPrice` / `NextWorkPrice`
///    (excluded from V1 `Momentum.compute_hash()`). The verifier reports them as data that must
///    be zero.
/// 5. Any other content or recency verdict on account-blocks that are not what the momentum
///    lists (`wrapIfBodyTampered`).
/// 6. An account-block that names a block or momentum it cannot follow on. The same momentum can
///    be valid on another branch.
pub fn is_uncommitted_body_error(detailed: &DetailedMomentum, err: &ProtocolError) -> bool {
    if err.is_uncommitted_body() {
        return true;
    }
    if err.is_vm_error(VmError::AutoReceiveChangesHashMismatch) {
        return true;
    }
    let has_content = !detailed.momentum.content.0.is_empty();
    let is_v1 = detailed.momentum.version == 1;
    let tampered = || verifier::body_tampered(&detailed.account_blocks);
    any_verifier_error(err, |v| match v {
        VerifierError::AbHashMissing
        | VerifierError::AbHashInvalid
        | VerifierError::AbPublicKeyWrongAddress
        | VerifierError::AbPublicKeyMissing
        | VerifierError::AbPublicKeyMustBeZero
        | VerifierError::AbSignatureInvalid
        | VerifierError::AbSignatureMissing
        | VerifierError::AbSignatureMustBeZero
        | VerifierError::AbPlasmaMustBeZero
        | VerifierError::UncommittedBody(_) => true,
        v if is_block_context_verdict(v) => true,
        VerifierError::MChangesHashInvalid => has_content,
        VerifierError::MFusionPriceMismatch { .. } | VerifierError::MWorkPriceMismatch { .. } => {
            is_v1 || tampered()
        }
        VerifierError::MDataMustBeZero => is_v1 && detailed.momentum.data.is_empty(),
        VerifierError::MContentTooBig
        | VerifierError::MStaleAcknowledgement
        | VerifierError::MStaleAcknowledgementMissing => tampered(),
        _ => false,
    })
}

/// Verdicts on an account-block that depend on what the chain or the batch holds
/// (`contextVerdicts`).
fn is_block_context_verdict(v: &VerifierError) -> bool {
    matches!(
        v,
        VerifierError::AbPreviousMissing
            | VerifierError::AbMaMissing
            | VerifierError::AbFromBlockMissing
    )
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
    use zenon_abi::definition::DefinitionError;
    use zenon_chain::ChainError;
    use zenon_common::storage::KvError;
    use zenon_common::types::Address;
    use zenon_nom::{AccountBlock, Momentum, MomentumContent, BLOCK_TYPE_USER_SEND};
    use zenon_store::StoreError;
    use zenon_vm::{
        AutoReceiveFailedGenerationMismatchError, AutoReceiveMismatchError, ExecError, VmExecError,
    };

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
                "contract-block cap",
                ProtocolError::from(VerifierError::MContractBlocksTooMany),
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
                "clock-dependent verdict",
                ProtocolError::from(VerifierError::MTimestampInTheFuture),
                true,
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

    /// go-zenon-v1 `UncommittedBodyError` around `ApplyBlock`: any failure of a block is one of the
    /// delivered body, except what this node failed at itself.
    #[test]
    fn account_block_failures_blame_the_body_or_nobody() {
        let id = signed_momentum(3).momentum.identifier();
        let mismatch = |cause| AutoReceiveMismatchError {
            cause,
            expected_changes_hash: Hash::ZERO,
            expected_hash: Hash::ZERO,
            got_changes_hash: Hash::ZERO,
            got_hash: Hash::ZERO,
        };
        let failed_here = AutoReceiveFailedGenerationMismatchError {
            changes_hash_mismatch: true,
            expected_changes_hash: Hash::ZERO,
            expected_hash: Hash::ZERO,
            got_changes_hash: Hash::ZERO,
            got_hash: Hash::ZERO,
            execution_err: Box::new(VmError::InsufficientBalance.into()),
        };
        let internal = || VerifierError::Internal("store".into());
        // (failure, fault of a user block, fault of a contract receive)
        let cases: Vec<(&str, VmExecError, bool, bool)> = vec![
            ("verdict", VerifierError::AbAmountTooBig.into(), true, true),
            (
                "verdict on a descendant",
                VerifierError::descendant_verify(VerifierError::AbVersionInvalid).into(),
                true,
                true,
            ),
            (
                "changes hash differs",
                mismatch(VmError::AutoReceiveChangesHashMismatch).into(),
                true,
                true,
            ),
            (
                "hash differs",
                mismatch(VmError::AutoReceiveHashMismatch).into(),
                true,
                true,
            ),
            ("refused", VmError::InsufficientBalance.into(), true, false),
            ("plasma", VmError::NotEnoughPlasma.into(), true, false),
            (
                "too much plasma",
                VmError::BlockPlasmaLimitReached.into(),
                true,
                false,
            ),
            (
                "too little plasma in total",
                VmError::NotEnoughTotalPlasma.into(),
                true,
                false,
            ),
            (
                "refused with a text",
                ExecError::revert_msg("no").into(),
                true,
                false,
            ),
            (
                "refused outside a contract",
                VmExecError::Other("got negative available plasma".into()),
                true,
                false,
            ),
            ("panic", VmExecError::vm_panic("boom"), true, false),
            ("execution failed here", failed_here.into(), false, false),
            ("internal", internal().into(), false, false),
            (
                "internal on a descendant",
                VerifierError::descendant_verify(internal()).into(),
                false,
                false,
            ),
            (
                "storage",
                ExecError::FatalStore(StoreError::Corrupt("page".into())).into(),
                false,
                false,
            ),
            (
                "chain",
                ChainError::Other("stopped".into()).into(),
                false,
                false,
            ),
            (
                "caller gone",
                ChainError::AdmissionCancelled.into(),
                false,
                false,
            ),
            (
                "caller gone during a reorg",
                ChainError::AdmissionCancelledDuringReorg.into(),
                false,
                false,
            ),
            (
                "storage closed",
                ExecError::from_dwe_chain(KvError::Closed.into()).into(),
                false,
                false,
            ),
            (
                "state missing",
                ExecError::from_dwe_store(StoreError::NotFound).into(),
                false,
                false,
            ),
            (
                "state that does not decode",
                ExecError::from_dwe_chain(DefinitionError::MalformedRequestKey.into()).into(),
                false,
                false,
            ),
        ];
        for (name, err, user_block, contract_receive) in cases {
            let err = ProtocolError::from(err);
            for (block_type, blamed) in [
                (BLOCK_TYPE_USER_SEND, user_block),
                (BLOCK_TYPE_CONTRACT_RECEIVE, contract_receive),
            ] {
                let got = account_block_failure(id, block_type, err.clone());
                assert_eq!(
                    got.is_uncommitted_body(),
                    blamed,
                    "{name}, type {block_type}"
                );
                assert_eq!(got.quarantines_peer(), blamed, "{name}, type {block_type}");
                assert!(!got.poisons_candidate_hash(), "{name}, type {block_type}");
                assert!(got.to_string().contains(&err.to_string()), "{name}: {got}");
            }
        }
    }

    fn signed_momentum(height: u64) -> DetailedMomentum {
        let mut momentum = Momentum {
            version: 1,
            chain_identifier: 1,
            height,
            ..Momentum::default()
        };
        momentum.hash = momentum.compute_hash();
        DetailedMomentum::new(momentum, Vec::new())
    }

    /// What is ahead of the clock or lacks the parent of an account-block is held against the
    /// peer, and can still be valid later or on another branch (go-zenon-v1
    /// `isValidationRejection`, `shouldBlacklistMomentumHash`).
    #[test]
    fn rememberable_excludes_what_can_change() {
        let clock = SteppedClock::new();
        let rejected = RejectedCandidates::new(Duration::from_secs(3600), 8, clock.now_fn());
        let candidate = signed_momentum(2);
        let reject = |detailed: &DetailedMomentum, verdict: &VerifierError| {
            let err = ProtocolError::wrap(ProtocolError::from(verdict.clone()), "ctx");
            let err = crate::chain_bridge::reject_if_validation_with(
                &rejected,
                detailed,
                validation_failure(err),
            );
            assert!(err.quarantines_peer(), "{verdict} must quarantine: {err}");
            assert_eq!(err.verifier_error(), Some(verdict), "{verdict} lost: {err}");
            err
        };

        for verdict in [
            VerifierError::AbPreviousMissing,
            VerifierError::AbMaMissing,
            VerifierError::AbFromBlockMissing,
        ] {
            let err = reject(&candidate, &verdict);
            assert!(err.is_uncommitted_body(), "{verdict}: {err}");
            assert_eq!(rejected.len(), 0, "{verdict} was remembered");
        }
        let err = reject(&candidate, &VerifierError::MTimestampInTheFuture);
        assert!(err.is_side_chain_rejected(), "{err}");
        assert_eq!(rejected.len(), 0, "a verdict on the clock was remembered");

        // A hash commits to its parent, but only if the bytes hash to it.
        let mut forged = signed_momentum(3);
        forged.momentum.previous_hash = hash_of(9);
        reject(&forged, &VerifierError::MPreviousMissing);
        assert_eq!(rejected.len(), 0, "forged bytes were remembered");
        reject(&candidate, &VerifierError::MPreviousMissing);
        assert_eq!(rejected.len(), 1, "a missing parent was not remembered");

        for verdict in [
            ProtocolError::from(VerifierError::MChangesHashInvalid),
            ProtocolError::from(VerifierError::MProducerInvalid),
            ProtocolError::from(VmError::AutoReceiveHashMismatch),
            ProtocolError::SideChainKnownInvalid { listed: false },
        ] {
            assert!(
                rememberable(&candidate, &verdict),
                "{verdict} is a verdict on the candidate's bytes and must be remembered"
            );
        }
    }

    /// go-zenon-v1 `UncommittedBodyError` / `wrapIfBodyTampered`: a verdict on bytes the momentum
    /// does not commit to is held against the peer and never against the candidate.
    #[test]
    fn verdicts_on_an_uncommitted_body_are_not_remembered() {
        let clock = SteppedClock::new();
        let rejected = RejectedCandidates::new(Duration::from_secs(3600), 8, clock.now_fn());
        let mut block = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            ..AccountBlock::default()
        };
        block.hash = block.compute_hash();
        let mut momentum = Momentum {
            version: 2,
            chain_identifier: 1,
            height: 2,
            ..Momentum::default()
        };
        momentum.hash = momentum.compute_hash();
        let served = |block: AccountBlock| DetailedMomentum {
            momentum: momentum.clone(),
            account_blocks: vec![block],
        };
        let genuine = served(block.clone());
        block.data = vec![1];
        let tampered = served(block);
        let reject = |candidate: &DetailedMomentum, err: VerifierError| {
            crate::chain_bridge::reject_if_validation_with(
                &rejected,
                candidate,
                validation_failure(ProtocolError::from(err)),
            )
        };

        for (candidate, err) in [
            (&tampered, VerifierError::AbVersionInvalid),
            (&tampered, VerifierError::MBlockPriceTooSmall),
            (&tampered, VerifierError::AbPreviousMissing),
            (
                &genuine,
                VerifierError::uncommitted_body(VerifierError::MContentTooBig),
            ),
            (
                &genuine,
                VerifierError::uncommitted_body(VerifierError::Other("content".into())),
            ),
            (
                &genuine,
                VerifierError::descendant_verify(VerifierError::uncommitted_body(
                    VerifierError::Other("changes-hash".into()),
                )),
            ),
        ] {
            let text = err.to_string();
            let out = reject(candidate, err);
            assert!(
                out.is_uncommitted_body() && out.quarantines_peer(),
                "{text}: {out:?}"
            );
            assert!(!out.poisons_candidate_hash(), "{text}: {out:?}");
        }
        assert_eq!(rejected.len(), 0);

        // The hash of the momentum decides its header, whatever is served with it.
        let out = reject(&tampered, VerifierError::MVersionInvalid);
        assert!(out.is_side_chain_rejected() && !out.is_uncommitted_body());
        assert_eq!(rejected.len(), 1);

        let out = reject(&genuine, VerifierError::MBlockPriceTooSmall);
        assert!(out.is_side_chain_rejected() && !out.is_uncommitted_body());
        assert_eq!(rejected.len(), 2);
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
        let candidate = || {
            let mut block = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                height: 1,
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

        let oversized = VerifierError::uncommitted_body(VerifierError::MContentTooBig);
        let err = crate::chain_bridge::reject_if_validation_with(
            &rejected,
            &candidate(),
            validation_failure(ProtocolError::from(oversized)),
        );
        assert!(err.is_uncommitted_body(), "got {err}");
        assert!(err.quarantines_peer());
        assert_eq!(rejected.len(), 0, "a body failure was remembered");

        let mut tampered = candidate();
        tampered.account_blocks[0].amount = zenon_common::math::WireInt::from_u64(1);
        let err = crate::chain_bridge::reject_if_validation_with(&rejected, &tampered, too_big());
        assert!(err.is_uncommitted_body(), "got {err}");
        assert_eq!(rejected.len(), 0, "a tampered body was remembered");

        let err =
            crate::chain_bridge::reject_if_validation_with(&rejected, &candidate(), too_big());
        assert!(err.is_side_chain_rejected(), "got {err}");
        assert_eq!(rejected.len(), 1);
    }

    /// C3 / §6.1 anti-poisoning contract:
    /// - `MChangesHashInvalid` with `Content.is_empty()` -> poisoning `SideChainRejected`
    /// - `MChangesHashInvalid` with `!Content.is_empty()` -> non-poisoning `UncommittedBody`
    /// - `AccountBlock.ChangesHash` / `AbSignatureInvalid` -> non-poisoning `UncommittedBody`
    /// - `VmRunPanic` of an account-block -> non-poisoning `UncommittedBody`, elsewhere neither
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
            let id = non_empty_mom.momentum.identifier();
            let err = crate::chain_bridge::reject_if_validation_with(
                &rejected,
                &non_empty_mom,
                account_block_failure(id, BLOCK_TYPE_CONTRACT_RECEIVE, cause),
            );
            assert!(err.is_uncommitted_body());
            assert!(!err.poisons_candidate_hash());
            assert!(err.quarantines_peer());
        }
        assert_eq!(rejected.len(), 1);

        // VmRunPanic -> NEVER poisons, and quarantines only for an account-block a user signed!
        let panic = || ProtocolError::from(VmError::VmRunPanic);
        let id = non_empty_mom.momentum.identifier();
        for (err, quarantines) in [
            (
                account_block_failure(id, BLOCK_TYPE_USER_SEND, panic()),
                true,
            ),
            (
                account_block_failure(id, BLOCK_TYPE_CONTRACT_RECEIVE, panic()),
                false,
            ),
            (validation_failure(panic()), false),
        ] {
            let err =
                crate::chain_bridge::reject_if_validation_with(&rejected, &non_empty_mom, err);
            assert!(!err.poisons_candidate_hash());
            assert_eq!(err.quarantines_peer(), quarantines, "{err:?}");
        }
        assert_eq!(rejected.len(), 1);
    }
}
