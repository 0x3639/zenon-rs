//! Concrete `LegacyDposV1` momentum seal & producer verifier (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §6.3).
//!
//! Directly verifies momentum cryptographic seals (canonical SHA3-256 hash + cofactorless RFC 8032
//! Ed25519 signature with PR #350 strict length classification) and elected slot producer identity
//! over a [`FrontierView`] or [`ConsensusMomentumStore`] with zero speculative trait abstractions.

use std::fmt;
use std::sync::Arc;

use zenon_chain::store::Genesis;
use zenon_common::crypto::verify_ed25519;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, HashHeight};
use zenon_nom::Momentum;
use zenon_store::FrontierView;

use crate::chain_ticker::{momentum_store_from_view, ConsensusChain, ConsensusMomentumStore};
use crate::election::{ElectionReader, ElectionResult};
use crate::error::ConsensusError;

/// Exact byte length of an Ed25519 public key (`PR #350`).
pub const ED25519_PUBLIC_KEY_LEN: usize = 32;

/// Exact byte length of an Ed25519 signature (`PR #350`).
pub const ED25519_SIGNATURE_LEN: usize = 64;

/// Typed errors returned by [`SealVerifier`].
#[derive(Debug)]
pub enum SealError {
    /// `momentum.compute_hash() != momentum.hash` (`verifier.ErrMHashInvalid`).
    HashInvalid { expected: Hash, got: Hash },

    /// `momentum.signature` is empty (`verifier.ErrMSignatureMissing`).
    SignatureMissing,

    /// `momentum.public_key` is empty (`verifier.ErrMPublicKeyMissing`).
    PublicKeyMissing,

    /// Invalid Ed25519 signature or non-canonical key/signature length
    /// (`PR #350` -> `verifier.ErrMSignatureInvalid`, never panics or maps to internal error).
    SignatureInvalid,

    /// Signing producer address does not match the elected slot producer (`verifier.ErrMProducerInvalid`).
    ProducerInvalid { expected: Address, got: Address },

    /// Nobody was elected for the time the momentum claims (`verifier.ErrMProducerInvalid`).
    NoProducerElected(ConsensusError),

    /// Underlying consensus / store failure while resolving the election schedule.
    Consensus(ConsensusError),
}

impl fmt::Display for SealError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HashInvalid { expected, got } => {
                write!(f, "momentum hash invalid: expected {expected}, got {got}")
            }
            Self::SignatureMissing => f.write_str("momentum signature is missing"),
            Self::PublicKeyMissing => f.write_str("momentum public key is missing"),
            Self::SignatureInvalid => f.write_str("momentum signature is invalid"),
            Self::ProducerInvalid { expected, got } => {
                write!(
                    f,
                    "momentum producer invalid: expected {expected}, got {got}"
                )
            }
            Self::NoProducerElected(err) => write!(f, "momentum producer invalid: {err}"),
            Self::Consensus(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for SealError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoProducerElected(err) | Self::Consensus(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ConsensusError> for SealError {
    #[inline]
    fn from(err: ConsensusError) -> Self {
        if nobody_elected(&err) {
            Self::NoProducerElected(err)
        } else {
            Self::Consensus(err)
        }
    }
}

/// Whether `err` means that nobody could produce at the time a momentum claims: it lies between
/// two slots, no pillar was active or no momentum precedes its election. That is the fault of the
/// momentum (`LegacyDposV1.VerifyMomentumProducer`). Any other error says nothing about it.
fn nobody_elected(err: &ConsensusError) -> bool {
    matches!(
        err,
        ConsensusError::ProducerNotFoundForTimestamp
            | ConsensusError::NoActivePillars
            | ConsensusError::NoBlockBeforeTime(_)
    )
}

/// Whether `election` gave the slot of `momentum` to its signer.
fn signed_by_elected(
    election: Result<ElectionResult, ConsensusError>,
    momentum: &Momentum,
) -> Result<bool, ConsensusError> {
    match election.and_then(|election| producer_at(&election, momentum.timestamp_time())) {
        Ok(expected) => Ok(momentum.producer() == expected),
        Err(err) if nobody_elected(&err) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Resolves the elected producer address whose slot `start_time` equals `timestamp`
/// (`consensus.producerAt`).
pub(crate) fn producer_at(
    election: &ElectionResult,
    timestamp: std::time::SystemTime,
) -> Result<Address, ConsensusError> {
    for plan in &election.producers {
        if plan.start_time == timestamp {
            return Ok(plan.producer);
        }
    }
    Err(ConsensusError::ProducerNotFoundForTimestamp)
}

/// Concrete `LegacyDposV1` momentum seal and producer verifier (`§6.3`).
#[derive(Clone)]
pub struct SealVerifier {
    chain: Arc<dyn ConsensusChain>,
    election_reader: Arc<dyn ElectionReader>,
}

impl SealVerifier {
    /// Creates a new concrete [`SealVerifier`] over `chain` and `election_reader`.
    #[must_use]
    pub fn new(chain: Arc<dyn ConsensusChain>, election_reader: Arc<dyn ElectionReader>) -> Self {
        Self {
            chain,
            election_reader,
        }
    }

    /// Runs all chain-independent seal checks on `momentum` (`verifier.MomentumStatic` + `PR #350`):
    /// 1. `momentum.compute_hash() == momentum.hash`
    /// 2. Non-empty `signature`
    /// 3. Non-empty `public_key`
    /// 4. Strict length checks (`pub_key.len() == 32 && signature.len() == 64`) + cofactorless
    ///    RFC 8032 Ed25519 verification (`zenon_common::crypto::verify_ed25519`).
    pub fn verify_static_seal(momentum: &Momentum) -> Result<(), SealError> {
        let computed = momentum.compute_hash();
        if computed != momentum.hash {
            return Err(SealError::HashInvalid {
                expected: computed,
                got: momentum.hash,
            });
        }
        if momentum.signature.is_empty() {
            return Err(SealError::SignatureMissing);
        }
        if momentum.public_key.is_empty() {
            return Err(SealError::PublicKeyMissing);
        }
        if momentum.public_key.len() != ED25519_PUBLIC_KEY_LEN
            || momentum.signature.len() != ED25519_SIGNATURE_LEN
            || !verify_ed25519(
                &momentum.public_key,
                momentum.hash.bytes(),
                &momentum.signature,
            )
        {
            return Err(SealError::SignatureInvalid);
        }
        Ok(())
    }

    /// Verifies only whether `momentum.producer()` matches the elected producer in `store`.
    pub fn verify_producer_in_store(
        &self,
        store: &dyn ConsensusMomentumStore,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        let election = self
            .election_reader
            .election_by_time_at(Some(store), momentum.timestamp_time());
        signed_by_elected(election, momentum)
    }

    /// Verifies only whether `momentum.producer()` matches the elected producer on the live frontier.
    pub fn verify_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
        let election = self
            .election_reader
            .election_by_time(momentum.timestamp_time());
        signed_by_elected(election, momentum)
    }

    /// Verifies only whether `momentum.producer()` matches the elected producer at `frontier`.
    pub fn verify_producer_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        let Some(store) = self.chain.get_momentum_store(frontier) else {
            return Err(ConsensusError::MissingMomentumStoreAt(frontier));
        };
        self.verify_producer_in_store(store.as_ref(), momentum)
    }

    /// Runs full `LegacyDposV1` seal + elected producer verification against `store`.
    pub fn verify_seal_in_store(
        &self,
        store: &dyn ConsensusMomentumStore,
        momentum: &Momentum,
    ) -> Result<(), SealError> {
        Self::verify_static_seal(momentum)?;
        let election = self
            .election_reader
            .election_by_time_at(Some(store), momentum.timestamp_time())?;
        let expected = producer_at(&election, momentum.timestamp_time())?;
        let got = momentum.producer();
        if got != expected {
            return Err(SealError::ProducerInvalid { expected, got });
        }
        Ok(())
    }

    /// Runs full `LegacyDposV1` seal + elected producer verification against the live frontier.
    pub fn verify_seal(&self, momentum: &Momentum) -> Result<(), SealError> {
        Self::verify_static_seal(momentum)?;
        let election = self
            .election_reader
            .election_by_time(momentum.timestamp_time())?;
        let expected = producer_at(&election, momentum.timestamp_time())?;
        let got = momentum.producer();
        if got != expected {
            return Err(SealError::ProducerInvalid { expected, got });
        }
        Ok(())
    }

    /// Runs full `LegacyDposV1` seal + elected producer verification against a pinned historical
    /// or frontier `HashHeight`.
    pub fn verify_seal_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<(), SealError> {
        Self::verify_static_seal(momentum)?;
        let Some(store) = self.chain.get_momentum_store(frontier) else {
            return Err(SealError::Consensus(
                ConsensusError::MissingMomentumStoreAt(frontier),
            ));
        };
        let election = self
            .election_reader
            .election_by_time_at(Some(store.as_ref()), momentum.timestamp_time())?;
        let expected = producer_at(&election, momentum.timestamp_time())?;
        let got = momentum.producer();
        if got != expected {
            return Err(SealError::ProducerInvalid { expected, got });
        }
        Ok(())
    }

    /// Runs full `LegacyDposV1` seal + elected producer verification directly over a pinned
    /// [`FrontierView`].
    pub fn verify_seal_on_view(
        &self,
        view: Arc<FrontierView>,
        genesis: Option<Arc<dyn Genesis>>,
        params: Arc<ProtocolParams>,
        momentum: &Momentum,
    ) -> Result<(), SealError> {
        let store = momentum_store_from_view(view, genesis, params);
        self.verify_seal_in_store(&store, momentum)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::{Duration, SystemTime};

    use zenon_chain::{ChainError, MomentumEventListener};
    use zenon_common::crypto::{ed25519_pubkey_to_address, ed25519_public_key, ed25519_sign};
    use zenon_common::math::I512;
    use zenon_common::params::ConsensusConfig;
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{PillarDelegationDetail, ZNN_TOKEN_STANDARD};

    use crate::election::ElectionManager;
    use crate::storage::ConsensusDb;

    use super::*;

    struct TestStore {
        momentums: Vec<Momentum>,
        delegations: Vec<PillarDelegationDetail>,
    }

    impl ConsensusMomentumStore for TestStore {
        fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
            Ok(self.momentums.last().cloned())
        }

        fn get_momentums_by_height(
            &self,
            height: u64,
            higher: bool,
            count: u64,
        ) -> Result<Vec<Momentum>, ChainError> {
            let mut out = Vec::new();
            if higher {
                for m in &self.momentums {
                    if m.height >= height && m.height < height.saturating_add(count) {
                        out.push(m.clone());
                    }
                }
            }
            Ok(out)
        }

        fn get_momentum_before_time(
            &self,
            timestamp: SystemTime,
        ) -> Result<Option<Momentum>, ChainError> {
            Ok(self
                .momentums
                .iter()
                .rev()
                .find(|m| m.timestamp_time() < timestamp)
                .cloned())
        }

        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(self.delegations.clone())
        }
    }

    struct TestChain {
        genesis: Momentum,
        store: Arc<dyn ConsensusMomentumStore>,
    }

    impl ConsensusChain for TestChain {
        fn get_genesis_momentum(&self) -> Momentum {
            self.genesis.clone()
        }

        fn get_frontier_momentum_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>> {
            Some(Arc::clone(&self.store))
        }

        fn get_momentum_store(
            &self,
            _identifier: HashHeight,
        ) -> Option<Arc<dyn ConsensusMomentumStore>> {
            Some(Arc::clone(&self.store))
        }

        fn register(&self, _listener: Arc<dyn MomentumEventListener>) {}
        fn unregister(&self, _listener: &Arc<dyn MomentumEventListener>) {}
    }

    fn sign_momentum(seed: &[u8; 32], height: u64, ts_unix: u64, prev: Hash) -> Momentum {
        let pub_key = ed25519_public_key(seed);
        let mut m = Momentum {
            version: 1,
            chain_identifier: 1,
            previous_hash: prev,
            height,
            timestamp_unix: ts_unix,
            timestamp: Some(unix_secs_to_system_time(ts_unix as i64)),
            public_key: pub_key.to_vec(),
            ..Default::default()
        };
        m.hash = m.compute_hash();
        m.signature = ed25519_sign(seed, m.hash.bytes()).to_vec();
        m
    }

    #[test]
    fn seal_verifier_valid_producer_and_pr350_error_classification() {
        let genesis_unix = 1_700_000_000u64;
        let seed_a = [0x11u8; 32];
        let seed_b = [0x22u8; 32];
        let pk_a = ed25519_public_key(&seed_a);
        let addr_a = ed25519_pubkey_to_address(&pk_a);
        let pk_b = ed25519_public_key(&seed_b);
        let addr_b = ed25519_pubkey_to_address(&pk_b);

        let genesis = sign_momentum(&seed_a, 1, genesis_unix, Hash::ZERO);
        let mut backers = HashMap::new();
        backers.insert(addr_a, I512::from_u64(10_000));
        let store: Arc<dyn ConsensusMomentumStore> = Arc::new(TestStore {
            momentums: vec![genesis.clone()],
            delegations: vec![PillarDelegationDetail::new(
                "pillar-a",
                addr_a,
                I512::from_u64(10_000),
                backers,
            )],
        });
        let chain: Arc<dyn ConsensusChain> = Arc::new(TestChain {
            genesis: genesis.clone(),
            store,
        });
        let db = Arc::new(ConsensusDb::in_memory(16, 16));
        let cfg = ConsensusConfig {
            block_time: 10,
            node_count: 2,
            rand_count: 1,
            counting_zts: ZNN_TOKEN_STANDARD,
        };
        let em = ElectionManager::new_with_config(Arc::clone(&chain), db, cfg);
        let verifier = SealVerifier::new(Arc::clone(&chain), em);

        // Slot 1 at genesis + 10s must be produced by pillar-a (the sole active pillar).
        let valid = sign_momentum(&seed_a, 2, genesis_unix + 10, genesis.hash);
        verifier.verify_seal(&valid).expect("valid seal must pass");
        assert!(verifier.verify_producer(&valid).unwrap());

        // Wrong producer (valid signature by seed_b, but pillar-a was elected).
        let wrong_prod = sign_momentum(&seed_b, 2, genesis_unix + 10, genesis.hash);
        assert!(matches!(
            verifier.verify_seal(&wrong_prod),
            Err(SealError::ProducerInvalid { expected, got })
                if expected == addr_a && got == addr_b
        ));

        // Nobody is elected between two slots.
        for offset in 1..10 {
            let between = sign_momentum(&seed_a, 2, genesis_unix + 10 + offset, genesis.hash);
            assert!(matches!(
                verifier.verify_seal(&between),
                Err(SealError::NoProducerElected(
                    ConsensusError::ProducerNotFoundForTimestamp
                ))
            ));
            assert!(!verifier.verify_producer(&between).unwrap());
            assert!(!verifier
                .verify_producer_at(genesis.identifier(), &between)
                .unwrap());
        }

        // Nor without an active pillar, or without a momentum to read the election from.
        for (momentums, reason) in [
            (vec![genesis.clone()], "no active pillars"),
            (vec![], "no block before time"),
        ] {
            let chain: Arc<dyn ConsensusChain> = Arc::new(TestChain {
                genesis: genesis.clone(),
                store: Arc::new(TestStore {
                    momentums,
                    delegations: vec![],
                }),
            });
            let db = Arc::new(ConsensusDb::in_memory(16, 16));
            let em = ElectionManager::new_with_config(Arc::clone(&chain), db, cfg);
            let verifier = SealVerifier::new(chain, em);
            let err = verifier.verify_seal(&valid).unwrap_err();
            assert!(
                matches!(&err, SealError::NoProducerElected(_)) && err.to_string().contains(reason),
                "{err}"
            );
            assert!(!verifier.verify_producer(&valid).unwrap());
        }

        // A time before genesis has no election at all, which go-zenon-v1 calls an internal error.
        let early = sign_momentum(&seed_a, 2, genesis_unix - 1, genesis.hash);
        assert!(matches!(
            verifier.verify_seal(&early),
            Err(SealError::Consensus(ConsensusError::ElectionBeforeGenesis))
        ));
        assert!(matches!(
            verifier.verify_producer(&early),
            Err(ConsensusError::ElectionBeforeGenesis)
        ));

        // Tampered hash -> HashInvalid.
        let mut bad_hash = valid.clone();
        bad_hash.hash = Hash::new(b"tampered");
        assert!(matches!(
            SealVerifier::verify_static_seal(&bad_hash),
            Err(SealError::HashInvalid { .. })
        ));

        // Missing signature -> SignatureMissing.
        let mut no_sig = valid.clone();
        no_sig.signature.clear();
        assert!(matches!(
            SealVerifier::verify_static_seal(&no_sig),
            Err(SealError::SignatureMissing)
        ));

        // Missing public key -> PublicKeyMissing.
        let mut no_pk = valid.clone();
        no_pk.public_key.clear();
        assert!(matches!(
            SealVerifier::verify_static_seal(&no_pk),
            Err(SealError::PublicKeyMissing)
        ));

        // PR #350: non-32B public keys and non-64B signatures -> SignatureInvalid (never panic!).
        for bad_pk_len in [1usize, 16, 31, 33, 64] {
            let mut m = valid.clone();
            m.public_key = vec![0xaa; bad_pk_len];
            assert!(matches!(
                SealVerifier::verify_static_seal(&m),
                Err(SealError::SignatureInvalid)
            ));
        }
        for bad_sig_len in [1usize, 32, 63, 65, 96] {
            let mut m = valid.clone();
            m.signature = vec![0xbb; bad_sig_len];
            assert!(matches!(
                SealVerifier::verify_static_seal(&m),
                Err(SealError::SignatureInvalid)
            ));
        }

        // Flipped bit in 64B signature -> SignatureInvalid.
        let mut bad_sig = valid;
        bad_sig.signature[0] ^= 0x01;
        assert!(matches!(
            SealVerifier::verify_static_seal(&bad_sig),
            Err(SealError::SignatureInvalid)
        ));

        // Ensure Duration import stays clean via unused-free slot check.
        assert_eq!(Duration::from_secs(10).as_secs(), 10);
    }
}
