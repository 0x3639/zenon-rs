//! Which peer a failed import is held against (go-zenon-v1 `BatchAttribution`).

use std::sync::Arc;

use zenon_nom::{DetailedMomentum, DYNAMIC_PLASMA_MOMENTUM_VERSION};
use zenon_vm::verifier::VerifierError;

use crate::error::ProtocolError;

/// The peers a batch is held against. One peer's hash list ordered it, but its momentums may
/// come from several, each answering only for the bytes it served.
#[derive(Debug, Clone)]
pub struct BatchAttribution {
    /// The peer whose hash list ordered the batch.
    pub session: Arc<str>,
    /// Who delivered each momentum.
    pub deliverers: Vec<Arc<str>>,
}

impl BatchAttribution {
    fn deliverer_at(&self, index: usize) -> &Arc<str> {
        self.deliverers.get(index).unwrap_or(&self.session)
    }

    /// The peer `err`, met at `batch[index]`, belongs to, or `None` when it says nothing about
    /// any peer.
    ///
    /// A momentum that is not what its hash names was forged by whoever delivered it. What the
    /// hash list alone decides belongs to the peer that sent the list: the batch does not chain,
    /// or the header of a momentum is invalid whatever comes with it. Everything else concerns
    /// bytes the hash does not fix and belongs to the deliverer, so a peer serving altered bytes
    /// under a listed hash never gets the one that listed it punished.
    pub fn culprit(
        &self,
        batch: &[Arc<DetailedMomentum>],
        index: usize,
        err: &ProtocolError,
    ) -> Option<&Arc<str>> {
        if !is_verdict(err) {
            return None;
        }
        if err.is_batch_rejected() {
            return Some(match batch.iter().position(|dm| forged(dm)) {
                Some(at) => self.deliverer_at(at),
                None => &self.session,
            });
        }
        let Some(detailed) = batch.get(index) else {
            return Some(&self.session);
        };
        Some(if decided_by_hash(detailed, err) {
            &self.session
        } else {
            self.deliverer_at(index)
        })
    }
}

fn forged(detailed: &DetailedMomentum) -> bool {
    detailed.momentum.compute_hash() != detailed.momentum.hash
}

/// Reports whether `err` is a verdict on what a peer served, rather than a failure of this node
/// or a batch that says nothing.
fn is_verdict(err: &ProtocolError) -> bool {
    if err.is_import_deferred()
        || err.is_canonical_state_uncertain()
        || err.is_unimplemented_spork()
        || err.verifier_error().is_some_and(VerifierError::is_internal)
    {
        return false;
    }
    err.quarantines_peer()
        || err.is_validation_tagged()
        || err
            .verifier_error()
            .is_some_and(VerifierError::is_validation_error)
}

/// Reports whether the hash of `detailed` alone decides `err`: a verdict on its header that
/// holds for ever and for any body (go-zenon-v1 `shouldBlacklistMomentumHash`). A signature,
/// key or producer verdict is not one, since the hash fixes none of them, and neither is a
/// verdict on the clock.
pub(crate) fn decided_by_hash(detailed: &DetailedMomentum, err: &ProtocolError) -> bool {
    if err.is_uncommitted_body() || forged(detailed) {
        return false;
    }
    if err.is_side_chain_known_invalid() {
        return true;
    }
    let momentum = &detailed.momentum;
    err.verifier_error().is_some_and(|verdict| match verdict {
        // A V1 hash leaves the prices out.
        VerifierError::MFusionPriceMismatch { .. } | VerifierError::MWorkPriceMismatch { .. } => {
            momentum.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION
        }
        // Unless the momentum is empty this depends on the account-blocks served with it.
        VerifierError::MChangesHashInvalid => momentum.content.0.is_empty(),
        verdict => is_header_verdict(verdict),
    })
}

/// Reports whether `verdict` is one on the header, which the hash of a momentum can decide
/// (go-zenon-v1 `isPureHashCommittedHeaderVerdict`).
pub(crate) fn is_header_verdict(verdict: &VerifierError) -> bool {
    matches!(
        verdict,
        VerifierError::MVersionMissing
            | VerifierError::MVersionInvalid
            // Raised for the header. The `M` variants are raised for account-blocks.
            | VerifierError::AbChainIdentifierMissing
            | VerifierError::AbChainIdentifierMismatch { .. }
            | VerifierError::MDataMustBeZero
            | VerifierError::MContentTooBig
            | VerifierError::MTimestampMissing
            | VerifierError::MTimestampNotIncreasing
            | VerifierError::MPrevHashMissing
            | VerifierError::MNotGenesis
            | VerifierError::MPreviousMissing
            | VerifierError::MMinimumValueInvalid
            | VerifierError::MFusionPriceMismatch { .. }
            | VerifierError::MWorkPriceMismatch { .. }
            | VerifierError::MChangesHashInvalid
            | VerifierError::MStaleAcknowledgement
            | VerifierError::MStaleAcknowledgementMissing
    )
}

#[cfg(test)]
mod tests {
    use zenon_chain::ChainError;
    use zenon_common::types::{Address, Hash};
    use zenon_nom::{AccountBlock, Momentum, MomentumContent};

    use super::*;
    use crate::tests::fatal_chain_errors;

    const SESSION: &str = "session";
    const HELPER: &str = "helper";

    fn chain_of(n: u64, version: u64) -> Vec<Arc<DetailedMomentum>> {
        let mut previous_hash = Hash::ZERO;
        (1..=n)
            .map(|height| {
                let mut raw = [0u8; 20];
                raw[..8].copy_from_slice(&height.to_be_bytes());
                let block = AccountBlock {
                    address: Address::from_bytes(&raw).expect("address"),
                    height,
                    ..Default::default()
                };
                let mut momentum = Momentum {
                    version,
                    height,
                    previous_hash,
                    content: MomentumContent(vec![block.header()]),
                    ..Default::default()
                };
                momentum.hash = momentum.compute_hash();
                previous_hash = momentum.hash;
                Arc::new(DetailedMomentum::new(momentum, vec![block]))
            })
            .collect()
    }

    /// Other bytes under the hash of `genuine`.
    fn forged_under(genuine: &DetailedMomentum) -> Arc<DetailedMomentum> {
        let mut momentum = genuine.momentum.clone();
        momentum.previous_hash = Hash::new(b"forged");
        Arc::new(DetailedMomentum::new(
            momentum,
            genuine.account_blocks.clone(),
        ))
    }

    fn delivered_by(ids: &[&str]) -> BatchAttribution {
        BatchAttribution {
            session: Arc::from(SESSION),
            deliverers: ids.iter().map(|id| Arc::from(*id)).collect(),
        }
    }

    fn refused() -> ProtocolError {
        ProtocolError::batch_rejected(ProtocolError::msg("does not chain"))
    }

    fn rejected(at: &DetailedMomentum, cause: VerifierError) -> ProtocolError {
        ProtocolError::side_chain_rejected(at.momentum.identifier(), cause.into())
    }

    /// Port of `TestBatchAttribution_LUP184_Culprit`.
    #[test]
    fn culprit_is_the_deliverer_unless_the_hash_list_decides() {
        let chain = chain_of(3, 1);
        let forged = vec![
            Arc::clone(&chain[0]),
            forged_under(&chain[1]),
            Arc::clone(&chain[2]),
        ];
        let gap = vec![Arc::clone(&chain[0]), Arc::clone(&chain[2])];
        let mixed = delivered_by(&[SESSION, HELPER, SESSION]);
        let by_helper = delivered_by(&[HELPER, HELPER]);
        let unnamed = delivered_by(&[SESSION]);
        // As the bridge reports a candidate it remembers.
        let known = || {
            let cause = ProtocolError::SideChainKnownInvalid;
            ProtocolError::side_chain_rejected(chain[1].momentum.identifier(), cause)
        };

        let cases: Vec<(&str, &BatchAttribution, &[_], usize, ProtocolError, _)> = vec![
            (
                "bytes not what their hash names",
                &mixed,
                &forged,
                1,
                rejected(&forged[1], VerifierError::MHashInvalid),
                HELPER,
            ),
            (
                "signature over a genuine header",
                &mixed,
                &chain,
                1,
                rejected(&chain[1], VerifierError::MSignatureInvalid),
                HELPER,
            ),
            (
                "producer of a genuine header",
                &mixed,
                &chain,
                1,
                rejected(&chain[1], VerifierError::MProducerInvalid),
                HELPER,
            ),
            (
                "uncommitted body",
                &mixed,
                &chain,
                1,
                ProtocolError::uncommitted_body(
                    chain[1].momentum.identifier(),
                    VerifierError::MDataMustBeZero.into(),
                ),
                HELPER,
            ),
            (
                "header verdict fixed by the hash",
                &mixed,
                &chain,
                1,
                rejected(&chain[1], VerifierError::MDataMustBeZero),
                SESSION,
            ),
            (
                "header verdict over forged bytes",
                &mixed,
                &forged,
                1,
                rejected(&forged[1], VerifierError::MDataMustBeZero),
                HELPER,
            ),
            ("hash rejected before", &mixed, &chain, 1, known(), SESSION),
            (
                "forged bytes under a hash rejected before",
                &mixed,
                &forged,
                1,
                known(),
                HELPER,
            ),
            ("does not chain", &by_helper, &gap, 1, refused(), SESSION),
            (
                "does not chain because of forged bytes",
                &mixed,
                &forged,
                2,
                refused(),
                HELPER,
            ),
            (
                "deliverer unknown",
                &unnamed,
                &chain,
                1,
                rejected(&chain[1], VerifierError::MSignatureInvalid),
                SESSION,
            ),
            (
                "index out of range",
                &mixed,
                &chain,
                7,
                rejected(&chain[1], VerifierError::MSignatureInvalid),
                SESSION,
            ),
        ];
        for (name, attribution, batch, index, err, want) in cases {
            let got = attribution.culprit(batch, index, &err);
            assert_eq!(got.map(|id| &**id), Some(want), "{name}");
        }
    }

    /// The cases of `TestImportFailureCulprit_LUP184` that belong to nobody.
    #[test]
    fn failures_of_this_node_have_no_culprit() {
        let chain = chain_of(2, 1);
        let attribution = delivered_by(&[HELPER, HELPER]);
        let io = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
        for err in [
            ProtocolError::msg("local store failure"),
            ProtocolError::msg(io.to_string()),
            ProtocolError::ShuttingDown,
            ProtocolError::batch_misplaced(ProtocolError::msg("unknown previous")),
            ProtocolError::batch_inconclusive(ProtocolError::msg("tail 5 <= frontier 7")),
            ProtocolError::from(VerifierError::Internal("apply".into())),
            rejected(&chain[1], VerifierError::Internal("apply".into())),
            ProtocolError::from(VerifierError::descendant_verify(VerifierError::Internal(
                "apply".into(),
            ))),
            ChainError::AdmissionCancelled.into(),
            ChainError::AdmissionCancelledDuringReorg.into(),
        ] {
            assert_eq!(attribution.culprit(&chain, 1, &err), None, "{err}");
        }
        // This node cannot go on, whoever served the momentum and whatever else the error says.
        for err in fatal_chain_errors() {
            let id = chain[1].momentum.identifier();
            let tagged = ProtocolError::side_chain_rejected(id, err.clone());
            for err in [err, tagged] {
                assert_eq!(attribution.culprit(&chain, 1, &err), None, "{err}");
            }
        }
    }

    /// Port of the `shouldBlacklistMomentumHash` rules: only what the hash fixes for ever, and
    /// for any body, is held against the peer that listed it.
    #[test]
    fn only_what_the_hash_commits_to_is_decided_by_it() {
        let v1 = chain_of(1, 1).remove(0);
        let v2 = chain_of(1, DYNAMIC_PLASMA_MOMENTUM_VERSION).remove(0);
        let mut bare = Momentum {
            version: 1,
            height: 1,
            ..Default::default()
        };
        bare.hash = bare.compute_hash();
        let bare = Arc::new(DetailedMomentum::new(bare, Vec::new()));

        let price = || VerifierError::MFusionPriceMismatch { have: 1, want: 2 };
        let work = || VerifierError::MWorkPriceMismatch { have: 1, want: 2 };
        let cases = [
            ("price of a V2 momentum", &v2, price(), true),
            ("price a V1 hash leaves out", &v1, price(), false),
            ("work price of a V2 momentum", &v2, work(), true),
            ("work price a V1 hash leaves out", &v1, work(), false),
            (
                "changes hash of an empty momentum",
                &bare,
                VerifierError::MChangesHashInvalid,
                true,
            ),
            (
                "changes hash of a momentum with content",
                &v1,
                VerifierError::MChangesHashInvalid,
                false,
            ),
            (
                "previous momentum",
                &v1,
                VerifierError::MPreviousMissing,
                true,
            ),
            (
                "timestamp order",
                &v1,
                VerifierError::MTimestampNotIncreasing,
                true,
            ),
            ("clock", &v1, VerifierError::MTimestampInTheFuture, false),
            ("public key", &v1, VerifierError::MPublicKeyMissing, false),
        ];
        for (name, detailed, cause, want) in cases {
            let err = rejected(detailed, cause);
            assert_eq!(decided_by_hash(detailed, &err), want, "{name}");
        }
        let forged = forged_under(&v1);
        let err = rejected(&forged, VerifierError::MDataMustBeZero);
        assert!(!decided_by_hash(&forged, &err), "forged bytes");
    }
}
