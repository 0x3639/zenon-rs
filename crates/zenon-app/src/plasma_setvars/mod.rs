//! Command `plasma-setvars` shows the plasma variables of a chain, or sets them with the key of the
//! spork address, through the JSON-RPC of a node (go-zenon-v1 `cmd/plasma-setvars/main.go`).

use std::env;
use std::io::{self, ErrorKind, Write};
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    AB_BYTE_DATA_PLASMA, ACCOUNT_BLOCK_BASE_PLASMA, EMBEDDED_SIMPLE_PLASMA,
};
use zenon_abi::definition::{PlasmaVariables, ABI_PLASMA, SET_VARIABLES_METHOD_NAME};
use zenon_common::encoding::base64::encode_base64;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::go_fmt::go_quote;
use zenon_common::go_fs::{go_filepath_clean, go_read_file};
use zenon_common::go_unmarshal::{Decoded, Unmarshal};
use zenon_common::params::{PlasmaProfile, ProtocolParams, ALPHANET_CHAIN_IDENTIFIER};
use zenon_common::types::{Address, Hash, HashHeight, PLASMA_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_node::rpc::server::raw::whole_value;
use zenon_nom::{AccountBlock, Nonce, BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION};
use zenon_pow::dp::MIN_RESOURCE_PRICE;
use zenon_pow::pow::{get_data_hash, get_threshold_by_difficulty, hash_with_nonce};
use zenon_wallet::{parse_key_file, KeyFile, KeyPair, KeyStore};
use zeroize::Zeroizing;

use crate::goflag::{process_args, FlagError, FlagKind, FlagSet, FlagSpec, ParsedFlags};
use bid::{plasma_bid, Quote};
use rpc::{has_an_at, Answer, Client, Momentum, DEADLINE_EXCEEDED};

pub mod bid;
pub mod rpc;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(90);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How often to ask for the state of the account while the chain goes on.
const SNAPSHOT_ATTEMPTS: usize = 5;

const MOMENTUM: &str = "ledger.getFrontierMomentum";
const VARIABLES: &str = "embedded.plasma.getVariables";

fn flag_set() -> FlagSet {
    use FlagKind::{Bool, Duration, String, Uint64};
    FlagSet::new(vec![
        FlagSpec::new(
            "rpc",
            String,
            "https://testnet.zenon.info:35997",
            "Node RPC endpoint (http://, https://, ws://, or wss://)",
        ),
        FlagSpec::new(
            "profile",
            String,
            "stress",
            "Throughput profile: stress (120 cap / 50 target), flat (120 cap / 100 target), high (150 cap / 120 target), or default (20 cap / 5 target)",
        ),
        FlagSpec::new(
            "max-base",
            Uint64,
            "0",
            "Override maxBasePlasmaInMomentum (range [210000, 2100000000])",
        ),
        FlagSpec::new("fused-target", Uint64, "0", "Override fusedPlasmaTarget"),
        FlagSpec::new("pow-target", Uint64, "0", "Override powPlasmaTarget"),
        FlagSpec::new(
            "max-pct",
            Uint64,
            "0",
            "Override maxPriceChangePercent (range [1, 100])",
        ),
        FlagSpec::new(
            "denom",
            Uint64,
            "0",
            "Override priceChangeDenominator (range [1, 100])",
        ),
        FlagSpec::new(
            "chain-id",
            Uint64,
            "0",
            "Safety check: fail if node chainIdentifier differs (required when publishing to Alphanet chain-id 1; e.g. 73404 for testnet)",
        ),
        FlagSpec::new(
            "keyfile",
            String,
            "",
            "Path to Zenon encrypted keyfile for SporkAddress",
        ),
        FlagSpec::new(
            "password-env",
            String,
            "ZNN_KEYFILE_PASSWORD",
            "Environment variable containing keyfile password",
        ),
        FlagSpec::new(
            "password-file",
            String,
            "",
            "Path to file containing keyfile password (takes precedence over --password-env)",
        ),
        FlagSpec::new(
            "mnemonic-env",
            String,
            "",
            "Environment variable containing BIP-39 mnemonic (alternative to --keyfile)",
        ),
        FlagSpec::new(
            "mnemonic-file",
            String,
            "",
            "Path to file containing BIP-39 mnemonic (alternative to --keyfile)",
        ),
        FlagSpec::new(
            "index",
            Uint64,
            "0",
            "SLIP-0010 account derivation index m/44'/73404'/<index>'",
        ),
        FlagSpec::new(
            "plasma-headroom",
            Uint64,
            "2",
            "Dynamic Plasma headroom multiplier on fused plasma bid",
        ),
        FlagSpec::new(
            "get",
            Bool,
            "false",
            "Read-only: print current on-chain Plasma variables and exit",
        ),
        FlagSpec::new(
            "dry-run",
            Bool,
            "false",
            "Build, pack, and sign SetVariables transaction without publishing",
        ),
        FlagSpec::new(
            "wait",
            Bool,
            "true",
            "Wait for confirmation and verify via embedded.plasma.getVariables",
        ),
        FlagSpec::new(
            "timeout",
            Duration,
            "1m30s",
            "End-to-end command and confirmation timeout",
        ),
    ])
}

/// Whether an unknown flag is a URL that ends at a `=` in its password: `-http://name:12=34@host`.
/// The `@` is not in the name of the flag then. A password comes after a colon.
fn is_cut_in_a_password(name: &str, args: &[String]) -> bool {
    let start = format!("{name}=");
    let is_it = |arg: &&String| arg.trim_start_matches('-').starts_with(&start);
    name.contains(':') && args.iter().filter(is_it).any(|arg| has_an_at(arg))
}

/// The program, with the arguments of this process.
pub fn main() -> ExitCode {
    // Whoever closed the output does not want it.
    let complain = |text: &str| {
        let _ = io::stderr().write_all(text.as_bytes());
    };
    let failed = |code: u8, err: &str| {
        complain(&format!("plasma-setvars: {err}\n"));
        ExitCode::from(code)
    };
    // A URL in a wrong place can have a password like any other.
    let hidden = "an argument with an @ is wrong and not shown: a URL goes after --rpc";
    let of_arguments = |err: String| match has_an_at(&err) {
        true => hidden.into(),
        false => err,
    };
    let args = match process_args() {
        Ok(args) => args,
        Err(err) => return failed(2, &of_arguments(err)),
    };
    let flags = match flag_set().parse(&args) {
        Ok(flags) => flags,
        Err(err) => {
            let usage = flag_set().usage("plasma-setvars");
            if err == FlagError::Help {
                complain(&usage);
                return ExitCode::SUCCESS;
            }
            let err = match err {
                FlagError::NotDefined(name) if is_cut_in_a_password(&name, &args) => hidden.into(),
                err => of_arguments(err.to_string()),
            };
            complain(&format!("{err}\n{usage}"));
            return failed(2, &err);
        }
    };
    if !flags.args().is_empty() {
        let args = flags.args().join(" ");
        return failed(2, &of_arguments(format!("unexpected positional arguments [{args}] (use --flag=false for boolean flags, e.g. --wait=false)")));
    }
    let index = flags.uint64("index");
    let Ok(index) = u32::try_from(index) else {
        let max = u32::MAX;
        let err = format!("--index {index} out of uint32 range [0, {max}]");
        return failed(2, &err);
    };
    match run(&flags, index) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => failed(1, &err),
    }
}

/// `frontierAccountBlockResp`.
#[derive(Default)]
struct AccountFrontier {
    hash: String,
    height: u64,
}

impl Answer for AccountFrontier {
    const TYPE: &'static str = "main.frontierAccountBlockResp";
    const FIELDS: &'static [&'static str] = &["hash", "height"];

    fn decode(&mut self, d: &mut Unmarshal, field: &str, raw: &[u8]) -> Decoded {
        match field {
            "hash" => d.string(raw, &mut self.hash),
            _ => d.integer(raw, &mut self.height, "uint64"),
        }
    }
}

impl Answer for Quote {
    const TYPE: &'static str = "main.requiredPoWResp";
    const FIELDS: &'static [&'static str] = &[
        "availablePlasma",
        "basePlasma",
        "requiredDifficulty",
        "requiredFusedPlasma",
    ];

    fn decode(&mut self, d: &mut Unmarshal, field: &str, raw: &[u8]) -> Decoded {
        let number = match field {
            "availablePlasma" => &mut self.available,
            "basePlasma" => &mut self.base,
            "requiredDifficulty" => &mut self.difficulty,
            _ => &mut self.fused,
        };
        d.integer(raw, number, "uint64")
    }
}

/// `accountBlockStatusResp`.
#[derive(Default)]
struct BlockStatus {
    block: AccountFrontier,
    is_confirmed: bool,
}

impl Answer for BlockStatus {
    const TYPE: &'static str = "main.accountBlockStatusResp";
    const FIELDS: &'static [&'static str] = &["hash", "height", "confirmationDetail"];

    fn decode(&mut self, d: &mut Unmarshal, field: &str, raw: &[u8]) -> Decoded {
        if field != "confirmationDetail" {
            return self.block.decode(d, field, raw);
        }
        self.is_confirmed = raw != b"null";
        Ok(())
    }
}

/// `plasmaVariablesRPC`.
struct Variables(PlasmaVariables);

impl Default for Variables {
    fn default() -> Self {
        Self(PlasmaVariables {
            max_base_plasma_in_momentum: 0,
            fused_plasma_target: 0,
            pow_plasma_target: 0,
            max_price_change_percent: 0,
            price_change_denominator: 0,
        })
    }
}

impl Answer for Variables {
    const TYPE: &'static str = "main.plasmaVariablesRPC";
    const FIELDS: &'static [&'static str] = &[
        "MaxBasePlasmaInMomentum",
        "FusedPlasmaTarget",
        "PowPlasmaTarget",
        "MaxPriceChangePercent",
        "PriceChangeDenominator",
    ];

    fn decode(&mut self, d: &mut Unmarshal, field: &str, raw: &[u8]) -> Decoded {
        let vars = &mut self.0;
        let number = match field {
            "MaxBasePlasmaInMomentum" => &mut vars.max_base_plasma_in_momentum,
            "FusedPlasmaTarget" => &mut vars.fused_plasma_target,
            "PowPlasmaTarget" => &mut vars.pow_plasma_target,
            "MaxPriceChangePercent" => {
                return d.integer(raw, &mut vars.max_price_change_percent, "uint8")
            }
            _ => return d.integer(raw, &mut vars.price_change_denominator, "uint8"),
        };
        d.integer(raw, number, "uint64")
    }
}

/// Prints a line. Nobody publishes a block for somebody who has stopped to look: Go is killed then.
fn say(line: &str) -> Result<(), String> {
    match writeln!(io::stdout(), "{line}") {
        Err(err) if err.kind() == ErrorKind::BrokenPipe => Err("write stdout: broken pipe".into()),
        _ => Ok(()),
    }
}

fn run(flags: &ParsedFlags, index: u32) -> Result<(), String> {
    let timeout = flags.duration("timeout").unwrap_or(DEFAULT_TIMEOUT);
    let deadline = Instant::now() + timeout;
    let mut client = Client::new(&flags.string("rpc"), REQUEST_TIMEOUT)?;
    let wanted_chain = flags.uint64("chain-id");
    let is_dry = flags.bool("dry-run");
    let publishes = !flags.bool("get") && !is_dry;
    let frontier = |client: &mut Client, what: &str| {
        let momentum = client.get::<Momentum>(MOMENTUM, json!([]), deadline);
        momentum.map_err(|err| format!("{what} frontier momentum: {err}"))
    };

    let momentum = frontier(&mut client, "fetch")?;
    check_chain(&momentum, wanted_chain, publishes)?;
    let current = client.get::<Variables>(VARIABLES, json!([]), deadline);
    let Variables(current) =
        current.map_err(|err| format!("fetch current plasma variables: {err}"))?;
    let (fusion_price, work_price) =
        prices(&momentum).unwrap_or((MIN_RESOURCE_PRICE, MIN_RESOURCE_PRICE));
    say(&format!(
        "Connected: {} (chainId={}, height={}, momentumVersion={}, activePrices=(pF={fusion_price}, pW={work_price}))",
        client.shown_url(),
        momentum.chain_identifier,
        momentum.height,
        momentum.version
    ))?;
    say(&summary("Current On-Chain PlasmaVariables", &current))?;
    if flags.bool("get") {
        return Ok(());
    }

    let target = target_variables(flags)?;
    say(&summary("Target PlasmaVariables", &target))?;
    if current == target {
        return say("On-chain PlasmaVariables already match target; nothing to submit.");
    }

    let key = spork_key(flags, index)?;
    let data = ABI_PLASMA.pack_method(
        SET_VARIABLES_METHOD_NAME,
        &[
            AbiValue::from(target.max_base_plasma_in_momentum),
            target.fused_plasma_target.into(),
            target.pow_plasma_target.into(),
            target.max_price_change_percent.into(),
            target.price_change_denominator.into(),
        ],
    );
    let data = data.map_err(|err| format!("ABI pack Plasma.SetVariables: {err}"))?;

    // The prices, the account and the quote have to be of the same momentum.
    let mut attempts = 0..SNAPSHOT_ATTEMPTS;
    let (momentum, account, quote) = loop {
        if attempts.next().is_none() {
            return Err(format!("frontier momentum changed across {SNAPSHOT_ATTEMPTS} consecutive quote attempts; retry when chain head stabilizes"));
        }
        let before = frontier(&mut client, "fetch")?;
        check_chain(&before, wanted_chain, publishes)?;
        let address = key.address.to_string();
        let account = client
            .call::<AccountFrontier>("ledger.getFrontierAccountBlock", json!([address]), deadline)
            .map_err(|err| format!("fetch spork account frontier ({address}): {err}"))?;
        let block = json!([{
            "address": address,
            "blockType": BLOCK_TYPE_USER_SEND,
            "toAddress": PLASMA_CONTRACT.to_string(),
            "data": encode_base64(&data),
        }]);
        let quote = client
            .get::<Quote>(
                "embedded.plasma.getRequiredPoWForAccountBlock",
                block,
                deadline,
            )
            .map_err(|err| format!("query required plasma/PoW: {err}"))?;
        let after = frontier(&mut client, "re-fetch")?;
        if !after.hash.is_empty() && (&after.hash, after.height) == (&before.hash, before.height) {
            break (before, account.unwrap_or_default(), quote);
        }
    };

    let parse_hash = |what: &str, hash: &str| {
        Hash::from_hex(hash).map_err(|_| {
            let hash = go_quote(hash);
            format!("parse {what} hash {hash}: types: invalid 64-character hex hash")
        })
    };
    let previous_hash = match account.hash.as_str() {
        "" => Hash::default(),
        hash => parse_hash("account frontier", hash)?,
    };
    let acknowledged = HashHeight {
        hash: parse_hash("frontier momentum", &momentum.hash)?,
        height: momentum.height,
    };
    let base = match quote.base {
        0 => EMBEDDED_SIMPLE_PLASMA + (data.len() as u64 - 4) * AB_BYTE_DATA_PLASMA,
        base => base,
    };
    let quote = Quote { base, ..quote };
    let (fused_plasma, difficulty) =
        plasma_bid(&quote, prices(&momentum), flags.uint64("plasma-headroom"))
            .map_err(|err| format!("compute tx plasma/difficulty: {err}"))?;
    let mut nonce = Nonce::default();
    if difficulty > 0 {
        let available = quote.available;
        say(&format!(
            "Mining PoW nonce (difficulty={difficulty}, availableFused={available})..."
        ))?;
        nonce = mine(key.address, previous_hash, difficulty, deadline)
            .map_err(|err| format!("mine PoW nonce: {err}"))?;
    }

    let mut block = AccountBlock {
        version: 1,
        chain_identifier: momentum.chain_identifier,
        block_type: BLOCK_TYPE_USER_SEND,
        previous_hash,
        height: account.height.wrapping_add(1),
        momentum_acknowledged: acknowledged,
        address: key.address,
        to_address: PLASMA_CONTRACT,
        token_standard: ZNN_TOKEN_STANDARD,
        data,
        fused_plasma,
        difficulty,
        nonce,
        public_key: key.public.to_vec(),
        ..AccountBlock::default()
    };
    block.hash = block.compute_hash();
    block.signature = key.sign(block.hash.as_bytes()).to_vec();
    let hash = block.hash.to_string();
    say(&format!(
        "Signed Plasma.SetVariables tx:\n  sender      = {} (height={})\n  toAddress   = {}\n  selector    = 0x{} ({} bytes ABI)\n  txHash      = {hash}\n  fusedPlasma = {fused_plasma} (available={}, basePlasma={base})\n  difficulty  = {difficulty}",
        block.address,
        block.height,
        block.to_address,
        encode_hex(&block.data[..4]),
        block.data.len(),
        quote.available
    ))?;
    if is_dry {
        return say("Dry-run enabled; transaction was NOT published.");
    }

    client
        .call_raw(
            "ledger.publishRawTransaction",
            json!([block_json(&block)]),
            deadline,
        )
        .map_err(|err| format!("publish Plasma.SetVariables: {err}"))?;
    say(&format!(
        "Published tx {hash} via ledger.publishRawTransaction."
    ))?;
    match flags.bool("wait") {
        true => wait_for(&mut client, &hash, &target, deadline),
        false => Ok(()),
    }
}

/// Waits until the block is in a momentum and the contract has received it. Errors on the way do
/// not matter.
fn wait_for(
    client: &mut Client,
    hash: &str,
    target: &PlasmaVariables,
    deadline: Instant,
) -> Result<(), String> {
    say("Waiting for send confirmation and PlasmaContract auto-receive...")?;
    let mut is_confirmed = false;
    let mut next = Instant::now() + POLL_INTERVAL;
    loop {
        if !is_confirmed {
            let status =
                client.call::<BlockStatus>("ledger.getAccountBlockByHash", json!([hash]), deadline);
            is_confirmed = status.is_ok_and(|s| s.is_some_and(|s| s.is_confirmed));
            if is_confirmed {
                say(&format!(
                    "Send block {hash} confirmed on-chain; awaiting PlasmaContract auto-receive..."
                ))?;
            }
        }
        if is_confirmed {
            let active = client.get::<Variables>(VARIABLES, json!([]), deadline);
            if let Some(Variables(active)) = active.ok().filter(|active| active.0 == *target) {
                return say(&summary(
                    "Verified Active On-Chain PlasmaVariables",
                    &active,
                ));
            }
        }
        thread::sleep(next.min(deadline).saturating_duration_since(Instant::now()));
        let now = Instant::now();
        if now >= deadline {
            return Err(format!("timed out waiting for {VARIABLES} to match target (sendConfirmed={is_confirmed}): {DEADLINE_EXCEEDED}"));
        }
        while next <= now {
            next += POLL_INTERVAL;
        }
    }
}

/// Refuses another chain than the wanted one, and the main network unless it is wanted.
fn check_chain(momentum: &Momentum, wanted: u64, publishes: bool) -> Result<(), String> {
    let chain = momentum.chain_identifier;
    if wanted > 0 && chain != wanted {
        return Err(format!(
            "chainId mismatch: node reports {chain}, expected --chain-id {wanted}"
        ));
    }
    if publishes && chain == ALPHANET_CHAIN_IDENTIFIER && wanted != chain {
        return Err(format!("refusing to publish Plasma.SetVariables on Alphanet mainnet (chainId={chain}) without explicit --chain-id {chain}"));
    }
    Ok(())
}

/// The prices of fused plasma and of work for blocks after this momentum, from Dynamic Plasma on.
fn prices(momentum: &Momentum) -> Option<(u64, u64)> {
    let prices = (momentum.next_fusion_price, momentum.next_work_price);
    (momentum.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION).then_some(prices)
}

fn target_variables(flags: &ParsedFlags) -> Result<PlasmaVariables, String> {
    let name = flags.string("profile");
    let profile = PlasmaProfile::from_name(&name).filter(|_| !name.trim().is_empty());
    let Some(profile) = profile else {
        let name = go_quote(&name);
        return Err(format!(
            "unknown --profile {name} (want stress, flat, or default)"
        ));
    };
    let params = ProtocolParams::alphanet().with_plasma_profile(profile);
    let mut vars = PlasmaVariables::defaults_from_params(&params);
    for (name, variable) in [
        ("max-base", &mut vars.max_base_plasma_in_momentum),
        ("fused-target", &mut vars.fused_plasma_target),
        ("pow-target", &mut vars.pow_plasma_target),
    ] {
        if flags.is_set(name) {
            *variable = flags.uint64(name);
        }
    }
    for (name, variable) in [
        ("max-pct", &mut vars.max_price_change_percent),
        ("denom", &mut vars.price_change_denominator),
    ] {
        if flags.is_set(name) {
            let value = flags.uint64(name);
            let valid = u8::try_from(value).ok().filter(|v| (1..=100).contains(v));
            *variable = valid.ok_or_else(|| format!("--{name} {value} out of range [1, 100]"))?;
        }
    }
    if !vars.within_limits() {
        return Err(format!("invalid PlasmaVariables {{MaxBasePlasmaInMomentum:{} FusedPlasmaTarget:{} PowPlasmaTarget:{} MaxPriceChangePercent:{} PriceChangeDenominator:{}}}: forbidden parameter", vars.max_base_plasma_in_momentum, vars.fused_plasma_target, vars.pow_plasma_target, vars.max_price_change_percent, vars.price_change_denominator));
    }
    Ok(vars)
}

/// `formatVarsSummary`.
fn summary(label: &str, vars: &PlasmaVariables) -> String {
    let plasma = |name: &str, plasma: u64, what: &str| {
        let sends = plasma / ACCOUNT_BLOCK_BASE_PLASMA;
        let per_second = plasma as f64 / ACCOUNT_BLOCK_BASE_PLASMA as f64 / 10.0;
        format!(
            "  {name:<23} = {plasma} ({sends} simple sends/momentum, {per_second:.1} TPS {what})\n"
        )
    };
    format!(
        "{label}:\n{}{}{}  MaxPriceChangePercent   = {}\n  PriceChangeDenominator  = {}",
        plasma(
            "MaxBasePlasmaInMomentum",
            vars.max_base_plasma_in_momentum,
            "cap"
        ),
        plasma("FusedPlasmaTarget", vars.fused_plasma_target, "target"),
        plasma("PowPlasmaTarget", vars.pow_plasma_target, "target"),
        vars.max_price_change_percent,
        vars.price_change_denominator
    )
}

/// The key of the account that may set the variables. No error has a secret.
fn spork_key(flags: &ParsedFlags, index: u32) -> Result<KeyPair, String> {
    let [key_file, words_file, words_env] =
        ["keyfile", "mnemonic-file", "mnemonic-env"].map(|name| flags.string(name));
    let store = if !key_file.is_empty() {
        let password = read_secret(
            &flags.string("password-file"),
            &flags.string("password-env"),
            "keyfile password",
        )?;
        let shown = go_quote(&key_file);
        let file =
            read_key_file(&key_file).map_err(|err| format!("read keyfile {shown}: {err}"))?;
        file.decrypt(password)
            .map_err(|err| format!("decrypt keyfile {shown}: {err}"))?
    } else if !words_file.is_empty() || !words_env.is_empty() {
        let words = read_secret(&words_file, &words_env, "mnemonic")?;
        let words = Zeroizing::new(String::from_utf8_lossy(&words).into_owned());
        KeyStore::from_mnemonic(&words).map_err(|err| format!("parse mnemonic: {err}"))?
    } else {
        return Err("spork authority key required: provide --keyfile (with --password-file or --password-env) or --mnemonic-file / --mnemonic-env".into());
    };
    let key = store.derive_for_index(index);
    key.map_err(|err| format!("derive account index {index}: {err}"))
}

/// `wallet.ReadKeyFile`, also with Go's text for what is not JSON.
fn read_key_file(path: &str) -> Result<KeyFile, String> {
    let path = go_filepath_clean(path);
    let json = go_read_file(Path::new(&path)).map_err(|err| err.to_string())?;
    whole_value(&json)?;
    parse_key_file(&json, path).map_err(|err| err.to_string())
}

/// A secret without the ends of its lines, from a file or else from a variable of the environment.
fn read_secret(file: &str, variable: &str, what: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    let secret = if !file.is_empty() {
        go_read_file(Path::new(file))
            .map_err(|err| format!("read {what} file {}: {err}", go_quote(file)))?
    } else if !variable.is_empty() {
        let value = env::var_os(variable).filter(|value| !value.is_empty());
        let value = value.ok_or_else(|| {
            let variable = go_quote(variable);
            format!("{what} environment variable {variable} is unset or empty")
        })?;
        value.into_encoded_bytes()
    } else {
        return Err(format!("missing {what} source"));
    };
    let mut secret = Zeroizing::new(secret);
    while secret.pop_if(|b| matches!(b, b'\r' | b'\n')).is_some() {}
    Ok(secret)
}

/// The lowest nonce that is good for this difficulty (`pow.MinePoWNonce`).
fn mine(
    address: Address,
    previous_hash: Hash,
    difficulty: u64,
    deadline: Instant,
) -> Result<Nonce, String> {
    if difficulty <= 1 && Instant::now() < deadline {
        return Ok(Nonce::default());
    }
    let data = get_data_hash(address, previous_hash);
    let threshold = get_threshold_by_difficulty(difficulty);
    let mut nonce = 0u64;
    loop {
        if nonce.is_multiple_of(4096) && Instant::now() >= deadline {
            return Err(DEADLINE_EXCEEDED.into());
        }
        let bytes = nonce.to_le_bytes();
        if u64::from_le_bytes(hash_with_nonce(data, &bytes)) >= threshold {
            return Ok(Nonce::new(bytes));
        }
        nonce = nonce.wrapping_add(1);
    }
}

/// The block for `ledger.publishRawTransaction`.
fn block_json(block: &AccountBlock) -> serde_json::Value {
    json!({
        "version": block.version,
        "chainIdentifier": block.chain_identifier,
        "blockType": block.block_type,
        "hash": block.hash.to_string(),
        "previousHash": block.previous_hash.to_string(),
        "height": block.height,
        "momentumAcknowledged": {
            "hash": block.momentum_acknowledged.hash.to_string(),
            "height": block.momentum_acknowledged.height,
        },
        "address": block.address.to_string(),
        "toAddress": block.to_address.to_string(),
        "amount": "0",
        "tokenStandard": block.token_standard.to_string(),
        "fromBlockHash": block.from_block_hash.to_string(),
        "descendantBlocks": [],
        "data": encode_base64(&block.data),
        "fusedPlasma": block.fused_plasma,
        "difficulty": block.difficulty,
        "nonce": encode_hex(&block.nonce.data),
        "publicKey": encode_base64(&block.public_key),
        "signature": encode_base64(&block.signature),
    })
}
