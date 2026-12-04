#![forbid(unsafe_code)]

//! Command `devnet-keygen` generates the key material and configuration of the
//! docker devnet: it derives the dev accounts from a fixed mnemonic, writes each
//! pillar's producer key file and every role's `config.json` under
//! `docker/devnet`, reads `genesis.json` to cross-check the addresses, and
//! prints the address table. Configs are always rewritten; existing key files
//! are kept unless `--force` is given.
//!
//! 1:1 port of Go `cmd/devnet-keygen/main.go` and `cmd/devnet-keygen/main_test.go`.

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;
use serde_json::ser::PrettyFormatter;
use serde_json::{json, Value};
use zenon_app::error::Result;
use zenon_app::goflag::{FlagError, FlagKind, FlagSet, FlagSpec};
use zenon_app::{app_bail, app_err};
use zenon_common::encoding::hex::encode_hex;
use zenon_common::types::Address;
use zenon_genesis::{check_genesis, decode_genesis_config_json};
use zenon_p2p::discover::pubkey_id;
use zenon_p2p::libp2p::peer_id_from_ecdsa;
use zenon_p2p::{generate_key, load_ecdsa, save_ecdsa};
use zenon_wallet::{entropy_from_mnemonic, KeyStore};

const DEV_MNEMONIC: &str = "abstract affair idle position alien fluid board ordinary exist afraid chapter wood wood guide sun walnut crew perfect place firm poverty model side million";
const DEV_PASSWORD: &str = "devnet";

const DEVNET_DIR: &str = "docker/devnet";
const GENESIS_FILE: &str = "docker/devnet/genesis.json";

/// Total derivations exposed in the dev table. 0/4/6 are producer keys
/// (live in pillar containers); 1/5/7 are pillar owners (held by the
/// user); 2 is spork; 3/8/9 are funded general dev accounts.
const DERIVATION_COUNT: u32 = 10;

/// Describes one of the three devnet pillars. The producer key for each pillar
/// is committed under `<dir>/wallet/<producer-address>`; the owner is
/// referenced from `genesis.json` only and is never put in a container.
struct PillarSpec {
    role: &'static str,
    ip: &'static str,
    producer_index: u32,
    #[allow(dead_code)]
    owner_index: u32,
    is_bootstrap: bool,
}

impl PillarSpec {
    fn dir(&self, base_dir: &Path) -> PathBuf {
        base_dir.join(DEVNET_DIR).join(self.role)
    }
}

const PILLARS: &[PillarSpec] = &[
    PillarSpec {
        role: "pillar",
        ip: "172.30.0.10",
        producer_index: 0,
        owner_index: 1,
        is_bootstrap: true,
    },
    PillarSpec {
        role: "pillar2",
        ip: "172.30.0.12",
        producer_index: 4,
        owner_index: 5,
        is_bootstrap: false,
    },
    PillarSpec {
        role: "pillar3",
        ip: "172.30.0.13",
        producer_index: 6,
        owner_index: 7,
        is_bootstrap: false,
    },
];

struct RelaySpec {
    role: &'static str,
    ip: &'static str,
    min_peers: usize,
    min_connected_peers: usize,
}

impl RelaySpec {
    fn dir(&self, base_dir: &Path) -> PathBuf {
        base_dir.join(DEVNET_DIR).join(self.role)
    }
}

const RELAYS: &[RelaySpec] = &[
    RelaySpec {
        role: "rpc",
        ip: "172.30.0.11",
        min_peers: 1,
        min_connected_peers: 3,
    },
    RelaySpec {
        role: "observer",
        ip: "172.30.0.14",
        min_peers: 1,
        min_connected_peers: 3,
    },
];

/// Describes a non-pillar, non-relay node that joins the devnet like a
/// brand-new node would: it seeds from the bootstrap pillar only and discovers
/// every other peer through the discovery DHT.
struct ClientSpec {
    role: &'static str,
    min_peers: usize,
    min_connected_peers: usize,
}

impl ClientSpec {
    fn dir(&self, base_dir: &Path) -> PathBuf {
        base_dir.join(DEVNET_DIR).join(self.role)
    }
}

const CLIENTS: &[ClientSpec] = &[ClientSpec {
    role: "syncnode",
    min_peers: 1,
    min_connected_peers: 5,
}];

#[derive(Debug, PartialEq, Eq)]
struct Cli {
    force: bool,
    verify_genesis: String,
}

fn devnet_keygen_flag_set() -> FlagSet {
    FlagSet::new(vec![
        FlagSpec::new(
            "force",
            FlagKind::Bool,
            "false",
            "overwrite existing keystores and network-private-keys",
        ),
        FlagSpec::new(
            "verify-genesis",
            FlagKind::String,
            "",
            "path to genesis.json to validate (skips key generation)",
        ),
    ])
}

/// Parses `devnet-keygen` CLI arguments using Go `flag` semantics (accepting
/// `-force`, `--force`, `-force=false`, `--force=false`, `-verify-genesis`, etc.).
fn parse_cli_args<I, S>(args: I) -> std::result::Result<Cli, FlagError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut iter = args.into_iter().map(Into::into);
    let _prog = iter.next();
    let parsed = devnet_keygen_flag_set().parse(iter)?;
    Ok(Cli {
        force: parsed.bool("force"),
        verify_genesis: parsed.string("verify-genesis"),
    })
}

fn main() -> ExitCode {
    let cli = match parse_cli_args(env::args()) {
        Ok(c) => c,
        Err(FlagError::Help) => {
            eprintln!("Usage of devnet-keygen:");
            eprint!("{}", devnet_keygen_flag_set().print_defaults());
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            eprintln!("{err}");
            eprintln!("Usage of devnet-keygen:");
            eprint!("{}", devnet_keygen_flag_set().print_defaults());
            return ExitCode::from(2);
        }
    };

    if !cli.verify_genesis.is_empty() {
        if let Err(err) = run_verify_genesis(Path::new(&cli.verify_genesis)) {
            eprintln!("verify-genesis failed: {err}");
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }

    if let Err(err) = run(cli.force) {
        eprintln!("devnet-keygen failed: {err}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

fn load_chain_identifier(path: &Path) -> Result<u64> {
    let bytes = fs::read(path)?;
    let cfg =
        decode_genesis_config_json(&bytes).map_err(|err| app_err!("decode genesis: {err}"))?;
    Ok(cfg.chain_identifier)
}

fn run(force: bool) -> Result<()> {
    run_in(Path::new("."), force)
}

fn run_in(base_dir: &Path, force: bool) -> Result<()> {
    let genesis_path = base_dir.join(GENESIS_FILE);
    let chain_id = load_chain_identifier(&genesis_path)
        .map_err(|err| app_err!("load chain identifier: {err}"))?;
    println!("ChainIdentifier: {chain_id} (from {GENESIS_FILE})");

    let entropy =
        entropy_from_mnemonic(DEV_MNEMONIC).map_err(|err| app_err!("decode mnemonic: {err}"))?;

    let ks = keystore_from_entropy(entropy).map_err(|err| app_err!("derive keystore: {err}"))?;

    let mut addrs = Vec::with_capacity(DERIVATION_COUNT as usize);
    for i in 0..DERIVATION_COUNT {
        let (_, kp) = ks
            .derive_for_index_path(i)
            .map_err(|err| app_err!("derive index {i}: {err}"))?;
        addrs.push(kp.address);
    }

    // Pass 1: write keystores + network-private-keys per pillar.
    for p in PILLARS {
        let producer = addrs[p.producer_index as usize];
        let p_dir = p.dir(base_dir);
        let wallet_dir = p_dir.join("wallet");
        fs::create_dir_all(&wallet_dir)?;
        let keyfile_path = wallet_dir.join(producer.to_string());
        if force || !file_exists(&keyfile_path) {
            write_keystore(&ks, producer, &keyfile_path)?;
            println!("wrote keystore: {}", keyfile_path.display());
        } else {
            println!(
                "keystore already exists, leaving in place: {} (use --force to overwrite)",
                keyfile_path.display()
            );
        }

        let net_key_path = p_dir.join("network-private-key");
        if force || !file_exists(&net_key_path) {
            let k = generate_key();
            save_ecdsa(&net_key_path, &k)
                .map_err(|err| app_err!("save p2p key for {}: {err}", p.role))?;
            println!("wrote network-private-key: {}", net_key_path.display());
        } else {
            println!(
                "network-private-key already exists: {} (use --force to regenerate)",
                net_key_path.display()
            );
        }
    }

    for r in RELAYS {
        let net_key_path = r.dir(base_dir).join("network-private-key");
        if let Some(parent) = net_key_path.parent() {
            fs::create_dir_all(parent)?;
        }
        if force || !file_exists(&net_key_path) {
            let k = generate_key();
            save_ecdsa(&net_key_path, &k)
                .map_err(|err| app_err!("save p2p key for {}: {err}", r.role))?;
            println!("wrote network-private-key: {}", net_key_path.display());
        } else {
            println!(
                "network-private-key already exists: {} (use --force to regenerate)",
                net_key_path.display()
            );
        }
    }

    // Pass 2: load each p2p key, build bootstrap addresses in both formats.
    let mut maddrs: HashMap<&'static str, String> = HashMap::with_capacity(PILLARS.len());
    let mut enodes: HashMap<&'static str, String> =
        HashMap::with_capacity(PILLARS.len() + RELAYS.len());
    let mut bootstrap_maddr = String::new();
    let mut bootstrap_enode = String::new();
    let mut has_bootstrap = false;

    for p in PILLARS {
        let k = load_ecdsa(p.dir(base_dir).join("network-private-key"))
            .map_err(|err| app_err!("load p2p key for {}: {err}", p.role))?;
        let pid = peer_id_from_ecdsa(&k)
            .map_err(|err| app_err!("derive libp2p peer ID for {}: {err}", p.role))?;
        let maddr = format!("/ip4/{}/tcp/35995/p2p/{}", p.ip, pid);
        maddrs.insert(p.role, maddr.clone());

        let node_id = pubkey_id(k.verifying_key());
        let enode = format!("enode://{}@{}:35995", encode_hex(node_id.as_bytes()), p.ip);
        enodes.insert(p.role, enode.clone());

        if p.is_bootstrap {
            bootstrap_enode = enode;
            bootstrap_maddr = maddr;
            has_bootstrap = true;
        }
    }

    for r in RELAYS {
        let k = load_ecdsa(r.dir(base_dir).join("network-private-key"))
            .map_err(|err| app_err!("load p2p key for {}: {err}", r.role))?;
        let node_id = pubkey_id(k.verifying_key());
        let enode = format!("enode://{}@{}:35995", encode_hex(node_id.as_bytes()), r.ip);
        enodes.insert(r.role, enode);
    }

    if !has_bootstrap {
        app_bail!("no bootstrap pillar configured");
    }

    // Pass 3: write per-node configs.
    let mut all_maddrs = Vec::with_capacity(PILLARS.len());
    let mut all_enodes = Vec::with_capacity(PILLARS.len());
    for p in PILLARS {
        all_maddrs.push(maddrs[p.role].clone());
        all_enodes.push(enodes[p.role].clone());
    }
    let min_connected = PILLARS.len();

    for p in PILLARS {
        let producer = addrs[p.producer_index as usize];
        let bootstrap_peers = exclude_entry(&all_maddrs, &maddrs[p.role]);
        let seeders = exclude_entry(&all_enodes, &enodes[p.role]);
        let min_peers = if p.is_bootstrap { 0 } else { 1 };
        let cfg_path = p.dir(base_dir).join("config.json");
        write_pillar_config(
            &cfg_path,
            p.role,
            producer,
            p.producer_index,
            &seeders,
            &bootstrap_peers,
            min_peers,
            min_connected,
        )?;
    }

    for r in RELAYS {
        let seeders = relay_seeders_except(&enodes, r.role);
        write_relay_config(
            &r.dir(base_dir).join("config.json"),
            r.role,
            &seeders,
            &all_maddrs,
            r.min_peers,
            r.min_connected_peers,
        )?;
    }

    for c in CLIENTS {
        write_relay_config(
            &c.dir(base_dir).join("config.json"),
            c.role,
            std::slice::from_ref(&bootstrap_enode),
            std::slice::from_ref(&bootstrap_maddr),
            c.min_peers,
            c.min_connected_peers,
        )?;
    }

    println!();
    println!("Dev addresses (BIP-44 m/44'/73404'/i'):");
    for i in 0..DERIVATION_COUNT {
        println!(
            "  index {i} ({:<28}): {}",
            role_by_idx(i),
            addrs[i as usize]
        );
    }
    println!();
    for p in PILLARS {
        println!("{} multiaddr: {}", p.role, maddrs[p.role]);
    }
    for r in RELAYS {
        println!("{} enode: {}", r.role, enodes[r.role]);
    }
    for c in CLIENTS {
        println!(
            "{}: new-node client, seeds from bootstrap {} (no committed identity)",
            c.role, bootstrap_enode
        );
    }

    Ok(())
}

fn role_by_idx(i: u32) -> &'static str {
    match i {
        0 => "pillar 1 producer",
        1 => "pillar 1 owner / dev wallet",
        2 => "spork address",
        3 => "general dev account",
        4 => "pillar 2 producer",
        5 => "pillar 2 owner",
        6 => "pillar 3 producer",
        7 => "pillar 3 owner",
        8 => "general dev account",
        9 => "general dev account",
        _ => "",
    }
}

fn to_json_indent_4<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let formatter = PrettyFormatter::with_indent(b"    ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    value.serialize(&mut ser).map_err(|err| app_err!("{err}"))?;
    Ok(buf)
}

fn write_file_mode(path: &Path, bytes: &[u8], _mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(_mode)
            .open(path)?;
        f.write_all(bytes)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)
    }
}

fn write_keystore(ks: &KeyStore, _producer: Address, dst: &Path) -> Result<()> {
    let kf = ks
        .encrypt(DEV_PASSWORD)
        .map_err(|err| app_err!("encrypt keystore: {err}"))?;
    let bytes = to_json_indent_4(&kf).map_err(|err| app_err!("marshal keystore: {err}"))?;
    write_file_mode(dst, &bytes, 0o600).map_err(|err| app_err!("write keystore: {err}"))?;
    Ok(())
}

/// Builds a [`KeyStore`] directly from raw entropy and seeds `base_address`
/// from the index-0 derivation, matching Go `wallet/keystore.go:24-44`.
fn keystore_from_entropy(entropy: Vec<u8>) -> Result<KeyStore> {
    KeyStore::from_entropy(entropy).map_err(|err| app_err!("{err}"))
}

/// Returns `entries` minus any element equal to `self_entry`.
fn exclude_entry(entries: &[String], self_entry: &str) -> Vec<String> {
    entries
        .iter()
        .filter(|e| e.as_str() != self_entry)
        .cloned()
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn write_pillar_config(
    path: &Path,
    name: &str,
    producer: Address,
    producer_idx: u32,
    seeders: &[String],
    bootstrap_peers: &[String],
    min_peers: usize,
    min_connected: usize,
) -> Result<()> {
    let mut cfg: BTreeMap<&'static str, Value> = BTreeMap::new();
    cfg.insert("DataPath", json!("/root/.znn"));
    cfg.insert("WalletPath", json!("/root/.znn/wallet"));
    cfg.insert("GenesisFile", json!("/root/.znn/genesis.json"));
    cfg.insert("Name", json!(format!("devnet-{name}")));
    cfg.insert("LogLevel", json!("info"));
    cfg.insert(
        "Producer",
        json!({
            "Address": producer.to_string(),
            "Index": producer_idx,
            "KeyFilePath": producer.to_string(),
            "Password": DEV_PASSWORD,
        }),
    );
    cfg.insert(
        "RPC",
        json!({
            "EnableHTTP": true,
            "EnableWS": true,
            "HTTPHost": "0.0.0.0",
            "HTTPPort": 35997,
            "WSHost": "0.0.0.0",
            "WSPort": 35998,
            "Endpoints": Vec::<String>::new(),
            "HTTPVirtualHosts": ["*"],
            "HTTPCors": ["*"],
            "WSOrigins": ["*"],
        }),
    );
    cfg.insert(
        "Net",
        json!({
            "ListenHost": "0.0.0.0",
            "ListenPort": 35995,
            "MinPeers": min_peers,
            "MinConnectedPeers": min_connected,
            "Seeders": seeders,
            "BootstrapPeers": bootstrap_peers,
        }),
    );
    write_json(path, &cfg)
}

fn write_relay_config(
    path: &Path,
    name: &str,
    seeders: &[String],
    bootstrap_peers: &[String],
    min_peers: usize,
    min_connected_peers: usize,
) -> Result<()> {
    let mut cfg: BTreeMap<&'static str, Value> = BTreeMap::new();
    cfg.insert("DataPath", json!("/root/.znn"));
    cfg.insert("WalletPath", json!("/root/.znn/wallet"));
    cfg.insert("GenesisFile", json!("/root/.znn/genesis.json"));
    cfg.insert("Name", json!(format!("devnet-{name}")));
    cfg.insert("LogLevel", json!("info"));
    cfg.insert(
        "RPC",
        json!({
            "EnableHTTP": true,
            "EnableWS": true,
            "HTTPHost": "0.0.0.0",
            "HTTPPort": 35997,
            "WSHost": "0.0.0.0",
            "WSPort": 35998,
            "Endpoints": Vec::<String>::new(),
            "HTTPVirtualHosts": ["*"],
            "HTTPCors": ["*"],
            "WSOrigins": ["*"],
        }),
    );
    cfg.insert(
        "Net",
        json!({
            "ListenHost": "0.0.0.0",
            "ListenPort": 35995,
            "MinPeers": min_peers,
            "MinConnectedPeers": min_connected_peers,
            "Seeders": seeders,
            "BootstrapPeers": bootstrap_peers,
        }),
    );
    write_json(path, &cfg)
}

#[allow(dead_code)]
fn pillar_seeders_except(enodes: &HashMap<&'static str, String>, self_role: &str) -> Vec<String> {
    let mut seeders = Vec::with_capacity(PILLARS.len().saturating_sub(1));
    for p in PILLARS {
        if p.role != self_role {
            if let Some(enode) = enodes.get(p.role) {
                seeders.push(enode.clone());
            }
        }
    }
    seeders
}

fn relay_seeders_except(enodes: &HashMap<&'static str, String>, self_role: &str) -> Vec<String> {
    let mut seeders = Vec::with_capacity(PILLARS.len() + RELAYS.len().saturating_sub(1));
    for p in PILLARS {
        if let Some(enode) = enodes.get(p.role) {
            seeders.push(enode.clone());
        }
    }
    for r in RELAYS {
        if r.role != self_role {
            if let Some(enode) = enodes.get(r.role) {
                seeders.push(enode.clone());
            }
        }
    }
    seeders
}

fn write_json<T: Serialize>(path: &Path, v: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = to_json_indent_4(v)?;
    write_file_mode(path, &bytes, 0o644)?;
    println!("wrote config: {}", path.display());
    Ok(())
}

fn file_exists(p: &Path) -> bool {
    fs::metadata(p).is_ok()
}

fn run_verify_genesis(path: &Path) -> Result<()> {
    let bytes = fs::read(path)?;
    let cfg =
        decode_genesis_config_json(&bytes).map_err(|err| app_err!("decode genesis: {err}"))?;
    check_genesis(Some(&cfg)).map_err(|err| app_err!("CheckGenesis: {err}"))?;

    let pillar_count = cfg
        .pillar_config
        .as_ref()
        .map(|p| p.pillars.len())
        .unwrap_or(0);
    if cfg.pillar_config.is_none() || pillar_count != PILLARS.len() {
        app_bail!(
            "expected exactly {} pillars, got {pillar_count}",
            PILLARS.len()
        );
    }

    let Some(token_cfg) = cfg.token_config.as_ref() else {
        app_bail!("no tokens defined");
    };
    if token_cfg.tokens.is_empty() {
        app_bail!("no tokens defined");
    }

    for token_opt in &token_cfg.tokens {
        let Some(t) = token_opt.as_ref() else {
            app_bail!("token entry is null");
        };
        let is_zero = t
            .total_supply
            .as_ref()
            .is_none_or(|supply| supply.to_string() == "0");
        if is_zero {
            app_bail!(
                "token {} has zero TotalSupply (likely JSON tag mismatch)",
                t.token_name.to_string_lossy()
            );
        }
    }

    println!(
        "genesis OK: ChainIdentifier={}, pillars={}, tokens={}",
        cfg.chain_identifier,
        pillar_count,
        token_cfg.tokens.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_wallet::{Config as WalletConfig, Manager as WalletManager};

    fn test_keystore() -> KeyStore {
        let entropy = entropy_from_mnemonic(DEV_MNEMONIC).unwrap();
        keystore_from_entropy(entropy).unwrap()
    }

    /// 1:1 port of Go `TestWriteKeystoreRoundtrip` (`cmd/devnet-keygen/main_test.go`).
    #[test]
    fn test_write_keystore_roundtrip() {
        let ks = test_keystore();
        let want_addr = ks.base_address;

        let cases = [
            ("current-empty-path", String::new()),
            (
                "legacy-container-path",
                format!("/root/.znn/wallet/{want_addr}"),
            ),
        ];

        for (name, path_override) in cases {
            let dir = ScratchDir::new("zenon-app-devnet-keygen").unwrap();
            let dst = dir.path().join(want_addr.to_string());

            write_keystore(&ks, want_addr, &dst)
                .unwrap_or_else(|e| panic!("{name}: write_keystore: {e}"));

            if !path_override.is_empty() {
                let data = fs::read(&dst).unwrap();
                let mut raw: BTreeMap<String, Value> = serde_json::from_slice(&data).unwrap();
                raw.insert("Path".to_string(), Value::String(path_override));
                let updated = to_json_indent_4(&raw).unwrap();
                write_file_mode(&dst, &updated, 0o600).unwrap();
            }

            let mut m = WalletManager::new(WalletConfig::new(dir.path().to_str().unwrap()));
            m.start().unwrap();

            let got = m
                .get_key_file_and_decrypt(dst.to_str().unwrap(), DEV_PASSWORD)
                .unwrap_or_else(|e| panic!("{name}: get_key_file_and_decrypt: {e}"));
            assert_eq!(got.base_address, want_addr, "{name}: BaseAddress mismatch");
        }
    }

    #[test]
    fn test_exclude_and_seeder_helpers() {
        let entries = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(
            exclude_entry(&entries, "b"),
            vec!["a".to_string(), "c".to_string()]
        );

        let mut enodes = HashMap::new();
        enodes.insert("pillar", "e-p1".to_string());
        enodes.insert("pillar2", "e-p2".to_string());
        enodes.insert("pillar3", "e-p3".to_string());
        enodes.insert("rpc", "e-rpc".to_string());
        enodes.insert("observer", "e-obs".to_string());

        assert_eq!(
            pillar_seeders_except(&enodes, "pillar2"),
            vec!["e-p1".to_string(), "e-p3".to_string()]
        );
        assert_eq!(
            relay_seeders_except(&enodes, "rpc"),
            vec![
                "e-p1".to_string(),
                "e-p2".to_string(),
                "e-p3".to_string(),
                "e-obs".to_string(),
            ]
        );
    }

    #[test]
    fn test_parse_go_flags() {
        assert_eq!(
            parse_cli_args(["devnet-keygen", "-force", "-verify-genesis=foo.json"]).unwrap(),
            Cli {
                force: true,
                verify_genesis: "foo.json".to_string(),
            }
        );
        assert_eq!(
            parse_cli_args(["devnet-keygen", "-force=false"]).unwrap(),
            Cli {
                force: false,
                verify_genesis: String::new(),
            }
        );
        assert_eq!(
            parse_cli_args([
                "devnet-keygen",
                "--force=false",
                "--verify-genesis",
                "g.json"
            ])
            .unwrap(),
            Cli {
                force: false,
                verify_genesis: "g.json".to_string(),
            }
        );
        assert_eq!(
            parse_cli_args(["devnet-keygen", "-force=1"]).unwrap(),
            Cli {
                force: true,
                verify_genesis: String::new(),
            }
        );
        assert_eq!(
            parse_cli_args(["devnet-keygen", "-h"]).unwrap_err(),
            FlagError::Help
        );
    }

    #[test]
    fn test_verify_genesis_rejects_wrong_pillar_count() {
        // Embedded mainnet genesis has != 3 pillars, so verify-genesis rejects it cleanly.
        let dir = ScratchDir::new("zenon-app-devnet-keygen").unwrap();
        let path = dir.path().join("genesis.json");
        fs::write(&path, zenon_genesis::EMBEDDED_GENESIS_JSON).unwrap();
        let err = run_verify_genesis(&path).unwrap_err();
        assert!(
            err.to_string().contains("expected exactly 3 pillars"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_run_in_temp_workspace_generates_keys_and_configs() {
        let dir = ScratchDir::new("zenon-app-devnet-keygen").unwrap();
        let devnet_dir = dir.path().join(DEVNET_DIR);
        fs::create_dir_all(&devnet_dir).unwrap();
        fs::write(
            devnet_dir.join("genesis.json"),
            r#"{"ChainIdentifier": 99}"#,
        )
        .unwrap();

        run_in(dir.path(), false).unwrap();

        // Check generated configs & keys exist for all pillars, relays, and clients.
        for p in PILLARS {
            let p_dir = p.dir(dir.path());
            assert!(p_dir.join("config.json").exists());
            assert!(p_dir.join("network-private-key").exists());
            let raw: Value =
                serde_json::from_slice(&fs::read(p_dir.join("config.json")).unwrap()).unwrap();
            assert_eq!(raw["Name"], format!("devnet-{}", p.role));
            assert_eq!(raw["Net"]["MinPeers"], if p.is_bootstrap { 0 } else { 1 });
            assert_eq!(raw["Net"]["MinConnectedPeers"], 3);
            assert_eq!(raw["Net"]["Seeders"].as_array().unwrap().len(), 2);
            assert_eq!(raw["Net"]["BootstrapPeers"].as_array().unwrap().len(), 2);
        }
        for r in RELAYS {
            let r_dir = r.dir(dir.path());
            assert!(r_dir.join("config.json").exists());
            assert!(r_dir.join("network-private-key").exists());
            let raw: Value =
                serde_json::from_slice(&fs::read(r_dir.join("config.json")).unwrap()).unwrap();
            assert_eq!(raw["Net"]["Seeders"].as_array().unwrap().len(), 4);
            assert_eq!(raw["Net"]["BootstrapPeers"].as_array().unwrap().len(), 3);
        }
        for c in CLIENTS {
            let c_dir = c.dir(dir.path());
            assert!(c_dir.join("config.json").exists());
            assert!(!c_dir.join("network-private-key").exists());
            let raw: Value =
                serde_json::from_slice(&fs::read(c_dir.join("config.json")).unwrap()).unwrap();
            assert_eq!(raw["Net"]["Seeders"].as_array().unwrap().len(), 1);
            assert_eq!(raw["Net"]["BootstrapPeers"].as_array().unwrap().len(), 1);
        }

        // Running again without --force preserves existing network-private-key.
        let key_before = fs::read(PILLARS[0].dir(dir.path()).join("network-private-key")).unwrap();
        run_in(dir.path(), false).unwrap();
        let key_after = fs::read(PILLARS[0].dir(dir.path()).join("network-private-key")).unwrap();
        assert_eq!(key_before, key_after);

        // Running with --force regenerates network-private-key.
        run_in(dir.path(), true).unwrap();
        let key_forced = fs::read(PILLARS[0].dir(dir.path()).join("network-private-key")).unwrap();
        assert_ne!(key_before, key_forced);
    }
}
