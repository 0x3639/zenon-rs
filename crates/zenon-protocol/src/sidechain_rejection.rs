//! Side-chain / extension consensus rejection tracking and batch refusal types
//! (`protocol/sidechain_rejection.go`).

use std::any::Any;
use std::collections::HashMap;
use std::fmt;

use parking_lot::Mutex;
use tokio::time::{Duration, Instant};
use zenon_common::bytes::join_bytes;
use zenon_common::types::{AccountHeader, Hash, HashHeight};
use zenon_nom::DetailedMomentum;
use zenon_vm::verifier::VerifierError;
use zenon_vm::{AutoReceiveMismatchError, VmError, VmExecError};

use crate::clock::NowFn;
use crate::error::{Error, GoError, Sentinel};

/// How long the bridge remembers a side-chain candidate it rejected on a
/// consensus check (`rejectedCandidateTTL`). A peer that keeps serving the same
/// bytes is refused before any rollback for this long after the last time they
/// were offered.
pub const REJECTED_CANDIDATE_TTL: Duration = Duration::from_secs(3600);

/// Bound on remembered rejected candidates (`rejectedCandidateCap`); the oldest
/// entry is evicted when full.
pub const REJECTED_CANDIDATE_CAP: usize = 4096;

/// Cause carried by [`SideChainRejected`] when a batch is refused because it
/// contains a candidate this node already rejected, before any canonical
/// momentum is removed and before any content is applied
/// (`ErrSideChainKnownInvalid`).
pub static ERR_SIDE_CHAIN_KNOWN_INVALID: Sentinel =
    Sentinel::new("side-chain momentum was already rejected");

/// Formats a [`HashHeight`] identically to Go's `fmt.Sprintf("%v", hh)`.
#[inline]
pub(crate) fn fmt_hash_height(hh: HashHeight) -> String {
    format!("{{{} {}}}", hh.hash, hh.height)
}

/// Formats an [`AccountHeader`] identically to Go's `fmt.Sprintf("%v", hdr)`.
#[inline]
pub(crate) fn fmt_account_header(hdr: AccountHeader) -> String {
    format!("{{{} {}}}", hdr.address, fmt_hash_height(hdr.hash_height))
}

/// Returned by `insert_chain` when a candidate fails a consensus check: the
/// static or state checks of the verifier, the producer election, or the VM
/// while applying its content (`protocol.SideChainRejected`).
///
/// Despite the name it covers both insert paths, a side-chain that would
/// replace part of the local chain and a batch that extends the local frontier.
/// The protocol layer quarantines the peer that served it. When the verdict is
/// one the candidate's own bytes reproduce, the bridge also remembers those
/// bytes and refuses any later batch that carries them before rolling anything
/// back, whichever peer serves them.
#[derive(Debug)]
pub struct SideChainRejected {
    pub momentum: HashHeight,
    pub cause: Error,
}

impl fmt::Display for SideChainRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "side-chain momentum {} rejected: {}",
            fmt_hash_height(self.momentum),
            self.cause
        )
    }
}

impl GoError for SideChainRejected {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn unwrap_err(&self) -> Option<&Error> {
        Some(&self.cause)
    }
}

/// Returned by `insert_chain` when a batch is refused for its shape and every
/// candidate in it is the momentum its hash names (`protocol.BatchRejected`).
///
/// It is a verdict on the batch and not on the candidate at the returned index
/// or on the peer that delivered it. Nothing is remembered and nobody is
/// quarantined for it. It reports its cause's text unchanged, and `Error::is`
/// holds for [`Self::verdict`].
#[derive(Debug)]
pub struct BatchRejected {
    pub cause: Error,
    pub verdict: &'static Sentinel,
}

impl fmt::Display for BatchRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.cause, f)
    }
}

impl GoError for BatchRejected {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn unwrap_err(&self) -> Option<&Error> {
        Some(&self.cause)
    }

    fn is_sentinel(&self, target: &'static Sentinel) -> bool {
        std::ptr::eq(self.verdict, target)
    }
}

/// Marks an error raised while validating or applying a momentum's content, as
/// opposed to one raised while committing it (`validationError`). Reports the
/// wrapped error's text unchanged so logs do not change.
#[derive(Debug)]
pub(crate) struct ValidationError {
    pub(crate) err: Error,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.err, f)
    }
}

impl GoError for ValidationError {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn unwrap_err(&self) -> Option<&Error> {
        Some(&self.err)
    }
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

fn any_verifier_error(err: &Error, pred: impl Fn(&VerifierError) -> bool) -> bool {
    let mut cur = Some(err);
    while let Some(e) = cur {
        let any = e.inner().as_any();
        if let Some(v) = any.downcast_ref::<VerifierError>() {
            if verifier_matches(v, &pred) {
                return true;
            }
        }
        if let Some(vm) = any.downcast_ref::<VmExecError>() {
            if let Some(v) = vm.as_verifier_error() {
                if verifier_matches(v, &pred) {
                    return true;
                }
            }
        }
        cur = e.unwrap_err();
    }
    false
}

fn any_vm_error(err: &Error, target: VmError) -> bool {
    let mut cur = Some(err);
    while let Some(e) = cur {
        let any = e.inner().as_any();
        if let Some(v) = any.downcast_ref::<VmError>() {
            if *v == target {
                return true;
            }
        }
        if let Some(vm) = any.downcast_ref::<VmExecError>() {
            if vm.is_vm_error(target) {
                return true;
            }
        }
        if let Some(m) = any.downcast_ref::<AutoReceiveMismatchError>() {
            if m.cause == target {
                return true;
            }
        }
        cur = e.unwrap_err();
    }
    false
}

/// Tags `err` when it is a consensus verdict on the momentum, one a later offer
/// of the same momentum reproduces (`validationFailure`).
///
/// Everything else is returned unchanged, so it is never remembered and never
/// quarantines the peer: store errors, `VerifierError::Internal`,
/// `VmError::VmRunPanic`, `AutoReceiveFailedGenerationMismatchError`, and
/// `VerifierError::MTimestampInTheFuture` (clock-dependent).
pub fn validation_failure(err: Error) -> Error {
    if any_verifier_error(&err, |v| {
        v.is_internal() || matches!(v, VerifierError::MTimestampInTheFuture)
    }) || any_vm_error(&err, VmError::VmRunPanic)
    {
        return err;
    }
    if any_verifier_error(&err, VerifierError::is_validation_error)
        || any_vm_error(&err, VmError::AutoReceiveChangesHashMismatch)
        || any_vm_error(&err, VmError::AutoReceiveHashMismatch)
        || any_vm_error(&err, VmError::BlockPlasmaLimitReached)
        || any_vm_error(&err, VmError::NotEnoughPlasma)
        || any_vm_error(&err, VmError::NotEnoughTotalPlasma)
    {
        return Error::new(ValidationError { err });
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
pub fn rememberable(cause: &Error) -> bool {
    !any_verifier_error(cause, is_context_verdict)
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

/// Remembers candidate keys rejected on a consensus check, each until an expiry
/// read from the per-instance clock (`rejectedCandidates`).
///
/// The internal `Mutex` is a leaf lock held only for map lookup/insert/eviction.
pub struct RejectedCandidates {
    ttl: Duration,
    cap: usize,
    now: NowFn,
    until: Mutex<HashMap<Hash, Instant>>,
}

impl RejectedCandidates {
    /// Creates a new rejected-candidate memory (`newRejectedCandidates`).
    pub fn new(ttl: Duration, cap: usize, now: NowFn) -> Self {
        Self {
            ttl,
            cap,
            now,
            until: Mutex::new(HashMap::new()),
        }
    }

    /// Remembers `key` for `ttl` from now, refreshing an existing entry.
    pub fn add(&self, key: Hash) {
        let now = (self.now)();
        let mut until = self.until.lock();
        until.retain(|_, u| now < *u);
        if !until.contains_key(&key) && until.len() >= self.cap {
            let mut oldest: Option<(Hash, Instant)> = None;
            for (&k, &u) in until.iter() {
                if oldest.is_none_or(|(_, o)| u < o) {
                    oldest = Some((k, u));
                }
            }
            if let Some((k, _)) = oldest {
                until.remove(&k);
            }
        }
        until.insert(key, now + self.ttl);
    }

    /// Reports whether `key` is remembered and not yet expired.
    pub fn has(&self, key: Hash) -> bool {
        let now = (self.now)();
        let mut until = self.until.lock();
        match until.get(&key) {
            None => false,
            Some(&u) if now >= u => {
                until.remove(&key);
                false
            }
            Some(_) => true,
        }
    }

    /// Returns the number of entries currently stored (expired entries included
    /// until swept).
    pub fn len(&self) -> usize {
        self.until.lock().len()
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
    use zenon_nom::{AccountBlock, Momentum, BLOCK_TYPE_USER_SEND};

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
        let cases: Vec<(&str, Error, bool)> = vec![
            (
                "verifier verdict",
                Error::from(VerifierError::MChangesHashInvalid),
                true,
            ),
            (
                "wrapped verdict",
                Error::wrap(Error::from(VerifierError::MProducerInvalid), "ctx"),
                true,
            ),
            (
                "auto-receive mismatch",
                Error::wrap(
                    Error::foreign(VmError::AutoReceiveChangesHashMismatch),
                    "expected a but got b",
                ),
                true,
            ),
            (
                "auto-receive hash mismatch",
                Error::wrap(
                    Error::foreign(VmError::AutoReceiveHashMismatch),
                    "expected a but got b",
                ),
                true,
            ),
            (
                "contract-block cap",
                Error::from(VerifierError::MContractBlocksTooMany { count: 3, max: 2 }),
                true,
            ),
            (
                "block price too small",
                Error::from(VerifierError::MBlockPriceTooSmall),
                true,
            ),
            (
                "fusion price mismatch",
                Error::from(VerifierError::MFusionPriceMismatch { have: 1, want: 2 }),
                true,
            ),
            (
                "work price mismatch",
                Error::from(VerifierError::MWorkPriceMismatch { have: 1, want: 2 }),
                true,
            ),
            (
                "plasma bound",
                Error::foreign(VmError::NotEnoughPlasma),
                true,
            ),
            (
                "block plasma limit",
                Error::foreign(VmError::BlockPlasmaLimitReached),
                true,
            ),
            (
                "total plasma bound",
                Error::foreign(VmError::NotEnoughTotalPlasma),
                true,
            ),
            (
                "clock-dependent verdict",
                Error::from(VerifierError::MTimestampInTheFuture),
                false,
            ),
            (
                "verifier internal",
                Error::from(zenon_vm::verifier::internal_error("store")),
                false,
            ),
            (
                "descendant wrapping internal",
                Error::from(VerifierError::descendant_verify(
                    zenon_vm::verifier::internal_error("store"),
                )),
                false,
            ),
            ("vm panic", Error::foreign(VmError::VmRunPanic), false),
            (
                "vm exec panic",
                Error::from(VmExecError::Vm(VmError::VmRunPanic)),
                false,
            ),
            ("raw store error", Error::msg("leveldb: closed"), false),
        ];

        for (name, err, want_validation) in cases {
            let orig_text = err.to_string();
            let got = validation_failure(err.clone());
            let tagged = got.find::<ValidationError>().is_some();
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
                    .unwrap_err()
                    .expect("validation error must unwrap to its cause");
                assert!(unwrapped.same(&err), "{name}: wrapped error lost its cause");
            } else {
                assert!(
                    got.same(&err),
                    "{name}: non-validation error must be returned unchanged"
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
            let wrapped = Error::wrap(Error::from(verdict.clone()), "ctx");
            assert!(
                !rememberable(&wrapped),
                "{verdict} depends on the batch or the state and must not be remembered"
            );
            // Mirrors `bridge.rejectIfValidation(candidate, validationFailure(wrapped))`:
            let vf = validation_failure(wrapped);
            let out = crate::chain_bridge::reject_if_validation_with(&rejected, &candidate, vf);
            assert!(
                out.find::<SideChainRejected>().is_none(),
                "{verdict} must come back untyped, got {out}"
            );
            assert_eq!(
                out.find::<VerifierError>(),
                Some(&verdict),
                "{verdict} must preserve its cause, got {out}"
            );
            assert_eq!(rejected.len(), 0, "{verdict} was remembered");
        }

        for verdict in [
            Error::from(VerifierError::MChangesHashInvalid),
            Error::from(VerifierError::MProducerInvalid),
            Error::foreign(VmError::AutoReceiveChangesHashMismatch),
            Error::sentinel(&ERR_SIDE_CHAIN_KNOWN_INVALID),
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
}
