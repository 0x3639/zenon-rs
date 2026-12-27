//! Which network a start is for: its genesis and protocol parameters (go-zenon-v1
//! `internal/node/node.go`: `loadGenesisConfig`, `resolveParams` and the part of
//! `initGenesisIfNeeded` that concerns the genesis config; the database part is
//! [`Chain::init_genesis`](zenon_chain::Chain::init_genesis)).

use std::sync::Arc;

use zenon_abi::abi::go_utf8_lossy;
use zenon_chain::{Genesis, PLASMA_PROFILE_METADATA_KEY, SPORK_ADDRESS_METADATA_KEY};
use zenon_common::go_fmt::go_quote;
use zenon_common::letter_case::to_lower;
use zenon_common::logs::targets;
use zenon_common::params::{
    chain_of_genesis, PlasmaProfile, ProtocolParams, ALPHANET_CHAIN_IDENTIFIER,
};
use zenon_common::types::{Address, Hash, ADDRESS_SIZE};
use zenon_common::zinfo;
use zenon_genesis::{
    check_genesis, embedded_genesis, load_genesis_file, new_genesis, GenesisConfig,
};
use zenon_nom::{Momentum, MomentumTransaction};
use zenon_store::VersionedStore;

use crate::zenon::config::ZenonConfig;
use crate::zenon::interfaces::ZenonError;

/// Resolves the genesis and the parameters `cfg` selects for the database `store`.
///
/// The order of the checks is Go's: the first failure is the one the operator sees.
pub(crate) fn resolve_network(
    cfg: &ZenonConfig,
    store: &VersionedStore,
) -> Result<(Arc<dyn Genesis>, Arc<ProtocolParams>), ZenonError> {
    let height = store.frontier_view().frontier().height;
    let config = load_genesis_config(cfg, height)?;

    let profile = PlasmaProfile::from_name(&cfg.plasma_profile).ok_or_else(|| {
        other(format!(
            "node: invalid configuration: unsupported PlasmaProfile {}",
            go_quote(&cfg.plasma_profile)
        ))
    })?;
    if let Some(timestamp) = config.as_ref().map(|c| c.genesis_timestamp_sec) {
        if timestamp < 0 {
            return Err(other(format!(
                "invalid protocol parameters: GenesisTimestampSec {timestamp} must be >= 0"
            )));
        }
    }
    if cfg.params.is_some() && profile != PlasmaProfile::Default {
        return Err(other(format!(
            "node: non-default PlasmaProfile cannot be combined with explicit Options.Params: \
             PlasmaProfile {}",
            go_quote(&cfg.plasma_profile)
        )));
    }

    let source = match config {
        Some(config) => Source::Config(config),
        None => Source::Stored(StoredGenesis::read(store, height)?),
    };
    let (chain_identifier, spork_address) = match &source {
        Source::Config(config) => {
            let chain_identifier = chain_of_genesis(config.chain_identifier);
            (chain_identifier, config.spork_address)
        }
        Source::Stored(genesis) => (genesis.chain_identifier(), genesis.get_spork_address()),
    };
    let mut params = match &cfg.params {
        Some(params) => ProtocolParams::clone(params),
        None => {
            check_plasma_profile(cfg, profile, chain_identifier, store, height)?;
            ProtocolParams::default().with_plasma_profile(profile)
        }
    };
    if params.spork_address.is_none() {
        params.spork_address = spork_address;
    }

    let genesis: Arc<dyn Genesis> = match source {
        Source::Config(config) => {
            check_genesis(Some(&config)).map_err(|err| {
                other(match height {
                    0 => format!("node: check genesis: {err}"),
                    _ => format!(
                        "node: supplied genesis config does not match persisted height-1 genesis: \
                         check genesis: {err}"
                    ),
                })
            })?;
            if height == 0 {
                check_genesis_sporks(&config, &params)?;
            }
            new_genesis(&config)
        }
        Source::Stored(genesis) => Arc::new(genesis),
    };
    Ok((genesis, Arc::new(params)))
}

enum Source {
    Config(GenesisConfig),
    Stored(StoredGenesis),
}

/// The configured genesis; without one the embedded Alphanet genesis for a new database, and
/// `None` for an existing database, which knows its own.
fn load_genesis_config(
    cfg: &ZenonConfig,
    height: u64,
) -> Result<Option<GenesisConfig>, ZenonError> {
    if let Some(config) = &cfg.genesis_config {
        return Ok(Some(GenesisConfig::clone(config)));
    }
    if !cfg.genesis_file.is_empty() {
        let config = load_genesis_file(&cfg.genesis_file).map_err(|err| other(err.to_string()))?;
        zinfo!(target: targets::NODE, path = %cfg.genesis_file, "loaded genesis file");
        return Ok(Some(config));
    }
    if height >= 1 {
        zinfo!(target: targets::NODE, "using the genesis of the existing database");
        return Ok(None);
    }
    zinfo!(target: targets::NODE, "using embedded genesis");
    Ok(Some(embedded_genesis().clone()))
}

/// Refuses a profile Alphanet does not allow, and one that is not the profile the database was
/// created with: nodes of one network would compute different plasma prices.
fn check_plasma_profile(
    cfg: &ZenonConfig,
    profile: PlasmaProfile,
    chain_identifier: u64,
    store: &VersionedStore,
    height: u64,
) -> Result<(), ZenonError> {
    if chain_identifier == ALPHANET_CHAIN_IDENTIFIER {
        if profile == PlasmaProfile::Default {
            return Ok(());
        }
        return Err(other(format!(
            "node: non-default PlasmaProfile is forbidden on Alphanet mainnet: PlasmaProfile {} is \
             not allowed on Alphanet (chainIdentifier={chain_identifier}); use on-chain \
             Plasma.SetVariables",
            go_quote(&cfg.plasma_profile)
        )));
    }
    if height >= 1 {
        let raw = store
            .get_metadata(PLASMA_PROFILE_METADATA_KEY)
            .map_err(|err| other(format!("node: read persisted plasma profile: {err}")))?
            .unwrap_or_default();
        let mut persisted = to_lower(go_utf8_lossy(&raw).trim());
        if persisted.is_empty() {
            // Databases older than the setting.
            persisted = PlasmaProfile::Default.name().into();
        }
        if persisted != profile.name() {
            return Err(other(format!(
                "node: PlasmaProfile does not match persisted store metadata: configured={} \
                 persisted={}",
                go_quote(profile.name()),
                go_quote(&persisted)
            )));
        }
    }
    if profile != PlasmaProfile::Default {
        zinfo!(
            target: targets::NODE,
            profile = profile.name(),
            chain_identifier = chain_identifier,
            "using non-default Dynamic Plasma fallback profile for non-Alphanet chain"
        );
    }
    Ok(())
}

/// `checkGenesisConfigUnimplementedSporks`: a new database is not even started on them.
fn check_genesis_sporks(config: &GenesisConfig, params: &ProtocolParams) -> Result<(), ZenonError> {
    let sporks = config.spork_config.iter().flat_map(|c| &c.sporks);
    let unknown: Vec<String> = sporks
        .flatten()
        .flatten()
        .filter(|s| s.activated && s.enforcement_height <= 1 && !params.is_spork_implemented(&s.id))
        .map(|s| format!("{}(height={})", s.id, s.enforcement_height))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(other(format!(
        "node: detected unimplemented spork(s) pre-activated in genesis: {}",
        unknown.join(", ")
    )))
}

/// The genesis of an existing database, read back from it: a restart needs no genesis file.
struct StoredGenesis {
    momentum: Momentum,
    spork_address: Address,
}

impl StoredGenesis {
    fn read(store: &VersionedStore, height: u64) -> Result<Self, ZenonError> {
        let key = go_quote(&String::from_utf8_lossy(SPORK_ADDRESS_METADATA_KEY));
        let missing = |detail: String| {
            other(format!(
                "node: persisted genesis spork address metadata is missing or invalid: key {key} \
                 {detail}"
            ))
        };
        let raw = store
            .get_metadata(SPORK_ADDRESS_METADATA_KEY)
            .map_err(|err| other(format!("node: read persisted genesis spork address: {err}")))?
            .ok_or_else(|| {
                missing(format!(
                    "not found on height-{height} store (restart once with the original \
                     GenesisFile to verify and re-bind)"
                ))
            })?;
        let spork_address = Address::from_bytes(&raw).map_err(|_| {
            missing(format!(
                "has invalid length {} (want {ADDRESS_SIZE}; restore from backup or resync)",
                raw.len()
            ))
        })?;

        let read = |err: String| other(format!("node: read persisted height-1 momentum: {err}"));
        let bytes = store
            .frontier_view()
            .read_momentum(1)
            .map_err(|err| read(err.to_string()))?
            .ok_or_else(|| read("not found".into()))?;
        let momentum = Momentum::deserialize(&bytes).map_err(|err| read(err.to_string()))?;
        if i64::try_from(momentum.timestamp_unix).is_err() {
            return Err(other(format!(
                "invalid protocol parameters: persisted genesis timestamp {} exceeds int64 max",
                momentum.timestamp_unix
            )));
        }
        Ok(Self {
            momentum,
            spork_address,
        })
    }
}

impl Genesis for StoredGenesis {
    fn chain_identifier(&self) -> u64 {
        chain_of_genesis(self.momentum.chain_identifier)
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        hash == self.momentum.hash
    }

    fn get_genesis_momentum(&self) -> Momentum {
        self.momentum.clone()
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        // The database already has the changes, and only a new one asks for them.
        MomentumTransaction {
            momentum: self.momentum.clone(),
            changes: None,
            account_blocks: None,
        }
    }

    fn get_spork_address(&self) -> Option<Address> {
        Some(self.spork_address)
    }
}

fn other(message: String) -> ZenonError {
    ZenonError::Other(message)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use zenon_abi::definition::{PlasmaVariables, Spork};
    use zenon_chain::Chain;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::math::WireInt;
    use zenon_common::types::{ZERO_ADDRESS, ZNN_TOKEN_STANDARD};
    use zenon_genesis::mock;
    use zenon_nom::AccountBlock;
    use zenon_store::StoreConfig;

    use super::*;
    use crate::rpc::api::embedded::PlasmaApi;
    use crate::zenon::mock::{MockZenon as _, MockZenonImpl, SKIP_VM_CHANGES};
    use crate::zenon::{new_zenon, Zenon, ZenonImpl};

    const TIMESTAMP: i64 = 1_700_000_000;

    fn scratch() -> ScratchDir {
        ScratchDir::new("zenon-node-genesis").expect("tempdir")
    }

    fn network(chain_identifier: u64) -> GenesisConfig {
        let mut config = mock::EMBEDDED_GENESIS.clone();
        config.chain_identifier = chain_identifier;
        config.genesis_timestamp_sec = TIMESTAMP;
        config
    }

    fn node_config(dir: &Path, genesis: Option<&GenesisConfig>, profile: &str) -> ZenonConfig {
        ZenonConfig {
            data_dir: dir.to_path_buf(),
            genesis_config: genesis.cloned().map(Arc::new),
            plasma_profile: profile.into(),
            ..ZenonConfig::default()
        }
    }

    /// Opens the core, hands it to `check` and closes it again.
    fn start(cfg: ZenonConfig, check: impl FnOnce(&ZenonImpl)) -> Result<(), String> {
        let z = new_zenon(cfg).map_err(|err| err.to_string())?;
        Zenon::init(&*z).expect("init");
        check(&z);
        z.close_unstarted().expect("close");
        Ok(())
    }

    fn refused(cfg: ZenonConfig) -> String {
        start(cfg, |_| {}).expect_err("the start must be refused")
    }

    /// Height and the two metadata records of the database in `dir`.
    fn stored(dir: &Path) -> (u64, Option<Vec<u8>>, Option<Vec<u8>>) {
        let store = open(dir);
        (
            store.frontier_view().frontier().height,
            store.get_metadata(PLASMA_PROFILE_METADATA_KEY).unwrap(),
            store.get_metadata(SPORK_ADDRESS_METADATA_KEY).unwrap(),
        )
    }

    fn open(dir: &Path) -> VersionedStore {
        VersionedStore::open_redb(&dir.join("nom"), StoreConfig::default()).expect("open store")
    }

    /// A height-1 database without metadata records, as older versions could leave behind.
    fn seed_height_one(dir: &Path, genesis: &GenesisConfig) {
        let params = ProtocolParams::default().with_spork_address(genesis.spork_address);
        let chain = Chain::with_params(
            open(dir),
            "seed",
            false,
            Some(new_genesis(genesis)),
            Arc::new(params),
        );
        chain.init().expect("init");
        chain.stop().expect("stop");
        drop(chain);
        assert_eq!(stored(dir), (1, None, None));
    }

    /// go-zenon-v1 `TestNodeHighTPSPlasmaProfileNonAlphanetAndAlphanetGuard/alphanet_refuses_*`.
    #[test]
    fn alphanet_refuses_every_other_profile_and_records_none() {
        let dir = scratch();
        let alphanet = network(1);
        assert_eq!(
            refused(node_config(dir.path(), Some(&alphanet), " Flat")),
            "node: non-default PlasmaProfile is forbidden on Alphanet mainnet: PlasmaProfile \
             \" Flat\" is not allowed on Alphanet (chainIdentifier=1); use on-chain \
             Plasma.SetVariables"
        );
        assert_eq!(stored(dir.path()), (0, None, None));

        let address = alphanet.spork_address.map(|a| a.bytes().to_vec());
        start(node_config(dir.path(), Some(&alphanet), "default"), |z| {
            assert_eq!(z.params().plasma_profile, PlasmaProfile::Default);
        })
        .expect("default profile");
        assert_eq!(stored(dir.path()), (1, None, address));

        // The same with the chain identifier read back from the database.
        assert!(refused(node_config(dir.path(), None, "high"))
            .starts_with("node: non-default PlasmaProfile is forbidden on Alphanet mainnet: "));
        // Without any genesis a new database is Alphanet.
        let fresh = scratch();
        assert!(refused(node_config(fresh.path(), None, "stress"))
            .starts_with("node: non-default PlasmaProfile is forbidden on Alphanet mainnet: "));
    }

    /// go-zenon-v1 `TestNodeHighTPSPlasmaProfileNonAlphanetAndAlphanetGuard`: the profile sets
    /// the fallback variables and stays bound to the database.
    #[test]
    fn plasma_profile_is_bound_to_the_database() {
        let dir = scratch();
        let testnet = network(73404);
        let is_flat = |z: &ZenonImpl| {
            let params = z.params();
            assert_eq!(params.plasma_profile, PlasmaProfile::Flat);
            assert_eq!(params.default_max_base_plasma_in_momentum, 25_200_000);
            assert_eq!(params.default_fused_plasma_target, 21_000_000);
            assert_eq!(params.default_pow_plasma_target, 1_050_000);
        };
        start(node_config(dir.path(), Some(&testnet), "flat"), is_flat).expect("first start");
        let address = testnet.spork_address.map(|a| a.bytes().to_vec());
        assert_eq!(stored(dir.path()), (1, Some(b"flat".to_vec()), address));

        for genesis in [Some(&testnet), None] {
            for (profile, name) in [
                ("", "default"),
                ("default", "default"),
                ("STRESS", "stress"),
            ] {
                assert_eq!(
                    refused(node_config(dir.path(), genesis, profile)),
                    format!(
                        "node: PlasmaProfile does not match persisted store metadata: \
                         configured=\"{name}\" persisted=\"flat\""
                    )
                );
            }
            start(node_config(dir.path(), genesis, " Flat "), is_flat).expect("same profile");
        }
        // Any other text in the record matches nothing.
        open(dir.path())
            .put_metadata(PLASMA_PROFILE_METADATA_KEY, b" Tur\xffbo\n")
            .expect("put");
        assert_eq!(
            refused(node_config(dir.path(), None, "flat")),
            "node: PlasmaProfile does not match persisted store metadata: \
             configured=\"flat\" persisted=\"tur\u{fffd}bo\""
        );
    }

    /// The variables a node serves without any `Plasma.SetVariables`: those of the genesis
    /// (go-zenon-v1 `TestNodeHighTPSGenesisVariablesZeroCommands`), else those of the profile.
    #[test]
    fn plasma_variables_come_from_the_genesis_then_the_profile() {
        let served = |genesis: &GenesisConfig, profile| {
            let dir = scratch();
            let z = new_zenon(node_config(dir.path(), Some(genesis), profile)).expect("start");
            let dynamic: Arc<dyn Zenon> = z.clone();
            Zenon::init(&*z).expect("init");
            let served = PlasmaApi::new(&dynamic).get_variables().expect("variables");
            z.close_unstarted().expect("close");
            (
                served.max_base_plasma_in_momentum,
                served.fused_plasma_target,
                served.pow_plasma_target,
            )
        };
        let mut testnet = network(73404);
        assert_eq!(served(&testnet, ""), (4_200_000, 1_050_000, 1_050_000));
        assert_eq!(
            served(&testnet, "high"),
            (31_500_000, 25_200_000, 1_050_000)
        );

        let flat = ProtocolParams::default().with_plasma_profile(PlasmaProfile::Flat);
        let plasma = testnet.plasma_config.as_mut().expect("plasma config");
        plasma.variables = Some(PlasmaVariables::defaults_from_params(&flat));
        let flat = (25_200_000, 21_000_000, 1_050_000);
        assert_eq!(served(&testnet, ""), flat);
        assert_eq!(served(&testnet, "high"), flat);
    }

    /// go-zenon-v1 `TestNodeHighTPSPlasmaProfile.../non_alphanet_flat_profile_exceeds_200_blocks_*`:
    /// 250 sends fit one momentum under `flat`, 200 is the cap of the default profile.
    #[test]
    fn flat_profile_raises_the_momentum_cap() {
        for (profile, included) in [(PlasmaProfile::Default, 200), (PlasmaProfile::Flat, 250)] {
            let mut testnet = network(73404);
            let sporks = testnet.spork_config.get_or_insert_default();
            sporks.sporks.get_or_insert_default().push(Some(Spork {
                id: ProtocolParams::default().spork_ids.dynamic_plasma.spork_id,
                name: "dynamic-plasma".into(),
                description: "".into(),
                activated: true,
                enforcement_height: 1,
            }));
            let params = ProtocolParams::default().with_plasma_profile(profile);
            let z = MockZenonImpl::new_with_genesis_and_params(&testnet, params);
            z.insert_new_momentum();
            for from in [
                &mock::USER1,
                &mock::USER2,
                &mock::USER3,
                &mock::USER4,
                &mock::USER5,
            ] {
                for _ in 0..50 {
                    z.insert_send_block(
                        AccountBlock {
                            address: from.address,
                            to_address: mock::USER6.address,
                            token_standard: ZNN_TOKEN_STANDARD,
                            amount: WireInt::from(1_i64),
                            ..AccountBlock::default()
                        },
                        None,
                        SKIP_VM_CHANGES,
                    );
                }
            }
            z.insert_new_momentum();
            let store = z.chain().get_frontier_momentum_store().expect("store");
            let momentum = store.get_frontier_momentum().unwrap().expect("momentum");
            assert_eq!(momentum.content.0.len(), included, "{profile:?}");
            // Under `flat` the block is far below the target, so the price stays at its floor.
            if profile == PlasmaProfile::Flat {
                assert_eq!(momentum.next_fusion_price, 1_000);
            }
            z.stop_panic();
        }
    }

    /// Databases from before the setting have no record, which means the default profile.
    #[test]
    fn database_without_profile_record_opens_as_default() {
        let dir = scratch();
        let testnet = network(73404);
        seed_height_one(dir.path(), &testnet);
        let mismatch = "node: PlasmaProfile does not match persisted store metadata: \
                        configured=\"flat\" persisted=\"default\"";
        assert_eq!(
            refused(node_config(dir.path(), Some(&testnet), "flat")),
            mismatch
        );
        start(node_config(dir.path(), Some(&testnet), ""), |_| {}).expect("default");
        assert_eq!(stored(dir.path()).1, None);

        open(dir.path())
            .put_metadata(PLASMA_PROFILE_METADATA_KEY, b" \t")
            .expect("put");
        start(node_config(dir.path(), None, "default"), |_| {}).expect("blank record");
        assert_eq!(refused(node_config(dir.path(), None, "flat")), mismatch);
    }

    /// go-zenon-v1 `TestNodeHighTPSPlasmaProfile.../non_default_profile_with_explicit_options_*`.
    #[test]
    fn explicit_params_exclude_a_profile() {
        let dir = scratch();
        let testnet = network(73404);
        let with_params = |profile| ZenonConfig {
            params: Some(Arc::new(ProtocolParams::default())),
            ..node_config(dir.path(), Some(&testnet), profile)
        };
        assert_eq!(
            refused(with_params("Flat")),
            "node: non-default PlasmaProfile cannot be combined with explicit Options.Params: \
             PlasmaProfile \"Flat\""
        );
        start(with_params("default"), |_| {}).expect("no profile");
    }

    /// A restart needs no genesis file: go-zenon-v1 `TestNodePreservesExplicitZeroAddressSporkBinding`
    /// and `TestReopenGenesisMismatchAndExplicitGenesisFile`.
    #[test]
    fn restart_without_genesis_restores_the_network() {
        for address in [mock::USER1.address, ZERO_ADDRESS] {
            let dir = scratch();
            let mut testnet = network(777);
            testnet.spork_address = Some(address);
            let mut first = None;
            start(node_config(dir.path(), Some(&testnet), ""), |z| {
                first = Some(z.chain().get_genesis_momentum());
            })
            .expect("first start");
            let first = first.expect("started");
            assert_eq!(first.timestamp_unix, TIMESTAMP as u64);

            start(node_config(dir.path(), None, ""), |z| {
                let chain = z.chain();
                assert_eq!(chain.chain_identifier(), 777);
                assert_eq!(chain.get_genesis_momentum(), first);
                assert!(chain.is_genesis_momentum(first.hash));
                assert_eq!(chain.get_spork_address(), Some(address));
                assert_eq!(z.params().spork_address, Some(address));
            })
            .expect("restart");
        }
    }

    /// go-zenon-v1 `TestNodeReopenFailsClosedOnMissingOrMalformedSporkMetadata`.
    #[test]
    fn restart_without_genesis_needs_the_spork_address_record() {
        for chain_identifier in [777, 1] {
            let dir = scratch();
            let genesis = network(chain_identifier);
            seed_height_one(dir.path(), &genesis);
            assert_eq!(
                refused(node_config(dir.path(), None, "")),
                "node: persisted genesis spork address metadata is missing or invalid: key \
                 \"genesis-spork-address\" not found on height-1 store (restart once with the \
                 original GenesisFile to verify and re-bind)"
            );
            for raw in [vec![], vec![0xab; 19], vec![0xab; 21]] {
                open(dir.path())
                    .put_metadata(SPORK_ADDRESS_METADATA_KEY, &raw)
                    .expect("put");
                assert_eq!(
                    refused(node_config(dir.path(), None, "")),
                    format!(
                        "node: persisted genesis spork address metadata is missing or invalid: \
                         key \"genesis-spork-address\" has invalid length {} (want 20; restore \
                         from backup or resync)",
                        raw.len()
                    )
                );
                // The genesis file does not repair a damaged record either.
                assert!(refused(node_config(dir.path(), Some(&genesis), ""))
                    .starts_with("genesis: spork address mismatch: stored="));
            }
        }
        // A missing record is written by a start with the original genesis.
        let dir = scratch();
        let genesis = network(777);
        seed_height_one(dir.path(), &genesis);
        start(node_config(dir.path(), Some(&genesis), ""), |_| {}).expect("re-bind");
        start(node_config(dir.path(), None, ""), |_| {}).expect("restart");
    }

    /// A genesis for chain 0 is accepted and runs as chain 1, like in go-zenon-v1 `resolveParams`:
    /// no choice of plasma profile, no record of it, and blocks are for chain 1. The genesis
    /// momentum itself keeps the 0, which is part of its hash.
    #[test]
    fn genesis_for_chain_zero_runs_as_chain_one() {
        let dir = scratch();
        let zero = network(0);
        let runs_as_one = |z: &ZenonImpl| {
            assert_eq!(z.chain().chain_identifier(), 1);
            assert_eq!(z.chain().get_genesis_momentum().chain_identifier, 0);
        };
        assert!(refused(node_config(dir.path(), Some(&zero), "flat"))
            .starts_with("node: non-default PlasmaProfile is forbidden on Alphanet mainnet: "));
        start(node_config(dir.path(), Some(&zero), ""), runs_as_one).expect("first start");
        let address = zero.spork_address.map(|a| a.bytes().to_vec());
        assert_eq!(stored(dir.path()), (1, None, address));
        start(node_config(dir.path(), None, ""), runs_as_one).expect("restart");
        assert!(refused(node_config(dir.path(), None, "flat"))
            .starts_with("node: non-default PlasmaProfile is forbidden on Alphanet mainnet: "));

        let z = MockZenonImpl::new_with_genesis_and_params(&zero, ProtocolParams::default());
        z.insert_send_block(
            AccountBlock {
                address: mock::USER1.address,
                to_address: mock::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        );
        z.insert_new_momentum();
        let store = z.chain().get_frontier_momentum_store().expect("store");
        let momentum = store.get_frontier_momentum().unwrap().expect("momentum");
        assert_eq!((momentum.height, momentum.chain_identifier), (2, 1));
        assert_eq!(momentum.content.0.len(), 1);
        z.stop_panic();
    }

    /// go-zenon-v1 `TestNodeRejectsNegativeGenesisTimestampSec`.
    #[test]
    fn negative_genesis_timestamp_is_refused() {
        let dir = scratch();
        let testnet = network(777);
        let mut negative = testnet.clone();
        negative.genesis_timestamp_sec = -60;
        let want = "invalid protocol parameters: GenesisTimestampSec -60 must be >= 0";
        assert_eq!(refused(node_config(dir.path(), Some(&negative), "")), want);
        let with_params = ZenonConfig {
            params: Some(Arc::new(ProtocolParams::default())),
            ..node_config(dir.path(), Some(&negative), "flat")
        };
        assert_eq!(refused(with_params), want);

        start(node_config(dir.path(), Some(&testnet), ""), |_| {}).expect("first start");
        assert_eq!(refused(node_config(dir.path(), Some(&negative), "")), want);
    }

    /// go-zenon-v1 keeps the timestamp of `AlphanetParams` for a genesis file that has 0, but
    /// that one is 0 as well (`params.go` does not set it; only the genesis file has Alphanet's
    /// 1637755200). A v1 node with this file has `EpochTicker().GenesisTs` 0, with the file and
    /// after a restart without it.
    #[test]
    fn consensus_counts_from_a_genesis_timestamp_of_zero() {
        let dir = scratch();
        let mut testnet = network(777);
        testnet.genesis_timestamp_sec = 0;
        for genesis in [Some(&testnet), None] {
            start(node_config(dir.path(), genesis, ""), |z| {
                let ticker = z.consensus().frontier_pillar_reader().epoch_ticker();
                assert_eq!(ticker.to_time(0).0, std::time::UNIX_EPOCH);
            })
            .expect("start");
        }
    }

    /// A genesis file is read before anything else is checked, and its errors are passed on as
    /// they are.
    #[test]
    fn genesis_file_errors() {
        let dir = scratch();
        let path = dir.path().join("genesis.json");
        let with_file = |profile| ZenonConfig {
            genesis_file: path.to_string_lossy().into_owned(),
            ..node_config(dir.path(), None, profile)
        };
        let err = refused(with_file("bogus"));
        let open = format!("open {}: ", path.display());
        assert!(err.starts_with(&open), "{err}");
        // Windows has other words for it.
        if cfg!(unix) {
            assert_eq!(err, format!("{open}no such file or directory"));
        }
        std::fs::write(&path, b"{").expect("write");
        assert_eq!(
            refused(with_file("bogus")),
            "genesis: invalid genesis JSON: jsonx: invalid JSON syntax"
        );

        let mut invalid = network(777);
        invalid.pillar_config = None;
        let problem = check_genesis(Some(&invalid))
            .expect_err("invalid")
            .to_string();
        let write = |config: &GenesisConfig| {
            std::fs::write(&path, serde_json::to_vec(config).unwrap()).expect("write");
        };
        write(&invalid);
        assert_eq!(
            refused(with_file("bogus")),
            "node: invalid configuration: unsupported PlasmaProfile \"bogus\""
        );
        assert_eq!(
            refused(with_file("")),
            format!("node: check genesis: {problem}")
        );
        assert_eq!(stored(dir.path()), (0, None, None));

        let testnet = network(777);
        write(&testnet);
        start(with_file("flat"), |z| {
            assert_eq!(z.chain().chain_identifier(), 777);
        })
        .expect("first start");

        // From here on the file must describe the network of the database. The profile is
        // compared first.
        write(&invalid);
        assert!(refused(with_file(""))
            .starts_with("node: PlasmaProfile does not match persisted store metadata: "));
        let mismatch = "node: supplied genesis config does not match persisted height-1 genesis: ";
        assert_eq!(
            refused(with_file("flat")),
            format!("{mismatch}check genesis: {problem}")
        );
        let mut other_time = testnet.clone();
        other_time.genesis_timestamp_sec += 1;
        write(&other_time);
        let hash = |config| new_genesis(config).get_genesis_momentum().hash;
        assert_eq!(
            refused(with_file("flat")),
            format!(
                "{mismatch}supplied={} persisted={}",
                hash(&other_time),
                hash(&testnet)
            )
        );
        // The spork address is not part of the genesis hash.
        let mut other_spork = testnet.clone();
        other_spork.spork_address = Some(mock::USER1.address);
        write(&other_spork);
        assert!(refused(with_file("flat")).starts_with("genesis: spork address mismatch: stored="));
        write(&testnet);
        start(with_file("flat"), |_| {}).expect("the original file");
    }

    /// go-zenon-v1 `TestFreshNodeDefaultsToEmbeddedAlphanetGenesis`: a `genesis.json` lying in
    /// the data directory is not used unless it is configured.
    #[test]
    fn new_database_without_genesis_is_alphanet() {
        let dir = scratch();
        std::fs::write(dir.path().join("genesis.json"), b"{").expect("write");
        start(node_config(dir.path(), None, ""), |z| {
            assert_eq!(z.chain().chain_identifier(), 1);
            assert_eq!(
                z.chain().get_genesis_momentum().hash.to_string(),
                "9e204601d1b7b1427fe12bc82622e610d8a6ad43c40abf020eb66e538bb8eeb0"
            );
        })
        .expect("start");
    }
}
