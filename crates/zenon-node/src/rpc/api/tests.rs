//! 1:1 port of Go `rpc/api/*_test.go` (all 24 tests across 6 files):
//! - `ledger_detailed_budget_test.go` (4)
//! - `ledger_types_bounds_test.go` (2)
//! - `ledger_types_test.go` (10)
//! - `ledger_unreceived_test.go` (6)
//! - `stats_test.go` (1) + `NetworkInfoResponse` `"self"` wire check
//! - `utils_test.go` (1)

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use zenon_abi::definition::TokenInfo;
use zenon_chain::account::AccountStore;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{Chain, ChainError};
use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::hex::decode_hex;
use zenon_common::math::WireInt;
use zenon_common::storage::{KvEntries, KvError, KvIter, KvRead, KvWrite as _, MemKv};
use zenon_common::sync::Mutex;
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard, ZNN_TOKEN_STANDARD,
};
use zenon_genesis::mock as g;
use zenon_nom::{
    deserialize_momentum, AccountBlock as NomAccountBlock, DetailedMomentum as NomDetailedMomentum,
    Momentum as NomMomentum, MomentumHeader, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
    MAX_AMOUNT_DIGITS,
};
use zenon_p2p::RemoteAddr;
use zenon_store::{entry_by_height_key, Patch};

use crate::rpc::api::errors::err_detailed_momentum_too_large;
use crate::rpc::api::ledger::{
    read_account_blocks, LedgerApi, UNRECEIVED_MAX_OFFSET, UNRECEIVED_MAX_PAGE_SIZE,
};
use crate::rpc::api::ledger_types::{
    detailed_momentums_by_height, ledger_account_blocks_to_rpc, ledger_momentum_to_rpc,
    momentums_by_height, momentums_by_page, AccountBlock, AccountBlockList, BalanceInfo,
    DetailedMomentum, DetailedMomentumList, LedgerReads, MomentumList,
    DETAILED_MOMENTUMS_BYTE_BUDGET, DETAILED_MOMENTUMS_ENVELOPE_BYTES, MAX_PAIRED_DEPTH,
};
use crate::rpc::api::oversized::OversizedMomentums;
use crate::rpc::api::stats::{remote_host, NetworkInfoResponse, Peer};
use crate::rpc::api::utils::FrontierStore;
use crate::rpc::api::utils::{get_range, newest_page, RPC_MAX_COUNT_SIZE};
use crate::rpc::apis::get_public_apis;
use crate::rpc::server::{Params, RpcContext, ServiceBuilder, ServiceRegistry};
use crate::zenon::mock::{
    new_mock_zenon, new_mock_zenon_with_custom_epoch_duration, MockZenon, MockZenonImpl,
    SKIP_VM_CHANGES,
};
use crate::zenon::Zenon;

// ---------------------------------------------------------------------------
// 1. utils_test.go (1 test) & stats_test.go (1 test + NetworkInfoResponse "self")
// ---------------------------------------------------------------------------

#[test]
fn test_newest_page_reaches_both_ends_of_the_heights() {
    let page = |total, index, size| newest_page(total, index, size).collect::<Vec<u64>>();
    let empty = Vec::<u64>::new();
    assert_eq!(page(u64::MAX, 0, 2), [u64::MAX - 1, u64::MAX]);
    assert_eq!(page(u64::MAX, 1, 2), [u64::MAX - 3, u64::MAX - 2]);
    assert_eq!(page(5, 0, 2), [4, 5]);
    assert_eq!(page(5, 2, 2), [1]);
    assert_eq!(page(4, 1, 2), [1, 2]);
    assert_eq!(page(4, 2, 2), empty);
    assert_eq!(page(4, u32::MAX, u32::MAX), empty);
    assert_eq!(page(4, 0, 0), empty);
    assert_eq!(page(0, 0, 2), empty);
    // `more` of an account's page is whether heights below its first are left.
    assert_eq!(*newest_page(4, 0, 0).start(), 1);
    assert_eq!(*newest_page(4, 2, 2).start(), 1);
}

#[test]
fn test_get_range_large_index_does_not_wrap() {
    assert_eq!(get_range(4_194_304, 1024, 100), (100, 100));
    assert_eq!(get_range(u32::MAX, 1024, 100), (100, 100));
    assert_eq!(get_range(u32::MAX, u32::MAX, 100), (100, 100));
    assert_eq!(get_range(1, 50, 100), (50, 100));
    assert_eq!(get_range(2, 50, 120), (100, 120));
    assert_eq!(get_range(0, 0, 100), (0, 0));
}

#[test]
fn test_remote_host_and_network_info_self_field() {
    let cases = [
        (
            RemoteAddr::Custom {
                network: "tcp".to_owned(),
                addr: "192.168.1.1:35995".to_owned(),
            },
            "192.168.1.1",
        ),
        (
            RemoteAddr::Custom {
                network: "tcp".to_owned(),
                addr: "[::1]:35995".to_owned(),
            },
            "::1",
        ),
        (
            RemoteAddr::Custom {
                network: "libp2p".to_owned(),
                addr: "/ip4/10.0.0.5/tcp/35995".to_owned(),
            },
            "10.0.0.5",
        ),
        (
            RemoteAddr::Custom {
                network: "libp2p".to_owned(),
                addr: "/ip6/2001:db8::1/tcp/35995".to_owned(),
            },
            "2001:db8::1",
        ),
        (
            RemoteAddr::Custom {
                network: "libp2p".to_owned(),
                addr: "/dns4/seed.zenon.network/tcp/35995".to_owned(),
            },
            "seed.zenon.network",
        ),
    ];
    for (addr, want) in cases {
        assert_eq!(remote_host(&addr), want);
    }

    // Verify NetworkInfoResponse serializes & deserializes with Go wire field name "self".
    let net_info = NetworkInfoResponse {
        num_peers: 1,
        peers: vec![Peer {
            public_key: "pk1".to_owned(),
            ip: "1.2.3.4".to_owned(),
            name: "peer1".to_owned(),
        }],
        self_node: Peer {
            public_key: "pk0".to_owned(),
            ip: "127.0.0.1".to_owned(),
            name: "*self*".to_owned(),
        },
    };
    let val = serde_json::to_value(&net_info).unwrap();
    assert_eq!(val["self"]["name"], serde_json::json!("*self*"));
    assert!(val.get("self_node").is_none());
    let round_trip: NetworkInfoResponse = serde_json::from_value(val).unwrap();
    assert_eq!(round_trip, net_info);
}

// ---------------------------------------------------------------------------
// 2. ledger_types_test.go (10 tests)
// ---------------------------------------------------------------------------

#[test]
fn test_balance_info_unmarshal_json_null_token() {
    let data = r#"{"token":null,"balance":"100"}"#;
    let bi: BalanceInfo = serde_json::from_str(data).unwrap();
    assert!(bi.token_info.is_none());
    assert_eq!(bi.balance, WireInt::from_u64(100));
}

#[test]
fn test_balance_info_unmarshal_json_missing_token() {
    let data = r#"{"balance":"100"}"#;
    let bi: BalanceInfo = serde_json::from_str(data).unwrap();
    assert!(bi.token_info.is_none());
    assert_eq!(bi.balance, WireInt::from_u64(100));
}

#[test]
fn test_balance_info_unmarshal_json_valid_token() {
    let data = r#"{"token":{"name":"Zenon","symbol":"ZNN","domain":"zenon.network","totalSupply":"1000000","decimals":8,"owner":"z1qqdt06lnwz57x38rwlyutcx5wgrtl0ynkfe3kv","tokenStandard":"zts1znnxxxxxxxxxxxxx9z4ulx","maxSupply":"1000000","isBurnable":true,"isMintable":true,"isUtility":true},"balance":"100"}"#;
    let bi: BalanceInfo = serde_json::from_str(data).unwrap();
    let tok = bi.token_info.expect("token_info");
    assert_eq!(tok.token_name, "Zenon");
    assert_eq!(tok.token_symbol, "ZNN");
}

#[test]
fn test_balance_info_round_trip_null_token() {
    let data = r#"{"token":null,"balance":"100"}"#;
    let bi: BalanceInfo = serde_json::from_str(data).unwrap();
    assert!(bi.token_info.is_none());
    let out = serde_json::to_vec(&bi).unwrap();
    let obj: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&out).unwrap();
    assert!(obj.contains_key("token"));
    assert!(obj["token"].is_null());
}

#[test]
fn test_account_block_list_unmarshal_json_null_element() {
    let data = r#"{"list":[null],"count":0,"more":false}"#;
    let abl: AccountBlockList = serde_json::from_str(data).unwrap();
    assert!(abl.list.is_empty());
}

#[test]
fn test_account_block_list_unmarshal_json_mixed_null_and_valid() {
    let addr = Address::parse("z1qqdt06lnwz57x38rwlyutcx5wgrtl0ynkfe3kv").unwrap();
    let original = AccountBlock {
        block: NomAccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: 0,
            address: addr,
            to_address: addr,
            amount: WireInt::ZERO,
            token_standard: ZNN_TOKEN_STANDARD,
            ..Default::default()
        },
        ..Default::default()
    };
    let block_json = serde_json::to_string(&original).unwrap();
    let data = format!(r#"{{"list":[null,{block_json}],"count":1,"more":false}}"#);
    let abl: AccountBlockList = serde_json::from_str(&data).unwrap();
    assert_eq!(abl.list.len(), 1);
    assert_eq!(abl.list[0].block.version, 1);
}

#[test]
fn test_account_block_unmarshal_json_null_descendant_is_an_error() {
    let err = serde_json::from_str::<AccountBlock>(
        r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":[null]}"#,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("index 0"), "err={err}");

    let err = serde_json::from_str::<AccountBlock>(
        r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":[{"height":2,"nonce":"0000000000000000","descendantBlocks":[null]}]}"#,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("index 0"), "err={err}");

    let block: AccountBlock = serde_json::from_str(
        r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":[{"height":2,"nonce":"0000000000000000"}]}"#,
    )
    .unwrap();
    let ledger = block.to_ledger_block();
    assert_eq!(ledger.descendant_blocks.len(), 1);
    assert_eq!(ledger.descendant_blocks[0].height, 2);

    for text in [
        r#"{"height":1,"nonce":"0000000000000000"}"#,
        r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":[]}"#,
        r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":null}"#,
    ] {
        let b: AccountBlock = serde_json::from_str(text).unwrap();
        assert!(b.block.descendant_blocks.is_empty());
    }

    let err = serde_json::from_str::<AccountBlock>(
        r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":[{"height":2,"nonce":"0000000000000000"},null]}"#,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("index 1"), "err={err}");
}

#[test]
fn test_account_block_unmarshal_json_null_descendant_in_paired_block_is_an_error() {
    let err = serde_json::from_str::<AccountBlock>(
        r#"{"height":1,"nonce":"0000000000000000","pairedAccountBlock":{"height":2,"nonce":"0000000000000000","descendantBlocks":[null]}}"#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("depth 1") && err.contains("index 0"),
        "err={err}"
    );

    let err = serde_json::from_str::<AccountBlock>(
        r#"{"height":1,"nonce":"0000000000000000","pairedAccountBlock":{"height":2,"nonce":"0000000000000000","pairedAccountBlock":{"height":3,"nonce":"0000000000000000","descendantBlocks":[{"height":4,"nonce":"0000000000000000"},null]}}}"#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("depth 2") && err.contains("index 1"),
        "err={err}"
    );

    let valid: AccountBlock = serde_json::from_str(
        r#"{"height":1,"nonce":"0000000000000000","pairedAccountBlock":{"height":2,"nonce":"0000000000000000","descendantBlocks":[{"height":3,"nonce":"0000000000000000"}]}}"#,
    )
    .unwrap();
    assert_eq!(
        valid
            .paired_account_block
            .as_ref()
            .unwrap()
            .block
            .descendant_blocks
            .len(),
        1
    );
}

#[test]
fn test_account_block_list_unmarshal_json_null_descendant_in_element_is_an_error() {
    let err = serde_json::from_str::<AccountBlockList>(
        r#"{"list":[null,{"height":1,"nonce":"0000000000000000","descendantBlocks":[null]}],"count":1,"more":false}"#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("list element 1") && err.contains("index 0"),
        "err={err}"
    );

    let err = serde_json::from_str::<AccountBlockList>(
        r#"{"list":[{"height":1,"nonce":"0000000000000000","pairedAccountBlock":{"height":2,"nonce":"0000000000000000","descendantBlocks":[null]}}],"count":1,"more":false}"#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("list element 0") && err.contains("depth 1"),
        "err={err}"
    );

    let list: AccountBlockList = serde_json::from_str(
        r#"{"list":[null,{"height":1,"nonce":"0000000000000000","descendantBlocks":[{"height":2,"nonce":"0000000000000000"}]}],"count":1,"more":false}"#,
    )
    .unwrap();
    assert_eq!(list.list.len(), 1);
    assert_eq!(list.list[0].to_ledger_block().descendant_blocks.len(), 1);
}

#[test]
fn test_detailed_momentum_list_unmarshal_json_null_descendant_is_an_error() {
    let err = serde_json::from_str::<DetailedMomentumList>(
        r#"{"list":[{"momentum":{"height":1},"blocks":[{"height":1,"nonce":"0000000000000000","descendantBlocks":[null]}]}],"count":1}"#,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("index 0"), "err={err}");

    let list: DetailedMomentumList = serde_json::from_str(
        r#"{"list":[{"momentum":{"height":1},"blocks":[{"height":1,"nonce":"0000000000000000","descendantBlocks":[{"height":2,"nonce":"0000000000000000"}]}]}],"count":1}"#,
    )
    .unwrap();
    assert_eq!(list.list.len(), 1);
    assert_eq!(list.list[0].account_blocks.len(), 1);
    assert_eq!(
        list.list[0].account_blocks[0].block.descendant_blocks.len(),
        1
    );
}

// ---------------------------------------------------------------------------
// 3. ledger_types_bounds_test.go (2 tests)
// ---------------------------------------------------------------------------

fn nested_descendants_json(depth: usize) -> String {
    let mut s = String::with_capacity(depth * 60 + 48);
    for _ in 0..depth {
        s.push_str(r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":["#);
    }
    s.push_str(r#"{"height":1,"nonce":"0000000000000000"}"#);
    for _ in 0..depth {
        s.push_str("]}");
    }
    s
}

#[test]
fn test_account_block_unmarshal_json_amount_and_supply_length_are_bounded() {
    let longest = "9".repeat(MAX_AMOUNT_DIGITS);
    let too_long = format!("{longest}9");

    let valid = format!(
        r#"{{"height":1,"nonce":"0000000000000000","amount":"{longest}","token":{{"totalSupply":"{longest}","maxSupply":"{longest}"}},"pairedAccountBlock":{{"height":2,"nonce":"0000000000000000","amount":"{longest}","token":{{"totalSupply":"{longest}","maxSupply":"{longest}"}}}}}}"#
    );
    let block = AccountBlock::unmarshal_json(valid.as_bytes()).unwrap();
    assert_eq!(block.block.amount.to_string(), longest);
    assert_eq!(
        block.token_info.as_ref().unwrap().total_supply.to_string(),
        longest
    );
    assert_eq!(
        block.token_info.as_ref().unwrap().max_supply.to_string(),
        longest
    );
    let paired = block.paired_account_block.as_ref().unwrap();
    assert_eq!(paired.block.amount.to_string(), longest);
    assert_eq!(
        paired.token_info.as_ref().unwrap().max_supply.to_string(),
        longest
    );

    let cases: [(&str, String, &[&str]); 7] = [
        (
            "root amount",
            format!(r#"{{"height":1,"nonce":"0000000000000000","amount":"{too_long}"}}"#),
            &["amount"],
        ),
        (
            "root total supply",
            format!(
                r#"{{"height":1,"nonce":"0000000000000000","token":{{"totalSupply":"{too_long}"}}}}"#
            ),
            &["totalSupply"],
        ),
        (
            "root max supply",
            format!(
                r#"{{"height":1,"nonce":"0000000000000000","token":{{"maxSupply":"{too_long}"}}}}"#
            ),
            &["maxSupply"],
        ),
        (
            "descendant amount",
            format!(
                r#"{{"height":1,"nonce":"0000000000000000","descendantBlocks":[{{"height":2,"nonce":"0000000000000000","amount":"{too_long}"}}]}}"#
            ),
            &["amount"],
        ),
        (
            "paired amount",
            format!(
                r#"{{"height":1,"nonce":"0000000000000000","pairedAccountBlock":{{"height":2,"nonce":"0000000000000000","amount":"{too_long}"}}}}"#
            ),
            &["amount", "depth 1"],
        ),
        (
            "paired supply",
            format!(
                r#"{{"height":1,"nonce":"0000000000000000","pairedAccountBlock":{{"height":2,"nonce":"0000000000000000","token":{{"maxSupply":"{too_long}"}}}}}}"#
            ),
            &["maxSupply", "depth 1"],
        ),
        (
            "paired descendant amount",
            format!(
                r#"{{"height":1,"nonce":"0000000000000000","pairedAccountBlock":{{"height":2,"nonce":"0000000000000000","descendantBlocks":[{{"height":3,"nonce":"0000000000000000","amount":"{too_long}"}}]}}}}"#
            ),
            &["amount", "depth 1"],
        ),
    ];
    for (name, text, wants) in cases {
        let err = AccountBlock::unmarshal_json(text.as_bytes()).unwrap_err();
        for w in wants {
            assert!(err.contains(w), "{name}: err={err} missing {w}");
        }
    }

    let list_json = format!(
        r#"{{"list":[null,{{"height":1,"nonce":"0000000000000000","token":{{"totalSupply":"{too_long}"}}}}],"count":1,"more":false}}"#
    );
    let err = serde_json::from_str::<AccountBlockList>(&list_json)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("list element 1") && err.contains("totalSupply"),
        "err={err}"
    );

    // 2 MiB digit string must be rejected quickly without BigInt parsing.
    let digits = "7".repeat(2 << 20);
    for text in [
        format!(r#"{{"height":1,"nonce":"0000000000000000","amount":"{digits}"}}"#),
        format!(
            r#"{{"height":1,"nonce":"0000000000000000","token":{{"totalSupply":"{digits}"}}}}"#
        ),
    ] {
        let start = Instant::now();
        assert!(AccountBlock::unmarshal_json(text.as_bytes()).is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}

#[test]
fn test_account_block_unmarshal_json_paired_blocks_have_a_limit() {
    let nested = |depth: usize| {
        let open = r#"{"height":1,"nonce":"0000000000000000","pairedAccountBlock":"#;
        format!("{}null{}", open.repeat(depth + 1), "}".repeat(depth + 1))
    };
    let mut block = AccountBlock::unmarshal_json(nested(MAX_PAIRED_DEPTH).as_bytes()).unwrap();
    let mut depth = 0;
    while let Some(paired) = block.paired_account_block {
        block = *paired;
        depth += 1;
    }
    assert_eq!(depth, MAX_PAIRED_DEPTH);

    for depth in [MAX_PAIRED_DEPTH + 1, 2000] {
        let err = AccountBlock::unmarshal_json(nested(depth).as_bytes()).unwrap_err();
        assert_eq!(err, "paired block at depth 17: too many paired blocks");
    }
}

#[test]
fn test_account_block_unmarshal_json_descendant_decode_is_linear() {
    let chain = nested_descendants_json(4000);
    let wide = format!(
        r#"{{"height":1,"nonce":"0000000000000000","descendantBlocks":[{}{chain}]}}"#,
        format!("{chain},").repeat(7)
    );
    let start = Instant::now();
    let block = AccountBlock::unmarshal_json(wide.as_bytes()).unwrap();
    assert!(start.elapsed() < Duration::from_secs(5));
    let ledger = block.to_ledger_block();
    assert_eq!(ledger.descendant_blocks.len(), 8);
    assert_eq!(ledger.descendant_blocks[0].descendant_blocks.len(), 1);

    // 6000 nested descendants exceeds Go's 10,000 delimiter nesting ceiling (2 delimiters/level).
    assert!(AccountBlock::unmarshal_json(nested_descendants_json(6000).as_bytes()).is_err());

    // Failure at depth 4900 fails fast with bounded error message.
    let mut deep = String::new();
    for _ in 0..4900 {
        deep.push_str(r#"{"height":1,"nonce":"0000000000000000","descendantBlocks":["#);
    }
    deep.push_str(&format!(
        r#"{{"height":1,"nonce":"0000000000000000","amount":"{}"}}"#,
        "9".repeat(MAX_AMOUNT_DIGITS + 1)
    ));
    for _ in 0..4900 {
        deep.push_str("]}");
    }
    let start = Instant::now();
    let err = AccountBlock::unmarshal_json(deep.as_bytes()).unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(err.len() <= 1024, "err len = {}", err.len());
    assert!(err.contains("amount"), "err={err}");
}

// ---------------------------------------------------------------------------
// 4. ledger_detailed_budget_test.go (4 tests)
// ---------------------------------------------------------------------------

const BUDGET_FIXTURE_MOMENTUMS: usize = 6;
const BUDGET_FIXTURE_BLOCKS_PER_MOM: usize = 2;
const BUDGET_FIXTURE_BLOCK_DATA_BYTES: usize = 256;
const RECEIVE_MOMENTUM_HEIGHT: u64 = 2 + BUDGET_FIXTURE_MOMENTUMS as u64;

#[derive(Default)]
struct BudgetCounts {
    momentums: usize,
    read: usize,
    paired: usize,
    prefetched: usize,
}

/// [`LedgerReads`] decorator counting the reads `detailed_momentums_by_height` performs
/// (Go `countingMomentumStore`).
struct CountingReads {
    inner: FrontierStore,
    counts: Arc<Mutex<BudgetCounts>>,
}

impl LedgerReads for CountingReads {
    fn get_frontier_identifier(&self) -> Result<HashHeight, ChainError> {
        LedgerReads::get_frontier_identifier(&self.inner)
    }
    fn get_momentum_header_by_height(
        &self,
        height: u64,
    ) -> Result<Option<MomentumHeader>, ChainError> {
        LedgerReads::get_momentum_header_by_height(&self.inner, height)
    }
    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
        LedgerReads::get_frontier_momentum(&self.inner)
    }
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<NomMomentum>, ChainError> {
        self.counts.lock().momentums += 1;
        LedgerReads::get_momentum_by_height(&self.inner, height)
    }
    fn get_account_block(
        &self,
        header: AccountHeader,
    ) -> Result<Option<NomAccountBlock>, ChainError> {
        self.counts.lock().read += 1;
        LedgerReads::get_account_block(&self.inner, header)
    }
    fn get_account_block_by_hash(&self, hash: Hash) -> Result<Option<NomAccountBlock>, ChainError> {
        self.counts.lock().paired += 1;
        LedgerReads::get_account_block_by_hash(&self.inner, hash)
    }
    fn get_block_which_receives(&self, hash: Hash) -> Result<Option<NomAccountBlock>, ChainError> {
        self.counts.lock().paired += 1;
        LedgerReads::get_block_which_receives(&self.inner, hash)
    }
    fn get_block_confirmation_height(&self, hash: Hash) -> Result<u64, ChainError> {
        LedgerReads::get_block_confirmation_height(&self.inner, hash)
    }
    fn get_token_info_by_ts(&self, ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        LedgerReads::get_token_info_by_ts(&self.inner, ts)
    }
    fn prefetch_momentum(&self, momentum: &NomMomentum) -> Result<NomDetailedMomentum, ChainError> {
        self.counts.lock().prefetched += 1;
        LedgerReads::prefetch_momentum(&self.inner, momentum)
    }
    fn for_each_unreceived(
        &self,
        address: Address,
        f: &mut dyn FnMut(Hash) -> Result<bool, ChainError>,
    ) -> Result<(), ChainError> {
        LedgerReads::for_each_unreceived(&self.inner, address, f)
    }
}

/// Counting reads over `chain`'s current frontier store.
fn counting_reads(chain: &Arc<Chain>, counts: &Arc<Mutex<BudgetCounts>>) -> CountingReads {
    CountingReads {
        inner: chain.get_frontier_momentum_store().expect("frontier store"),
        counts: Arc::clone(counts),
    }
}

/// `detailed_momentums_by_height` over counting reads (Go: through `countingChain`).
fn counted_detailed_momentums(
    chain: &Arc<Chain>,
    counts: &Arc<Mutex<BudgetCounts>>,
    height: u64,
    count: u64,
    budget: usize,
) -> Result<DetailedMomentumList, crate::rpc::server::RpcCallError> {
    detailed_momentums_by_height(
        &RpcContext::default(),
        &counting_reads(chain, counts),
        &OversizedMomentums::default(),
        height,
        count,
        budget,
    )
}

fn new_budget_fixture() -> (
    Arc<MockZenonImpl>,
    LedgerApi,
    Arc<Chain>,
    Arc<Mutex<BudgetCounts>>,
) {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    let mut receive_headers = Vec::new();
    for m in 0..BUDGET_FIXTURE_MOMENTUMS {
        for b in 0..BUDGET_FIXTURE_BLOCKS_PER_MOM {
            let mut data = vec![(m * 10 + b + 1) as u8; BUDGET_FIXTURE_BLOCK_DATA_BYTES];
            data[0] = (m + 1) as u8;
            let sent = mock
                .insert_send_block(
                    NomAccountBlock {
                        address: g::USER1.address,
                        to_address: g::USER2.address,
                        token_standard: ZNN_TOKEN_STANDARD,
                        amount: WireInt::from_u64(1),
                        data,
                        ..Default::default()
                    },
                    None,
                    SKIP_VM_CHANGES,
                )
                .expect("send block inserted");
            if m == 0 {
                receive_headers.push(sent.header());
            }
        }
        mock.insert_new_momentum();
    }
    // One receive-only momentum at RECEIVE_MOMENTUM_HEIGHT.
    for hdr in receive_headers {
        mock.insert_receive_block(hdr, None, None, SKIP_VM_CHANGES);
    }
    mock.insert_new_momentum();

    let counts = Arc::new(Mutex::new(BudgetCounts::default()));
    let chain = mock.chain();
    let z: Arc<dyn Zenon> = mock.clone();
    let api = LedgerApi::new(z);
    (mock, api, chain, counts)
}

fn unbudgeted_reference(
    chain: &Arc<Chain>,
    api: &LedgerApi,
    height: u64,
    count: u64,
) -> (DetailedMomentumList, Vec<usize>) {
    let headers: MomentumList = api.get_momentums_by_height(height, count).unwrap();
    let store = chain.get_frontier_momentum_store().unwrap();
    let mut list = Vec::with_capacity(headers.list.len());
    let mut sizes = Vec::with_capacity(headers.list.len());
    for m in headers.list {
        let detailed = store.prefetch_momentum(&m.inner).unwrap();
        let blocks =
            ledger_account_blocks_to_rpc(&RpcContext::default(), &store, &detailed.account_blocks)
                .unwrap();
        let dm = DetailedMomentum {
            account_blocks: blocks,
            momentum: ledger_momentum_to_rpc(detailed.momentum),
        };
        sizes.push(serde_json::to_vec(&dm).unwrap().len());
        list.push(dm);
    }
    (
        DetailedMomentumList {
            list,
            count: headers.count,
            more: false,
        },
        sizes,
    )
}

fn encoded_list_size(sizes: &[usize], k: usize) -> usize {
    let mut size = DETAILED_MOMENTUMS_ENVELOPE_BYTES;
    for (i, &s) in sizes.iter().take(k).enumerate() {
        size += s;
        if i > 0 {
            size += 1;
        }
    }
    size
}

#[test]
fn test_get_detailed_momentums_by_height_small_range_is_byte_identical() {
    let (mock, api, chain, _) = new_budget_fixture();
    for (height, count) in [
        (1, 1),
        (1, 3),
        (2, 4),
        (1, RPC_MAX_COUNT_SIZE),
        (RECEIVE_MOMENTUM_HEIGHT, 5),
        (RECEIVE_MOMENTUM_HEIGHT + 1, 3),
        (100, 0),
        (u64::MAX, 2),
    ] {
        let (ref_list, _) = unbudgeted_reference(&chain, &api, height, count);
        let got = api.get_detailed_momentums_by_height(height, count).unwrap();
        let want_bytes = serde_json::to_vec(&ref_list).unwrap();
        let have_bytes = serde_json::to_vec(&got).unwrap();
        assert_eq!(have_bytes, want_bytes, "height={height} count={count}");
        assert!(!std::str::from_utf8(&have_bytes)
            .unwrap()
            .contains("\"more\""));
    }
    mock.stop_panic();
}

#[test]
fn test_detailed_momentums_by_height_stops_at_byte_budget() {
    let (mock, api, chain, counts) = new_budget_fixture();
    let height = 2u64;
    let count = BUDGET_FIXTURE_MOMENTUMS as u64;
    let (ref_list, sizes) = unbudgeted_reference(&chain, &api, height, count);
    assert_eq!(ref_list.list.len(), BUDGET_FIXTURE_MOMENTUMS);
    for &s in &sizes {
        assert!(s >= BUDGET_FIXTURE_BLOCKS_PER_MOM * BUDGET_FIXTURE_BLOCK_DATA_BYTES);
    }

    for k in 1..BUDGET_FIXTURE_MOMENTUMS {
        let mut cases = vec![(encoded_list_size(&sizes, k), k)];
        if k > 1 {
            cases.push((encoded_list_size(&sizes, k) - 1, k - 1));
        }
        for (budget, want) in cases {
            *counts.lock() = BudgetCounts::default();
            let got = counted_detailed_momentums(&chain, &counts, height, count, budget).unwrap();
            assert_eq!(got.list.len(), want, "budget={budget}");
            assert!(got.more, "budget={budget}");
            let c = counts.lock();
            assert_eq!(c.momentums, want + 1);
            assert_eq!(c.prefetched, 0);
            let encoded = serde_json::to_vec(&got.list).unwrap();
            assert!(encoded.len() <= budget);
            assert_eq!(encoded, serde_json::to_vec(&ref_list.list[..want]).unwrap());
            assert_eq!(got.count, ref_list.count);
        }
    }

    // Whole range at exact budget is complete.
    *counts.lock() = BudgetCounts::default();
    let got = counted_detailed_momentums(
        &chain,
        &counts,
        height,
        count,
        encoded_list_size(&sizes, BUDGET_FIXTURE_MOMENTUMS),
    )
    .unwrap();
    assert_eq!(got.list.len(), BUDGET_FIXTURE_MOMENTUMS);
    assert!(!got.more);
    assert_eq!(counts.lock().momentums, BUDGET_FIXTURE_MOMENTUMS);
    mock.stop_panic();
}

/// Like go-zenon-v1, every list of momentums ends where the store has lost one, whichever way it
/// runs. The node's own store cannot lose one, so this chain is in memory.
#[test]
fn test_momentum_lists_end_at_a_lost_momentum() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/vectors/rpc_v1_lost_momentum.json"
    );
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let recorded = &file["scenarios"]["lost_momentum"];
    let hex = |v: &serde_json::Value| decode_hex(v.as_str().unwrap()).unwrap();

    let mut kv = MemKv::new();
    for committed in recorded["momentums"].as_array().unwrap() {
        let bytes = hex(&committed["momentum"]);
        let mut store = MomentumStore::new(None, kv);
        let id = deserialize_momentum(&bytes).unwrap().identifier();
        store.set_frontier(id, &bytes).unwrap();
        kv = store.into_inner();
        for (key, value) in Patch::from_dump(&hex(&committed["changes"]))
            .unwrap()
            .iter()
        {
            match value {
                Some(value) => kv.put(key, value).unwrap(),
                None => kv.delete(key).unwrap(),
            }
        }
    }
    let store = MomentumStore::new(None, kv);
    assert_eq!(store.get_momentum_by_height(3).unwrap(), None);

    let ctx = RpcContext::default();
    let mut compared = 0;
    for case in recorded["cases"].as_array().unwrap() {
        let request: serde_json::Value =
            serde_json::from_str(case["request"].as_str().unwrap()).unwrap();
        let param = |i: usize| request["params"][i].as_u64().unwrap();
        let (a, b) = (param(0), param(1));
        let got = match request["method"].as_str().unwrap() {
            "ledger.getMomentumsByPage" => {
                serde_json::to_string(&momentums_by_page(&ctx, &store, a as u32, b as u32).unwrap())
            }
            // Refused before the store is read.
            _ if a == 0 => continue,
            "ledger.getMomentumsByHeight" => {
                serde_json::to_string(&momentums_by_height(&ctx, &store, a, b).unwrap())
            }
            "ledger.getDetailedMomentumsByHeight" => {
                let (oversized, budget) = (
                    OversizedMomentums::default(),
                    DETAILED_MOMENTUMS_BYTE_BUDGET,
                );
                serde_json::to_string(
                    &detailed_momentums_by_height(&ctx, &store, &oversized, a, b, budget).unwrap(),
                )
            }
            other => panic!("unexpected method {other}"),
        };
        let reply = format!(
            r#"{{"jsonrpc":"2.0","id":{},"result":{}}}"#,
            request["id"],
            got.unwrap()
        );
        assert_eq!(reply, case["response"].as_str().unwrap(), "{request}");
        compared += 1;
    }
    assert_eq!(compared, 7 * 4 * 2 + 8 * 5);
}

/// The same with a store that has only its frontier (`testdata/vectors/chain.json`).
#[test]
fn test_a_list_from_a_lost_momentum_on_is_empty() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/vectors/chain.json"
    );
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let hole = &file["momentum_queries"]["hole_below_frontier"];
    assert_eq!(
        (&hole["higher"], &hole["expected_error"]),
        (&true.into(), &"".into())
    );

    let mut store = MomentumStore::new(None, MemKv::new());
    let bytes = decode_hex(hole["frontier_momentum_proto_hex"].as_str().unwrap()).unwrap();
    let frontier = deserialize_momentum(&bytes).unwrap();
    store.set_frontier(frontier.identifier(), &bytes).unwrap();

    let [height, count] = ["query_height", "count"].map(|name| hole[name].as_u64().unwrap());
    assert!(height < frontier.height);
    let list = momentums_by_height(&RpcContext::default(), &store, height, count).unwrap();
    assert!(list.list.is_empty());
    assert_eq!(list.count, frontier.height as usize);
}

#[test]
fn test_detailed_momentums_by_height_oversized_first_momentum_is_an_error() {
    let (mock, api, chain, counts) = new_budget_fixture();
    let (ref_list, sizes) = unbudgeted_reference(&chain, &api, RECEIVE_MOMENTUM_HEIGHT, 1);
    assert_eq!(ref_list.list.len(), 1);
    let receives = &ref_list.list[0].account_blocks;
    assert_eq!(receives.len(), BUDGET_FIXTURE_BLOCKS_PER_MOM);
    for b in receives {
        assert_eq!(b.block.block_type, BLOCK_TYPE_USER_RECEIVE);
        assert!(b.block.data.is_empty());
        assert_eq!(
            b.paired_account_block.as_ref().unwrap().block.data.len(),
            BUDGET_FIXTURE_BLOCK_DATA_BYTES
        );
    }

    for h in [2u64, RECEIVE_MOMENTUM_HEIGHT] {
        *counts.lock() = BudgetCounts::default();
        let err =
            counted_detailed_momentums(&chain, &counts, h, RPC_MAX_COUNT_SIZE, 1).unwrap_err();
        assert_eq!(err.message(), err_detailed_momentum_too_large().message());
        let c = counts.lock();
        assert_eq!(c.momentums, 1);
        assert_eq!(c.read, 0);
        assert_eq!(c.prefetched, 0);
    }

    // Budget holding only the momentum shell + first block stops at block 2.
    let shell = serde_json::to_vec(&DetailedMomentum {
        momentum: ref_list.list[0].momentum.clone(),
        account_blocks: Vec::new(),
    })
    .unwrap()
    .len();
    let budget =
        DETAILED_MOMENTUMS_ENVELOPE_BYTES + shell + serde_json::to_vec(&receives[0]).unwrap().len();
    *counts.lock() = BudgetCounts::default();
    let err = counted_detailed_momentums(&chain, &counts, RECEIVE_MOMENTUM_HEIGHT, 1, budget)
        .unwrap_err();
    assert_eq!(err.message(), err_detailed_momentum_too_large().message());
    assert_eq!(counts.lock().read, 2);

    // Through LedgerApi with per-instance budget.
    let z: Arc<dyn Zenon> = mock.clone();
    let tight = LedgerApi::new(Arc::clone(&z))
        .with_chain(Arc::clone(&chain))
        .with_detailed_budget(sizes[0]);
    let _ = &counts;
    let err = tight
        .get_detailed_momentums_by_height(RECEIVE_MOMENTUM_HEIGHT, 1)
        .unwrap_err();
    assert_eq!(err.message(), err_detailed_momentum_too_large().message());

    let exact = LedgerApi::new(z)
        .with_chain(chain)
        .with_detailed_budget(encoded_list_size(&sizes, 1));
    let got = exact
        .get_detailed_momentums_by_height(RECEIVE_MOMENTUM_HEIGHT, 1)
        .unwrap();
    assert_eq!(got.list.len(), 1);
    assert!(!got.more);
    mock.stop_panic();
}

#[test]
fn test_get_detailed_momentums_by_height_continues_across_budget() {
    let (mock, api, chain, counts) = new_budget_fixture();
    let height = 2u64;
    let count = BUDGET_FIXTURE_MOMENTUMS as u64;
    let (ref_list, sizes) = unbudgeted_reference(&chain, &api, height, count);

    let z: Arc<dyn Zenon> = mock.clone();
    let budgeted_api = LedgerApi::new(z)
        .with_chain(chain)
        .with_detailed_budget(encoded_list_size(&sizes, 2));

    let mut all = Vec::new();
    let mut next = height;
    let mut left = count;
    let mut calls = 0usize;
    while left > 0 {
        *counts.lock() = BudgetCounts::default();
        let got = budgeted_api
            .get_detailed_momentums_by_height(next, left)
            .unwrap();
        calls += 1;
        assert!(!got.list.is_empty());
        let raw = serde_json::to_string(&got).unwrap();
        assert_eq!(got.more, raw.contains("\"more\":true"));
        if (got.list.len() as u64) < left {
            assert!(got.more);
        }
        let last_h = got.list.last().unwrap().momentum.inner.height;
        all.extend(got.list);
        left -= last_h + 1 - next;
        next = last_h + 1;
    }
    assert!(calls >= 2);
    assert_eq!(
        serde_json::to_vec(&all).unwrap(),
        serde_json::to_vec(&ref_list.list).unwrap()
    );
    mock.stop_panic();
}

// ---------------------------------------------------------------------------
// 4b. Enrichment cost of wide momentums (go-zenon-v1 `accountBlockFormatCache`)
// ---------------------------------------------------------------------------

const WIDE_MOMENTUM_HEIGHT: u64 = 7;
const WIDE_MOMENTUM_BLOCKS: u64 = 1_000;
const WIDE_PAIRED_HEIGHTS: u64 = 4;

#[derive(Default)]
struct WideCounts {
    /// Momentums decoded together with every `AccountHeader` of their content.
    full_momentums: usize,
    /// Momentums decoded without their content.
    headers: usize,
    token_infos: usize,
    blocks: usize,
}

/// One momentum confirming [`WIDE_MOMENTUM_BLOCKS`] sends, each received in one of the
/// [`WIDE_PAIRED_HEIGHTS`] momentums below it; counts what enriching them reads.
struct WideReads {
    inner: FrontierStore,
    momentum: NomMomentum,
    blocks: Vec<NomAccountBlock>,
    counts: Mutex<WideCounts>,
    /// Ends a call as soon as that many blocks have been read.
    end_call: Option<(usize, RpcContext)>,
}

impl WideReads {
    fn new(inner: FrontierStore) -> Self {
        let mut blocks = Vec::new();
        for i in 1..=WIDE_MOMENTUM_BLOCKS {
            blocks.push(NomAccountBlock {
                block_type: BLOCK_TYPE_USER_SEND,
                hash: Hash::new(&i.to_be_bytes()),
                height: i,
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from_u64(i),
                ..Default::default()
            });
        }
        let momentum = NomMomentum {
            height: WIDE_MOMENTUM_HEIGHT,
            hash: Hash::new(b"wide"),
            timestamp_unix: 1_000_000_070,
            content: blocks.iter().map(NomAccountBlock::header).collect(),
            ..Default::default()
        };
        Self {
            inner,
            momentum,
            blocks,
            counts: Mutex::new(WideCounts::default()),
            end_call: None,
        }
    }

    fn count_block(&self) {
        let mut counts = self.counts.lock();
        counts.blocks += 1;
        if let Some((after, ctx)) = &self.end_call {
            if counts.blocks == *after {
                ctx.cancel.cancel();
            }
        }
    }

    fn at(&self, height: u64) -> NomMomentum {
        NomMomentum {
            height,
            hash: Hash::new(&height.to_be_bytes()),
            timestamp_unix: 1_000_000_000 + 10 * height,
            content: self.momentum.content.clone(),
            ..Default::default()
        }
    }
}

impl LedgerReads for WideReads {
    fn get_frontier_identifier(&self) -> Result<HashHeight, ChainError> {
        Ok(self.at(WIDE_MOMENTUM_HEIGHT + 1).identifier())
    }
    fn get_momentum_header_by_height(
        &self,
        height: u64,
    ) -> Result<Option<MomentumHeader>, ChainError> {
        self.counts.lock().headers += 1;
        let m = self.at(height);
        Ok(Some(MomentumHeader {
            hash: m.hash,
            previous_hash: m.previous_hash,
            height: m.height,
            timestamp_unix: m.timestamp_unix,
        }))
    }
    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
        self.counts.lock().full_momentums += 1;
        Ok(Some(self.at(WIDE_MOMENTUM_HEIGHT + 1)))
    }
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<NomMomentum>, ChainError> {
        assert_eq!(height, WIDE_MOMENTUM_HEIGHT);
        self.counts.lock().full_momentums += 1;
        Ok(Some(self.momentum.clone()))
    }
    fn get_account_block(
        &self,
        header: AccountHeader,
    ) -> Result<Option<NomAccountBlock>, ChainError> {
        self.counts.lock().blocks += 1;
        Ok(self
            .blocks
            .get(header.hash_height.height as usize - 1)
            .cloned())
    }
    fn get_account_block_by_hash(&self, _: Hash) -> Result<Option<NomAccountBlock>, ChainError> {
        Ok(None)
    }
    fn get_block_which_receives(&self, hash: Hash) -> Result<Option<NomAccountBlock>, ChainError> {
        self.count_block();
        Ok(Some(NomAccountBlock {
            block_type: BLOCK_TYPE_USER_RECEIVE,
            hash: Hash::new(hash.as_bytes()),
            from_block_hash: hash,
            address: g::USER2.address,
            ..Default::default()
        }))
    }
    fn get_block_confirmation_height(&self, hash: Hash) -> Result<u64, ChainError> {
        Ok(1 + u64::from(hash.as_bytes()[0]) % WIDE_PAIRED_HEIGHTS)
    }
    fn get_token_info_by_ts(&self, ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        self.counts.lock().token_infos += 1;
        LedgerReads::get_token_info_by_ts(&self.inner, ts)
    }
    fn prefetch_momentum(&self, _: &NomMomentum) -> Result<NomDetailedMomentum, ChainError> {
        unreachable!("blocks are read one at a time")
    }
    fn for_each_unreceived(
        &self,
        _: Address,
        _: &mut dyn FnMut(Hash) -> Result<bool, ChainError>,
    ) -> Result<(), ChainError> {
        unreachable!("no mailbox scan")
    }
}

/// Enriching the N blocks of a momentum must not decode an N-header momentum per block: that is
/// O(N^2) for one small unauthenticated request.
#[test]
fn test_detailed_momentum_enrichment_reads_each_momentum_and_token_once() {
    let mock = new_mock_zenon();
    let chain = mock.chain();
    let reads = WideReads::new(chain.get_frontier_momentum_store().expect("frontier store"));
    let got = detailed_momentums_by_height(
        &RpcContext::default(),
        &reads,
        &OversizedMomentums::default(),
        WIDE_MOMENTUM_HEIGHT,
        1,
        usize::MAX,
    )
    .unwrap();
    assert_eq!(got.list.len(), 1);
    assert_eq!(
        got.list[0].account_blocks.len(),
        WIDE_MOMENTUM_BLOCKS as usize
    );
    let counts = reads.counts.lock();
    assert_eq!(counts.blocks, 2 * WIDE_MOMENTUM_BLOCKS as usize);
    assert_eq!(counts.full_momentums, 1);
    assert_eq!(counts.headers, WIDE_PAIRED_HEIGHTS as usize);
    assert_eq!(counts.token_infos, 1);
    drop(counts);
    mock.stop_panic();
}

/// A call that has ended must not go on reading the rest of the momentum.
#[test]
fn test_detailed_momentum_scan_stops_reading_when_the_call_ends() {
    let mock = new_mock_zenon();
    let ctx = RpcContext::default();
    let mut reads = WideReads::new(
        mock.chain()
            .get_frontier_momentum_store()
            .expect("frontier store"),
    );
    reads.end_call = Some((10, ctx.clone()));
    let scan = |oversized| {
        detailed_momentums_by_height(&ctx, &reads, oversized, WIDE_MOMENTUM_HEIGHT, 1, usize::MAX)
    };
    let oversized = OversizedMomentums::default();
    assert_eq!(scan(&oversized).unwrap_err().message(), "context canceled");
    // Each block is read together with its paired block.
    assert_eq!(reads.counts.lock().blocks, 10);
    assert_eq!(scan(&oversized).unwrap_err().message(), "context canceled");
    assert_eq!(reads.counts.lock().blocks, 10);

    let list = ledger_account_blocks_to_rpc(&ctx, &reads, &reads.blocks).map(|list| list.len());
    assert_eq!(list.unwrap_err().message(), "context canceled");
    assert_eq!(reads.counts.lock().blocks, 10);
    mock.stop_panic();
}

/// Methods whose cost depends on the ledger run on the blocking pool. With that pool occupied
/// they wait, while the async workers (P2P, WebSocket pings, cheap calls) go on.
#[test]
fn test_ledger_reads_do_not_occupy_async_workers() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let mock = new_mock_zenon();
    let z: Arc<dyn Zenon> = mock.clone();
    let registry = ServiceRegistry::new();
    registry
        .register_name("ledger", &LedgerApi::new(z))
        .unwrap();
    let address = serde_json::json!(g::USER1.address);
    let calls = [
        ("getDetailedMomentumsByHeight", vec![1.into(), 1.into()]),
        ("getMomentumsByHeight", vec![1.into(), 1.into()]),
        ("getMomentumsByPage", vec![0.into(), 1.into()]),
        (
            "getAccountBlocksByHeight",
            vec![address.clone(), 1.into(), 1.into()],
        ),
        (
            "getAccountBlocksByPage",
            vec![address.clone(), 0.into(), 1.into()],
        ),
        (
            "getUnreceivedBlocksByAddress",
            vec![address.clone(), 0.into(), 1.into()],
        ),
        (
            "getUnconfirmedBlocksByAddress",
            vec![address.clone(), 0.into(), 1.into()],
        ),
        ("getFrontierAccountBlock", vec![address.clone()]),
        ("getAccountBlockByHash", vec![serde_json::json!(Hash::ZERO)]),
        ("getAccountInfoByAddress", vec![address]),
    ];
    runtime.block_on(async {
        let call = |method: &str, args| {
            let callback = registry
                .callback(&format!("ledger.{method}"))
                .unwrap_or_else(|| panic!("{method} is not registered"));
            let method = method.to_owned();
            async move {
                callback
                    .call_method(RpcContext::default(), &method, Params::from_values(args))
                    .await
            }
        };
        let (release, occupied) = std::sync::mpsc::channel::<()>();
        let occupant = tokio::task::spawn_blocking(move || occupied.recv());
        let mut running = Vec::new();
        for (method, args) in calls {
            running.push((method, tokio::spawn(call(method, args))));
        }
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        for (method, task) in &running {
            assert!(!task.is_finished(), "{method} ran on an async worker");
        }
        call("string", vec![]).await.unwrap();
        release.send(()).unwrap();
        occupant.await.unwrap().unwrap();
        for (method, task) in running {
            task.await
                .unwrap()
                .unwrap_or_else(|e| panic!("{method}: {e}"));
        }
    });
    mock.stop_panic();
}

/// Of all methods of the node only two are answered on the async workers, and those have constant
/// answers. A new one belongs on the blocking pool unless it is as cheap.
#[test]
fn test_only_constants_are_answered_on_async_workers() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let mock = new_mock_zenon();
    let z: Arc<dyn Zenon> = mock.clone();
    runtime.block_on(async {
        let (release, occupied) = std::sync::mpsc::channel::<()>();
        let occupant = tokio::task::spawn_blocking(move || occupied.recv());
        let mut running = Vec::new();
        for api in get_public_apis(&z, None) {
            let mut service = ServiceBuilder::new();
            api.service.register(&mut service);
            for (name, callback) in service.callbacks {
                let method = format!("{}.{name}", api.namespace);
                // Even to refuse the missing arguments is left to the pool.
                let call = {
                    let method = method.clone();
                    async move {
                        let params = Params::default();
                        let ctx = RpcContext::default();
                        callback.call_method(ctx, &method, params).await
                    }
                };
                running.push((method, tokio::spawn(call)));
            }
        }
        assert!(running.len() > 70, "{} methods", running.len());
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        let mut answered: Vec<&str> = running
            .iter()
            .filter(|(_, call)| call.is_finished())
            .map(|(method, _)| method.as_str())
            // Asks the system on the pool by itself, or has the answer from an earlier call.
            .filter(|method| *method != "stats.osInfo")
            .collect();
        answered.sort_unstable();
        assert_eq!(answered, ["ledger.string", "stats.processInfo"]);
        release.send(()).unwrap();
        occupant.await.unwrap().unwrap();
        for (method, call) in running {
            let answer = call.await.unwrap_or_else(|e| panic!("{method}: {e}"));
            if let Err(e) = answer {
                assert_ne!(e.message(), "method handler crashed", "{method}");
            }
        }
    });
    mock.stop_panic();
}

// ---------------------------------------------------------------------------
// 5. ledger_unreceived_test.go (6 tests)
// ---------------------------------------------------------------------------

struct UnreceivedFixture {
    mock: Arc<MockZenonImpl>,
    api: LedgerApi,
    pending: Vec<Hash>,
    /// Sends that blocks in the pool receive.
    received: HashSet<Hash>,
    recipient: Address,
    next_advances: Arc<AtomicUsize>,
    block_reads: Arc<AtomicUsize>,
    momentum_pins: Arc<AtomicUsize>,
    pool_reads: Arc<AtomicUsize>,
    blocks: Arc<BTreeMap<Hash, NomAccountBlock>>,
}

/// Momentum reads serving the recipient's mailbox from `pending` (counting every advance) and
/// its send blocks from `blocks` (counting reads); everything else is read from the real
/// frontier store.
struct UnreceivedReads {
    inner: FrontierStore,
    recipient: Address,
    pending: Vec<Hash>,
    next_advances: Arc<AtomicUsize>,
    blocks: Arc<BTreeMap<Hash, NomAccountBlock>>,
    block_reads: Arc<AtomicUsize>,
}

impl LedgerReads for UnreceivedReads {
    fn get_frontier_identifier(&self) -> Result<HashHeight, ChainError> {
        LedgerReads::get_frontier_identifier(&self.inner)
    }
    fn get_momentum_header_by_height(
        &self,
        height: u64,
    ) -> Result<Option<MomentumHeader>, ChainError> {
        LedgerReads::get_momentum_header_by_height(&self.inner, height)
    }
    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
        LedgerReads::get_frontier_momentum(&self.inner)
    }
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<NomMomentum>, ChainError> {
        LedgerReads::get_momentum_by_height(&self.inner, height)
    }
    fn get_account_block(
        &self,
        header: AccountHeader,
    ) -> Result<Option<NomAccountBlock>, ChainError> {
        LedgerReads::get_account_block(&self.inner, header)
    }
    fn get_account_block_by_hash(&self, hash: Hash) -> Result<Option<NomAccountBlock>, ChainError> {
        self.block_reads.fetch_add(1, Ordering::AcqRel);
        Ok(self.blocks.get(&hash).cloned())
    }
    fn get_block_which_receives(&self, _: Hash) -> Result<Option<NomAccountBlock>, ChainError> {
        self.block_reads.fetch_add(1, Ordering::AcqRel);
        Ok(None)
    }
    fn get_block_confirmation_height(&self, _: Hash) -> Result<u64, ChainError> {
        Ok(0)
    }
    fn get_token_info_by_ts(&self, ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        LedgerReads::get_token_info_by_ts(&self.inner, ts)
    }
    fn prefetch_momentum(&self, momentum: &NomMomentum) -> Result<NomDetailedMomentum, ChainError> {
        LedgerReads::prefetch_momentum(&self.inner, momentum)
    }
    fn for_each_unreceived(
        &self,
        address: Address,
        f: &mut dyn FnMut(Hash) -> Result<bool, ChainError>,
    ) -> Result<(), ChainError> {
        assert_eq!(address, self.recipient, "mailbox of an unexpected address");
        for &h in &self.pending {
            self.next_advances.fetch_add(1, Ordering::AcqRel);
            if !f(h)? {
                break;
            }
        }
        Ok(())
    }
}

impl UnreceivedFixture {
    fn new(total: usize, is_received: impl Fn(usize) -> bool) -> Self {
        let mock = new_mock_zenon();
        let recipient = g::USER2.address;
        let mut pending = Vec::with_capacity(total);
        let mut blocks = BTreeMap::new();
        for i in 0..total {
            let mut raw = [0u8; 32];
            raw[24..32].copy_from_slice(&(i as u64 + 1).to_be_bytes());
            let h = Hash::from_bytes(&raw).unwrap();
            pending.push(h);
            blocks.insert(
                h,
                NomAccountBlock {
                    hash: h,
                    block_type: BLOCK_TYPE_USER_SEND,
                    address: g::USER1.address,
                    to_address: recipient,
                    token_standard: ZenonTokenStandard::ZERO,
                    height: (i + 1) as u64,
                    ..Default::default()
                },
            );
        }
        pending.sort_by(|a, b| a.bytes().cmp(b.bytes()));

        let mut received = HashSet::new();
        for (pos, &h) in pending.iter().enumerate() {
            if is_received(pos) {
                received.insert(h);
            }
        }

        let z: Arc<dyn Zenon> = mock.clone();
        let api = LedgerApi::new(z);
        Self {
            mock,
            api,
            pending,
            received,
            recipient,
            next_advances: Arc::new(AtomicUsize::new(0)),
            block_reads: Arc::new(AtomicUsize::new(0)),
            momentum_pins: Arc::new(AtomicUsize::new(0)),
            pool_reads: Arc::new(AtomicUsize::new(0)),
            blocks: Arc::new(blocks),
        }
    }

    /// `ledger.getUnreceivedBlocksByAddress` over the fixture's counted stores.
    fn query(
        &self,
        page_index: u32,
        page_size: u32,
    ) -> Result<AccountBlockList, crate::rpc::server::RpcCallError> {
        let chain = self.mock.chain();
        self.api.get_unreceived_blocks_by_address_with(
            self.recipient,
            page_index,
            page_size,
            || {
                self.pool_reads.fetch_add(1, Ordering::AcqRel);
                self.received
                    .iter()
                    .map(|&from_block_hash| NomAccountBlock {
                        from_block_hash,
                        ..Default::default()
                    })
                    .collect()
            },
            || {
                self.momentum_pins.fetch_add(1, Ordering::AcqRel);
                Ok(UnreceivedReads {
                    inner: chain.get_frontier_momentum_store().expect("frontier store"),
                    recipient: self.recipient,
                    pending: self.pending.clone(),
                    next_advances: Arc::clone(&self.next_advances),
                    blocks: Arc::clone(&self.blocks),
                    block_reads: Arc::clone(&self.block_reads),
                })
            },
        )
    }

    fn reset_counters(&self) {
        self.next_advances.store(0, Ordering::Release);
        self.block_reads.store(0, Ordering::Release);
        self.momentum_pins.store(0, Ordering::Release);
        self.pool_reads.store(0, Ordering::Release);
    }

    fn unreceived(&self) -> Vec<Hash> {
        self.pending
            .iter()
            .copied()
            .filter(|h| !self.received.contains(h))
            .collect()
    }

    fn get(&self, page_index: u32, page_size: u32) -> AccountBlockList {
        self.reset_counters();
        self.query(page_index, page_size).unwrap()
    }

    fn walk(&self, page_size: u32) -> (Vec<Hash>, AccountBlockList) {
        let mut all = Vec::new();
        for page_index in 0u32.. {
            let res = self.get(page_index, page_size);
            all.extend(res.list.iter().map(|b| b.block.hash));
            assert_eq!(
                res.more,
                (page_index as usize + 1) * (page_size as usize) < res.count
            );
            assert!(self.block_reads.load(Ordering::Acquire) <= page_size as usize);
            if !res.more {
                return (all, res);
            }
            assert_eq!(res.list.len(), page_size as usize);
            assert!((page_index as usize) <= self.pending.len());
        }
        unreachable!()
    }
}

fn hashes(list: &AccountBlockList) -> Vec<Hash> {
    list.list.iter().map(|b| b.block.hash).collect()
}

#[test]
fn test_get_unreceived_blocks_by_address_pages_past_first_500() {
    let f = UnreceivedFixture::new(1200, |pos| pos % 5 == 2);
    let want = f.unreceived();
    assert_eq!(want.len(), 960);

    for page_size in [50u32, 37, 1] {
        let (got, last) = f.walk(page_size);
        assert_eq!(got, want);
        assert_eq!(last.count, want.len());
    }

    let first = f.get(0, 50);
    assert_eq!(first.count, 960);
    assert!(first.more);
    assert_eq!(hashes(&first), want[..50]);

    let deep = f.get(15, 50);
    assert_eq!(hashes(&deep), want[750..800]);
    assert!(deep.more);
    assert_eq!(deep.count, 960);
    assert_eq!(f.block_reads.load(Ordering::Acquire), 50);
    f.mock.stop_panic();
}

#[test]
fn test_get_unreceived_blocks_by_address_widens_past_received_entries() {
    let f = UnreceivedFixture::new(2000, |pos| (450..600).contains(&pos));
    let want = f.unreceived();

    let page = f.get(9, 50);
    assert_eq!(hashes(&page), want[450..500]);
    assert!(page.more);
    assert_eq!(page.count, 1850);

    let (got, last) = f.walk(50);
    assert_eq!(got, want);
    assert_eq!(last.count, want.len());
    f.mock.stop_panic();
}

#[test]
fn test_get_unreceived_blocks_by_address_small_mailbox_unchanged() {
    let f = UnreceivedFixture::new(30, |pos| pos % 6 == 0);
    let want = f.unreceived();

    let page = f.get(2, 10);
    assert_eq!(hashes(&page), want[20..25]);
    assert_eq!(page.count, 25);
    assert!(!page.more);

    let past = f.get(3, 10);
    assert!(past.list.is_empty());
    assert_eq!(past.count, 25);
    assert!(!past.more);

    assert_eq!(hashes(&f.get(12, 2)), want[24..25]);

    // No page, only the count, whatever the index.
    for page_index in [0, u32::MAX] {
        let none = f.get(page_index, 0);
        assert!(none.list.is_empty());
        assert_eq!(none.count, 25);
        assert!(!none.more);
    }

    let err = f.query(0, UNRECEIVED_MAX_PAGE_SIZE + 1).unwrap_err();
    assert_eq!(err.message(), "pageSize 51 exceeds max 50");
    f.mock.stop_panic();
}

#[test]
fn test_get_unreceived_blocks_by_address_counts_a_send_it_cannot_read() {
    let mut f = UnreceivedFixture::new(30, |_| false);
    let mut blocks = (*f.blocks).clone();
    blocks.remove(&f.pending[3]);
    f.blocks = Arc::new(blocks);

    let page = f.get(0, 10);
    let mut want = f.pending[..10].to_vec();
    want.remove(3);
    assert_eq!(hashes(&page), want);
    assert_eq!(page.count, 30);
    assert!(page.more);
    f.mock.stop_panic();
}

#[test]
fn test_get_unreceived_blocks_by_address_stops_when_the_call_ends() {
    let mut f = UnreceivedFixture::new(2000, |_| false);
    let ctx = RpcContext::default();
    ctx.cancel.cancel();
    f.api = LedgerApi::new(f.mock.clone()).with_context(ctx);
    let err = f.query(0, 50).unwrap_err();
    assert_eq!(err.message(), "context canceled");
    assert_eq!(f.next_advances.load(Ordering::Acquire), 1);
    assert_eq!(f.block_reads.load(Ordering::Acquire), 0);

    // While somebody can read the answer, the blocks are counted as in go-zenon-v1.
    let ctx = RpcContext::default().with_reader(CancellationToken::new());
    ctx.cancel.cancel();
    f.api = LedgerApi::new(f.mock.clone()).with_context(ctx);
    assert_eq!(f.query(0, 0).unwrap().count, 2000);
    let err = f.query(0, 50).unwrap_err();
    assert_eq!(err.message(), "context canceled");
    assert_eq!(f.block_reads.load(Ordering::Acquire), 0);
    f.mock.stop_panic();
}

#[test]
fn test_get_unreceived_blocks_by_address_offset_bound() {
    let f = UnreceivedFixture::new(UNRECEIVED_MAX_OFFSET as usize + 200, |pos| pos % 100 == 0);
    let want = f.unreceived();
    assert_eq!(want.len(), 10_098);

    let last = f.get((UNRECEIVED_MAX_OFFSET / 50 - 1) as u32, 50);
    assert_eq!(hashes(&last), want[9950..10_000]);
    assert_eq!(last.count, 10_098);
    assert!(last.more);
    assert_eq!(f.block_reads.load(Ordering::Acquire), 50);

    // A page that starts at the bound is refused before anything is read.
    for (page_index, page_size) in [
        ((UNRECEIVED_MAX_OFFSET / 50) as u32, 50),
        (UNRECEIVED_MAX_OFFSET as u32, 1),
        (u32::MAX, UNRECEIVED_MAX_PAGE_SIZE),
    ] {
        f.reset_counters();
        let err = f.query(page_index, page_size).unwrap_err();
        assert_eq!(err.message(), "pageIndex * pageSize must be < 10000");
        assert_eq!(f.momentum_pins.load(Ordering::Acquire), 0);
        assert_eq!(f.pool_reads.load(Ordering::Acquire), 0);
    }
    f.mock.stop_panic();
}

/// An account's store that counts what is read from it, and ends the call with the range read
/// `ends_with` or the block `ends_with_block`.
struct CountedAccount {
    kv: MemKv,
    ctx: RpcContext,
    ends_with: usize,
    ends_with_block: Option<u64>,
    ranges: AtomicUsize,
    entries: AtomicUsize,
    blocks: AtomicUsize,
}

impl KvRead for CountedAccount {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        if key.len() == 9 {
            self.blocks.fetch_add(1, Ordering::AcqRel);
        }
        let last = self.ends_with_block.map(entry_by_height_key);
        if last.is_some_and(|last| last == *key) {
            self.ctx.cancel.cancel();
        }
        self.kv.get(key)
    }

    fn iter_prefix<'a>(&'a self, _prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        panic!("reads a prefix without a bound");
    }

    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        if self.ranges.fetch_add(1, Ordering::AcqRel) + 1 == self.ends_with {
            self.ctx.cancel.cancel();
        }
        let entries = self.kv.read_range(start, end, limit)?;
        self.entries.fetch_add(entries.len(), Ordering::AcqRel);
        Ok(entries)
    }
}

impl CountedAccount {
    /// USER1 with blocks at `heights`, the last of which is its newest one.
    fn with_blocks(ctx: &RpcContext, heights: impl IntoIterator<Item = u64>) -> AccountStore<Self> {
        let mut store = AccountStore::new(g::USER1.address, MemKv::new());
        for height in heights {
            let mut block = NomAccountBlock {
                block_type: BLOCK_TYPE_USER_SEND,
                address: g::USER1.address,
                height,
                ..Default::default()
            };
            block.hash = block.compute_hash();
            let data = block.serialize().unwrap();
            store.set_frontier(block.identifier(), &data).unwrap();
        }
        let counted = Self {
            kv: store.into_inner(),
            ctx: ctx.clone(),
            ends_with: usize::MAX,
            ends_with_block: None,
            ranges: AtomicUsize::new(0),
            entries: AtomicUsize::new(0),
            blocks: AtomicUsize::new(0),
        };
        AccountStore::new(g::USER1.address, counted)
    }

    /// The range reads, the entries that they returned, and the blocks read one by one.
    fn reads(&self) -> [usize; 3] {
        [&self.ranges, &self.entries, &self.blocks].map(|n| n.swap(0, Ordering::AcqRel))
    }
}

fn heights_of(blocks: &[NomAccountBlock]) -> Vec<u64> {
    blocks.iter().map(|block| block.height).collect()
}

/// `AccountStore.MoreByHeight` ends with the last block that is asked for. A node would spend
/// seconds on each page of an account if it looked for more.
#[test]
fn test_account_blocks_take_no_more_reads_than_there_are_blocks() {
    let ctx = RpcContext::default();
    // 300 blocks, 5 of them pending.
    let confirmed = CountedAccount::with_blocks(&ctx, 1..=295);
    let pending = CountedAccount::with_blocks(&ctx, 1..=300);
    let read = |first, count| {
        let blocks = read_account_blocks(&ctx, &confirmed, &pending, first, count).unwrap();
        let reads = (confirmed.kv().reads(), pending.kv().reads());
        (heights_of(&blocks), reads)
    };

    // The newest page of 10, and one further back.
    let found = read(291, 10);
    assert_eq!(found, ((291..=300).collect(), ([1, 5, 0], [0, 0, 5])));
    let found = read(281, 10);
    assert_eq!(found, ((281..=290).collect(), ([1, 10, 0], [0, 0, 0])));
    // A long one is read in parts.
    let found = read(1, 200);
    assert_eq!(found, ((1..=200).collect(), ([4, 200, 0], [0, 0, 0])));
    // More than what is left.
    let found = read(290, 1024);
    assert_eq!(found, ((290..=300).collect(), ([1, 6, 0], [0, 0, 5])));
    let found = read(300, u64::MAX);
    assert_eq!(found, (vec![300], ([0, 0, 0], [0, 0, 1])));
    let found = read(301, 1024);
    assert_eq!(found, (vec![], ([0, 0, 0], [0, 0, 0])));
    let found = read(u64::MAX, u64::MAX);
    assert_eq!(found, (vec![], ([0, 0, 0], [0, 0, 0])));
    // No blocks at all, also where there are some.
    for first in [1, 295, 296, 300, 301, u64::MAX] {
        assert_eq!(read(first, 0), (vec![], ([0, 0, 0], [0, 0, 0])));
    }
}

/// The chain of a contract can have gaps of any size, and a newest block of any height.
#[test]
fn test_account_blocks_pass_over_a_gap_without_reading_it() {
    let ctx = RpcContext::default();
    let far = 1 << 40;
    let heights = [1, 2, far, far + 1, u64::MAX, far + 2];
    let confirmed = CountedAccount::with_blocks(&ctx, heights);
    let pending = CountedAccount::with_blocks(&ctx, heights.into_iter().chain([far + 3]));
    let read = |first, count| {
        let blocks = read_account_blocks(&ctx, &confirmed, &pending, first, count).unwrap();
        let reads = (confirmed.kv().reads(), pending.kv().reads());
        (heights_of(&blocks), reads)
    };
    let found = read(1, 3);
    assert_eq!(found, (vec![1, 2, far], ([1, 3, 0], [0, 0, 0])));
    let found = read(3, 10);
    let rest = vec![far, far + 1, far + 2, u64::MAX];
    assert_eq!(found, (rest, ([1, 4, 0], [0, 0, 0])));
    let found = read(far + 2, 2);
    assert_eq!(found, (vec![far + 2, far + 3], ([1, 1, 0], [0, 0, 1])));

    // There are fewer blocks than heights, and nothing is looked for behind the last one.
    let confirmed = CountedAccount::with_blocks(&ctx, [1, 5, far]);
    let blocks = read_account_blocks(&ctx, &confirmed, &confirmed, 1, 1024).unwrap();
    assert_eq!(heights_of(&blocks), [1, 5, far]);
    assert_eq!(confirmed.kv().reads(), [1, 3, 0]);
}

/// The bounds of a page are heights that it has, so none is above the greatest one. The answers for
/// confirmed blocks are those of go-zenon-v1 on an account with these.
#[test]
fn test_account_blocks_go_up_to_the_greatest_height_there_is() {
    const MAX: u64 = u64::MAX;
    let ctx = RpcContext::default();
    let read = |confirmed: &[u64], pending: &[u64], first, count| {
        let all = confirmed.iter().chain(pending).copied();
        let pending = CountedAccount::with_blocks(&ctx, all);
        let confirmed = CountedAccount::with_blocks(&ctx, confirmed.iter().copied());
        let blocks = read_account_blocks(&ctx, &confirmed, &pending, first, count).unwrap();
        heights_of(&blocks)
    };
    let page = |confirmed: &[u64], pending: &[u64], index, size| {
        let page = newest_page(MAX, index, size);
        let first = *page.start();
        read(confirmed, pending, first, page.count() as u64)
    };

    let far = [1, 2, MAX];
    for count in [1, 1024, MAX] {
        assert_eq!(read(&far, &[], MAX, count), [MAX]);
        assert_eq!(read(&far, &[], MAX - 1, count), [MAX]);
    }
    assert!(read(&far, &[], MAX, 0).is_empty());
    assert_eq!(read(&far, &[], 1, 1024), far);
    for (index, size) in [(0, 10), (0, 1), (1, 1), (1, 10)] {
        assert_eq!(page(&far, &[], index, size), [MAX]);
    }
    assert!(page(&far, &[], 0, 0).is_empty());

    let near: Vec<u64> = (MAX - 11..=MAX).collect();
    // The last page also has a later block for each height that has none.
    assert_eq!(page(&near, &[], 1, 10), near[..10]);
    // Some of them pending, or all, or none.
    for confirmed in [0, 1, 11, 12] {
        let (confirmed, pending) = near.split_at(confirmed);
        assert_eq!(read(confirmed, pending, MAX, 1024), [MAX]);
        assert_eq!(read(confirmed, pending, MAX - 1, 1), [MAX - 1]);
        assert_eq!(read(confirmed, pending, MAX - 1, 2), [MAX - 1, MAX]);
        assert_eq!(read(confirmed, pending, MAX - 1, 1024), [MAX - 1, MAX]);
        assert!(read(confirmed, pending, MAX, 0).is_empty());
        assert_eq!(page(confirmed, pending, 0, 10), near[2..]);
        assert_eq!(page(confirmed, pending, 1, 1), [MAX - 1]);
    }
}

/// Nobody waits for the blocks of a call that has ended, so no more of them are read.
#[test]
fn test_account_blocks_are_no_longer_read_when_the_call_ends() {
    let read = |ends_with: usize, ends_with_block: Option<u64>| {
        let ctx = RpcContext::default();
        if ends_with == 0 {
            ctx.cancel.cancel();
        }
        let mut confirmed = CountedAccount::with_blocks(&ctx, 1..=600);
        confirmed.kv_mut().ends_with = ends_with;
        let mut pending = CountedAccount::with_blocks(&ctx, 1..=700);
        pending.kv_mut().ends_with_block = ends_with_block;
        let found = read_account_blocks(&ctx, &confirmed, &pending, 1, 1024);
        let reads = (confirmed.kv().reads(), pending.kv().reads());
        (found.map_err(|err| err.message().to_owned()), reads)
    };
    let ended = || Err("context canceled".to_owned());
    assert_eq!(read(0, None), (ended(), ([0, 0, 0], [0, 0, 0])));
    assert_eq!(read(1, None), (ended(), ([1, 64, 0], [0, 0, 0])));
    assert_eq!(read(3, None), (ended(), ([3, 192, 0], [0, 0, 0])));
    let all_confirmed = [10, 600, 0];
    assert_eq!(read(10, None), (ended(), (all_confirmed, [0, 0, 0])));
    assert_eq!(read(11, Some(601)), (ended(), (all_confirmed, [0, 0, 1])));
    assert_eq!(read(11, Some(650)), (ended(), (all_confirmed, [0, 0, 50])));
    let (found, reads) = read(11, None);
    assert_eq!(heights_of(&found.unwrap()), (1..=700).collect::<Vec<_>>());
    assert_eq!(reads, (all_confirmed, [0, 0, 100]));
}

#[test]
fn test_check_token_id_valid_unknown_returns_data_non_existent() {
    let mock = MockZenonImpl::new();
    let chain = mock.chain();
    let store = chain.get_frontier_momentum_store().unwrap();
    let check = |zts| crate::rpc::api::check_token_id_valid(&chain, &store, zts);

    // Known token (ZNN) and zero token succeed.
    assert!(check(Some(ZNN_TOKEN_STANDARD)).is_ok());
    assert!(check(Some(ZenonTokenStandard::ZERO)).is_ok());
    assert!(check(None).is_ok());

    // Unknown token standard propagates `data non existent` matching Go `rpc/api/utils.go:72-74`.
    let unknown = ZenonTokenStandard::from_bytes(&[0xab; 10]).unwrap();
    let err = check(Some(unknown)).unwrap_err();
    assert!(
        err.message().contains("data non existent"),
        "expected 'data non existent', got {:?}",
        err.message()
    );
    mock.stop_panic();
}
