#![forbid(unsafe_code)]

//! Command `devnet-keygen` makes everything that a local devnet needs: a wallet, `genesis.json`,
//! and a directory with `config.json` and the network key for each node (go-zenon-v1
//! `cmd/devnet-keygen/main.go`).
//!
//! It is the same devnet each time, with keys that everybody knows.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use zenon_abi::constants::PILLAR_STAKE_AMOUNT;
use zenon_abi::definition::{DelegationInfo, PlasmaVariables, Spork};
use zenon_app::app_err;
use zenon_app::error::Result;
use zenon_app::goflag::{process_args, FlagError, FlagKind, FlagSet, FlagSpec, ParsedFlags};
use zenon_common::crypto::sha3_256;
use zenon_common::errors::to_indented_json;
use zenon_common::go_fmt::go_quote;
use zenon_common::go_fs::{go_filepath_dir, go_filepath_join, go_mkdir_all_0700, GoTempFile};
use zenon_common::math::U256;
use zenon_common::params::{PlasmaProfile, ProtocolParams};
use zenon_common::types::{
    new_hash, Address, Hash, ALL_IMPLEMENTED_SPORKS, PILLAR_CONTRACT, PLASMA_CONTRACT,
    QSR_TOKEN_STANDARD, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_genesis::{
    check_genesis, load_genesis_file, marshal_genesis_json, new_genesis_concrete,
    GenesisBlockConfig, GenesisBlocksConfig, GenesisConfig, GenesisFusionInfo, GenesisPillarInfo,
    GenesisTokenInfo, PillarContractConfig, PlasmaContractConfig, SporkConfig, SwapContractConfig,
    TokenContractConfig,
};
use zenon_node::node::{default_node_config, NetConfig, RPCConfig};
use zenon_p2p::discover::privkey_id;
use zenon_p2p::modern::backend::peer_id_from_ecdsa;
use zenon_p2p::{network_key, save_ecdsa, DEFAULT_NET_PRIVATE_KEY_FILE};
use zenon_wallet::KeyStore;

const MNEMONIC: &str = "abstract affair idle position alien fluid board ordinary exist afraid chapter wood wood guide sun walnut crew perfect place firm poverty model side million";
const PASSWORD: &str = "devnet";
const CHAIN_IDENTIFIER: u64 = 69;
const GENESIS_TIMESTAMP: i64 = 1_700_000_000;
const ACCOUNTS: u32 = 10;

/// The pillars with the accounts of their producer and of their owner. Account 2 activates the
/// sporks, and 3, 8 and 9 have no part in the devnet.
const PILLARS: [(&str, usize, usize); 3] = [("pillar", 0, 1), ("pillar2", 4, 5), ("pillar3", 6, 7)];
const SPORK_ACCOUNT: usize = 2;

/// The nodes, in the order of their addresses from 172.30.0.10 to 172.30.0.15.
const NODES: [&str; 6] = [
    "pillar", "rpc", "pillar2", "pillar3", "observer", "syncnode",
];
/// All the others start with this one.
const SEEDER: &str = NODES[0];
const SEEDER_IP: &str = "172.30.0.10";

fn flag_set() -> FlagSet {
    use FlagKind::{Bool, Int, String};
    FlagSet::new(vec![
        FlagSpec::new(
            "out",
            String,
            ".",
            "output directory for devnet wallet, genesis.json, and node configs",
        ),
        FlagSpec::new("force", Bool, "false", "overwrite existing generated files"),
        FlagSpec::new(
            "bind-all-rpc",
            Bool,
            "false",
            "bind generated node RPC servers to 0.0.0.0 with wildcard vhosts (for isolated container bridges)",
        ),
        FlagSpec::new(
            "verify-genesis",
            String,
            "",
            "verify an existing genesis.json file and print its hash",
        ),
        FlagSpec::new(
            "timestamp",
            Int,
            GENESIS_TIMESTAMP.to_string(),
            "devnet genesis Unix timestamp (seconds)",
        ),
        FlagSpec::new(
            "plasma-profile",
            String,
            "default",
            "initial Dynamic Plasma profile written into genesis.json (default, flat, stress, high)",
        ),
    ])
}

fn main() -> ExitCode {
    // Whoever closed the output does not want it.
    let complain = |text: &str| {
        let _ = io::stderr().write_all(text.as_bytes());
    };
    let args = match process_args() {
        Ok(args) => args,
        Err(err) => {
            complain(&format!("error: {err}\n"));
            return ExitCode::from(1);
        }
    };
    let flags = match flag_set().parse(args) {
        Ok(flags) => flags,
        Err(err) => {
            let usage = flag_set().usage("devnet-keygen");
            if err == FlagError::Help {
                complain(&usage);
                return ExitCode::SUCCESS;
            }
            complain(&format!("{err}\n{usage}"));
            return ExitCode::from(2);
        }
    };
    let done = match flags.string("verify-genesis") {
        file if file.is_empty() => generate(&flags),
        file => verify(&file),
    };
    match done {
        Ok(text) => {
            let _ = io::stdout().write_all(text.as_bytes());
            ExitCode::SUCCESS
        }
        Err(err) => {
            complain(&format!("error: {err}\n"));
            ExitCode::from(1)
        }
    }
}

fn verify(file: &str) -> Result<String> {
    let config = load_genesis_file(file).map_err(|err| app_err!("{err}"))?;
    check_genesis(Some(&config)).map_err(|err| app_err!("{err}"))?;
    Ok(format!("genesis verified: {}\n", genesis_hash(&config)))
}

fn genesis_hash(config: &GenesisConfig) -> Hash {
    new_genesis_concrete(config).momentum().hash
}

/// Writes the devnet and tells which one it is. If something fails, what was written before stays.
fn generate(flags: &ParsedFlags) -> Result<String> {
    let mut out = flags.string("out");
    if out.is_empty() {
        out = ".".into();
    }
    let genesis_file = go_filepath_join(&out, "genesis.json");
    let wallet_dir = go_filepath_join(&out, "wallet");
    let key_file = go_filepath_join(&wallet_dir, "devnet-wallet.json");
    let node_dirs = NODES.map(|node| go_filepath_join(&out, &format!("nodes/{node}")));
    let config_files = node_dirs
        .each_ref()
        .map(|dir| go_filepath_join(dir, "config.json"));

    if !flags.bool("force") {
        let mut files = [&genesis_file, &key_file].into_iter().chain(&config_files);
        if let Some(there) = files.find(|file| fs::metadata(file).is_ok()) {
            let there = go_quote(there);
            return Err(app_err!(
                "output file {there} already exists (re-run with -force to overwrite)"
            ));
        }
    }

    let wallet = KeyStore::from_mnemonic(MNEMONIC).expect("a valid mnemonic");
    let account = |index| wallet.derive_for_index(index).expect("a valid seed");
    let accounts: Vec<Address> = (0..ACCOUNTS).map(|i| account(i).address).collect();
    let timestamp = flags.int("timestamp");
    go_mkdir_all_0700(Path::new(&wallet_dir))
        .map_err(|err| app_err!("create wallet dir: {err}"))?;
    wallet
        .encrypt_at(PASSWORD, timestamp)
        .map_err(|err| app_err!("encrypt devnet keyfile: {err}"))?
        .write(&key_file)
        .map_err(|err| app_err!("write devnet keyfile: {err}"))?;

    let genesis = genesis(&accounts, timestamp, &flags.string("plasma-profile"))?;
    let json =
        marshal_genesis_json(&genesis).map_err(|err| app_err!("marshal devnet genesis: {err}"))?;
    write_file(&genesis_file, &json, 0o644).map_err(|err| app_err!("write genesis.json: {err}"))?;

    for ((node, dir), config_file) in NODES.iter().zip(&node_dirs).zip(&config_files) {
        go_mkdir_all_0700(Path::new(dir))
            .map_err(|err| app_err!("create node dir {}: {err}", go_quote(dir)))?;
        let key_path = go_filepath_join(dir, DEFAULT_NET_PRIVATE_KEY_FILE);
        save_ecdsa(
            key_path,
            &network_key(&network_secret(node)).expect("a valid key"),
        )
        .map_err(|err| app_err!("{err}"))?;
        let producer = PILLARS.iter().find(|(pillar, ..)| pillar == node);
        let config = NodeFiles {
            data_dir: dir,
            wallet_dir: &wallet_dir,
            key_file: &key_file,
            genesis_file: &genesis_file,
        }
        .config(
            node,
            producer.map(|&(_, index, _)| (index, accounts[index])),
            flags.bool("bind-all-rpc"),
        );
        write_file(config_file, &config, 0o600)
            .map_err(|err| app_err!("write config for {node}: {err}"))?;
    }

    let hash = genesis_hash(&genesis);
    let mut text = format!("devnet artifacts generated in {out} (genesis={hash})\n");
    for (index, address) in accounts.iter().enumerate() {
        text += &format!("  account[{index}]: {address}\n");
    }
    Ok(text)
}

/// Puts `text` in the place of the file at once, with the given mode.
fn write_file(path: &str, text: &str, mode: u32) -> io::Result<()> {
    let dir = go_filepath_dir(path);
    go_mkdir_all_0700(Path::new(&dir))?;
    let path = Path::new(path);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut file = GoTempFile::create(Path::new(&dir), &format!(".tmp-{name}-*"))?;
    file.chmod(mode)?;
    file.write(text.as_bytes())?;
    file.sync()?;
    file.persist(path)
}

fn network_secret(node: &str) -> [u8; 32] {
    sha3_256(format!("zenon-devnet-netkey:{node}").as_bytes())
}

fn coins(amount: u64) -> U256 {
    U256::from_u64(amount * 100_000_000)
}

fn sum(amounts: impl Iterator<Item = U256>) -> U256 {
    amounts.fold(U256::ZERO, |sum, amount| {
        sum.checked_add(amount).expect("far below the limit")
    })
}

fn genesis(accounts: &[Address], timestamp: i64, profile: &str) -> Result<GenesisConfig> {
    let variables = match PlasmaProfile::from_name(profile) {
        Some(PlasmaProfile::Default) => None,
        Some(profile) => {
            let params = ProtocolParams::default().with_plasma_profile(profile);
            Some(PlasmaVariables::defaults_from_params(&params))
        }
        None => {
            return Err(app_err!(
            "devnet-keygen: unsupported --plasma-profile {} (want default, flat, stress, or high)",
            go_quote(profile)
        ))
        }
    };
    let timestamp = if timestamp > 0 {
        timestamp
    } else {
        GENESIS_TIMESTAMP
    };

    let mut pillars = Vec::new();
    let mut delegations = Vec::new();
    let mut fusions = Vec::new();
    let mut fuse = |id: String, owner: Address, beneficiary: Address| {
        fusions.push(GenesisFusionInfo {
            owner,
            id: new_hash(id.as_bytes()),
            amount: coins(5_000),
            expiration_height: 1,
            beneficiary,
        });
    };
    for (name, producer, owner) in PILLARS {
        let (producer, owner) = (accounts[producer], accounts[owner]);
        pillars.push(Some(GenesisPillarInfo {
            name: name.into(),
            block_producing_address: producer,
            reward_withdraw_address: owner,
            stake_address: owner,
            amount: PILLAR_STAKE_AMOUNT,
            registration_time: timestamp,
            revoke_time: 0,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 100,
            pillar_type: 1,
        }));
        delegations.push(Some(DelegationInfo {
            name: name.into(),
            backer: owner,
        }));
        for beneficiary in [owner, producer] {
            let id = format!("devnet-fusion:{name}:{beneficiary}");
            fuse(id, owner, beneficiary);
        }
    }
    for index in [SPORK_ACCOUNT, 3, 8, 9] {
        let account = accounts[index];
        fuse(format!("devnet-fusion-acct-{index}"), account, account);
    }

    let staked = sum(pillars.iter().flatten().map(|pillar| pillar.amount));
    let fused = sum(fusions.iter().map(|fusion| fusion.amount));
    let (znn, qsr) = (ZNN_TOKEN_STANDARD, QSR_TOKEN_STANDARD);
    let all = coins(100_000);
    let mut balances: Vec<_> = accounts
        .iter()
        .map(|&address| (address, vec![(znn, all), (qsr, all)]))
        .collect();
    balances.push((PILLAR_CONTRACT, vec![(znn, staked)]));
    balances.push((PLASMA_CONTRACT, vec![(qsr, fused)]));

    let token = |symbol: &str, token_standard| {
        let amounts = balances.iter().flat_map(|(_, list)| list);
        let of_token = amounts.filter(|(standard, _)| *standard == token_standard);
        Some(GenesisTokenInfo {
            owner: TOKEN_CONTRACT,
            token_name: symbol.into(),
            token_symbol: symbol.into(),
            token_domain: "zenon.network".into(),
            total_supply: sum(of_token.map(|(_, amount)| *amount)),
            max_supply: coins(1_000_000_000),
            decimals: 8,
            is_mintable: true,
            is_burnable: true,
            is_utility: true,
            token_standard,
        })
    };
    let tokens = vec![token("ZNN", znn), token("QSR", qsr)];

    let names = [
        "Accelerator",
        "Htlc",
        "Ptlc",
        "BridgeAndLiquidity",
        "Libp2p",
        "DynamicPlasma",
        "EmbeddedRefund",
        "EpochRewardTerms",
    ];
    let sporks = names
        .iter()
        .zip(ALL_IMPLEMENTED_SPORKS)
        .map(|(name, spork)| {
            Some(Spork {
                id: spork.spork_id,
                name: format!("{name}Spork").into(),
                description: format!("{name}Spork spork").into(),
                activated: false,
                enforcement_height: 0,
            })
        });
    let config = GenesisConfig {
        chain_identifier: CHAIN_IDENTIFIER,
        extra_data: "zenon-devnet".into(),
        genesis_timestamp_sec: timestamp,
        spork_address: Some(accounts[SPORK_ACCOUNT]),
        pillar_config: Some(PillarContractConfig {
            pillars,
            delegations,
            legacy_entries: Vec::new(),
        }),
        token_config: Some(TokenContractConfig { tokens }),
        plasma_config: Some(PlasmaContractConfig {
            fusions: fusions.into_iter().map(Some).collect(),
            variables,
        }),
        swap_config: Some(SwapContractConfig::default()),
        spork_config: Some(SporkConfig {
            sporks: Some(sporks.collect()),
        }),
        genesis_blocks: Some(GenesisBlocksConfig {
            blocks: balances
                .into_iter()
                .map(|(address, balances)| {
                    Some(GenesisBlockConfig {
                        address,
                        balance_list: balances.into_iter().collect(),
                    })
                })
                .collect(),
        }),
    };
    check_genesis(Some(&config)).map_err(|err| app_err!("devnet-keygen: check genesis: {err}"))?;
    Ok(config)
}

/// The paths that are in the config of a node.
struct NodeFiles<'a> {
    data_dir: &'a str,
    wallet_dir: &'a str,
    key_file: &'a str,
    genesis_file: &'a str,
}

impl NodeFiles<'_> {
    /// The text of `config.json`, with every setting that go-zenon-v1 has.
    fn config(&self, node: &str, producer: Option<(usize, Address)>, bind_all: bool) -> String {
        let json = |text: &str| to_indented_json(text, "").expect("a string");
        let list = |items: &[&str]| match items {
            [] => "[]".into(),
            items => {
                let items: Vec<String> = items.iter().map(|item| json(item)).collect();
                format!("[\n      {}\n    ]", items.join(",\n      "))
            }
        };
        let [data_dir, wallet_dir, genesis_file, key_file] = [
            self.data_dir,
            self.wallet_dir,
            self.genesis_file,
            self.key_file,
        ]
        .map(json);
        let producer = match producer {
            None => "null".into(),
            Some((index, address)) => format!(
                r#"{{
    "Address": "{address}",
    "Index": {index},
    "KeyFilePath": {key_file},
    "Password": "{PASSWORD}"
  }}"#
            ),
        };

        let default = default_node_config();
        let RPCConfig {
            http_port,
            ws_port,
            max_subscriptions_per_conn,
            max_subscriptions,
            max_ws_connections_per_ip,
            max_concurrent_http_requests,
            max_concurrent_ws_requests,
            max_http_connections,
            max_ws_connections,
            ..
        } = default.rpc;
        let NetConfig {
            listen_port,
            max_peers,
            max_pending_peers,
            ..
        } = default.net;
        let (rpc_host, vhosts) = if bind_all {
            ("0.0.0.0", list(&["*"]))
        } else {
            ("127.0.0.1", list(&["localhost", "127.0.0.1"]))
        };
        let (seeders, bootstrap_peers) = if node == SEEDER {
            (list(&[]), list(&[]))
        } else {
            let key = network_key(&network_secret(SEEDER)).expect("a valid key");
            let (id, peer_id) = (privkey_id(&key), peer_id_from_ecdsa(&key));
            (
                list(&[&format!("enode://{id}@{SEEDER_IP}:{listen_port}")]),
                list(&[&format!("/ip4/{SEEDER_IP}/tcp/{listen_port}/p2p/{peer_id}")]),
            )
        };
        format!(
            r#"{{
  "DataPath": {data_dir},
  "WalletPath": {wallet_dir},
  "GenesisFile": {genesis_file},
  "Name": "zenon-devnet-{node}",
  "LogLevel": "info",
  "Producer": {producer},
  "RPC": {{
    "EnableHTTP": true,
    "EnableWS": true,
    "HTTPHost": "{rpc_host}",
    "HTTPPort": {http_port},
    "WSHost": "{rpc_host}",
    "WSPort": {ws_port},
    "Endpoints": null,
    "HTTPVirtualHosts": {vhosts},
    "HTTPCors": null,
    "WSOrigins": null,
    "MaxSubscriptionsPerConn": {max_subscriptions_per_conn},
    "MaxSubscriptions": {max_subscriptions},
    "MaxWSConnectionsPerIP": {max_ws_connections_per_ip},
    "MaxConcurrentHTTPRequests": {max_concurrent_http_requests},
    "MaxConcurrentWSRequests": {max_concurrent_ws_requests},
    "MaxHTTPConnections": {max_http_connections},
    "MaxWSConnections": {max_ws_connections}
  }},
  "Net": {{
    "ListenHost": "0.0.0.0",
    "ListenPort": {listen_port},
    "P2PBackend": "",
    "MinPeers": 1,
    "MinConnectedPeers": 1,
    "MaxPeers": {max_peers},
    "MaxPendingPeers": {max_pending_peers},
    "Seeders": {seeders},
    "BootstrapPeers": {bootstrap_peers},
    "NATPortMap": false
  }}
}}
"#
        )
    }
}
