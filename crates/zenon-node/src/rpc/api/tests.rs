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
use zenon_chain::{Chain, ChainError};
use zenon_common::math::WireInt;
use zenon_common::storage::MemKv;
use zenon_common::sync::Mutex;
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard, ZNN_TOKEN_STANDARD,
};
use zenon_genesis::mock as g;
use zenon_nom::{
    AccountBlock as NomAccountBlock, DetailedMomentum as NomDetailedMomentum,
    Momentum as NomMomentum, MomentumHeader, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
    MAX_AMOUNT_DIGITS,
};
use zenon_p2p::RemoteAddr;

use crate::rpc::api::errors::{
    err_detailed_momentum_too_large, err_page_index_param_too_big, err_page_size_param_too_big,
};
use crate::rpc::api::ledger::{
    LedgerApi, ReceivedLookup, UNRECEIVED_MAX_PAGE_SIZE, UNRECEIVED_MAX_SCAN, UNRECEIVED_QUERY_SIZE,
};
use crate::rpc::api::ledger_types::{
    detailed_momentums_by_height, ledger_account_blocks_to_rpc, ledger_momentum_to_rpc,
    AccountBlock, AccountBlockList, BalanceInfo, DetailedMomentum, DetailedMomentumList,
    LedgerReads, MomentumList, DETAILED_MOMENTUMS_ENVELOPE_BYTES,
};
use crate::rpc::api::oversized::OversizedMomentums;
use crate::rpc::api::stats::{remote_host, NetworkInfoResponse, Peer};
use crate::rpc::api::utils::FrontierStore;
use crate::rpc::api::utils::{get_range, RPC_MAX_COUNT_SIZE};
use crate::rpc::server::{Args, RpcContext, ServiceRegistry};
use crate::zenon::mock::{
    new_mock_zenon, new_mock_zenon_with_custom_epoch_duration, MockZenon, MockZenonImpl,
    SKIP_VM_CHANGES,
};
use crate::zenon::Zenon;

// ---------------------------------------------------------------------------
// 1. utils_test.go (1 test) & stats_test.go (1 test + NetworkInfoResponse "self")
// ---------------------------------------------------------------------------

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
            &["amount", "index 0"],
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
            &["amount", "depth 1", "index 0"],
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
    bulk: usize,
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
    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<NomMomentum>, ChainError> {
        self.counts.lock().bulk += 1;
        LedgerReads::get_momentums_by_height(&self.inner, height, higher, count)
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
            assert_eq!(c.bulk, 0);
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
    assert_eq!(counts.lock().bulk, 0);
    mock.stop_panic();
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
    fn get_momentums_by_height(
        &self,
        _: u64,
        _: bool,
        _: u64,
    ) -> Result<Vec<NomMomentum>, ChainError> {
        unreachable!("momentums are read one at a time")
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
                    .call_method(RpcContext::default(), &method, Args::from_values(args))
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

// ---------------------------------------------------------------------------
// 5. ledger_unreceived_test.go (6 tests)
// ---------------------------------------------------------------------------

struct UnreceivedFixture {
    mock: Arc<MockZenonImpl>,
    api: LedgerApi,
    pending: Vec<Hash>,
    received: HashSet<Hash>,
    recipient: Address,
    account_lookups: Arc<AtomicUsize>,
    next_advances: Arc<AtomicUsize>,
    block_reads: Arc<AtomicUsize>,
    momentum_pins: Arc<AtomicUsize>,
    account_pins: Arc<AtomicUsize>,
    tombstones: Arc<Mutex<HashSet<Hash>>>,
    blocks: Arc<BTreeMap<Hash, NomAccountBlock>>,
}

/// Momentum reads serving the recipient's mailbox from `pending` (skipping `tombstones`,
/// counting every advance) and its send blocks from `blocks` (counting reads); everything else
/// is read from the real frontier store (Go `unreceivedMomentumStore` + `unreceivedMailbox`).
struct UnreceivedReads {
    inner: FrontierStore,
    recipient: Address,
    pending: Vec<Hash>,
    tombstones: Arc<Mutex<HashSet<Hash>>>,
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
    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<NomMomentum>, ChainError> {
        LedgerReads::get_momentums_by_height(&self.inner, height, higher, count)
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
        let tombs = self.tombstones.lock().clone();
        for &h in &self.pending {
            self.next_advances.fetch_add(1, Ordering::AcqRel);
            if tombs.contains(&h) {
                continue;
            }
            if !f(h)? {
                break;
            }
        }
        Ok(())
    }
}

/// Recipient account answering `is_received` from a fixed set, counting lookups (Go
/// `unreceivedAccount`); everything else lives in an empty in-memory account store.
struct UnreceivedAccount {
    _inner: AccountStore<MemKv>,
    received: HashSet<Hash>,
    lookups: Arc<AtomicUsize>,
}

impl ReceivedLookup for UnreceivedAccount {
    fn is_received(&self, h: Hash) -> Result<bool, ChainError> {
        self.lookups.fetch_add(1, Ordering::AcqRel);
        Ok(self.received.contains(&h))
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
            account_lookups: Arc::new(AtomicUsize::new(0)),
            next_advances: Arc::new(AtomicUsize::new(0)),
            block_reads: Arc::new(AtomicUsize::new(0)),
            momentum_pins: Arc::new(AtomicUsize::new(0)),
            account_pins: Arc::new(AtomicUsize::new(0)),
            tombstones: Arc::new(Mutex::new(HashSet::new())),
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
                self.account_pins.fetch_add(1, Ordering::AcqRel);
                UnreceivedAccount {
                    _inner: AccountStore::new(self.recipient, MemKv::default()),
                    received: self.received.clone(),
                    lookups: Arc::clone(&self.account_lookups),
                }
            },
            || {
                self.momentum_pins.fetch_add(1, Ordering::AcqRel);
                Ok(UnreceivedReads {
                    inner: chain.get_frontier_momentum_store().expect("frontier store"),
                    recipient: self.recipient,
                    pending: self.pending.clone(),
                    tombstones: Arc::clone(&self.tombstones),
                    next_advances: Arc::clone(&self.next_advances),
                    blocks: Arc::clone(&self.blocks),
                    block_reads: Arc::clone(&self.block_reads),
                })
            },
        )
    }

    fn reset_counters(&self) {
        self.account_lookups.store(0, Ordering::Release);
        self.next_advances.store(0, Ordering::Release);
        self.block_reads.store(0, Ordering::Release);
        self.momentum_pins.store(0, Ordering::Release);
        self.account_pins.store(0, Ordering::Release);
    }

    fn unreceived(&self, slice: &[Hash]) -> Vec<Hash> {
        slice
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
            if !res.more && ((page_index as u64 + 1) * page_size as u64) >= res.count as u64 {
                return (all, res);
            }
            assert_eq!(res.list.len(), page_size as usize);
            assert!((page_index as usize) <= self.pending.len());
        }
        unreachable!()
    }
}

#[test]
fn test_get_unreceived_blocks_by_address_pages_past_first_500() {
    let f = UnreceivedFixture::new(1200, |pos| pos % 5 == 2);
    let want = f.unreceived(&f.pending);
    assert_eq!(want.len(), 960);

    for page_size in [50u32, 37, 1] {
        let (got, last) = f.walk(page_size);
        assert_eq!(got, want);
        assert_eq!(last.count, want.len());
        assert!(!last.more);
    }

    let first = f.get(0, 50);
    let want_first_count = f
        .unreceived(&f.pending[..UNRECEIVED_QUERY_SIZE as usize])
        .len();
    assert_eq!(first.count, want_first_count);
    assert!(first.more);
    assert_eq!(
        first.list.iter().map(|b| b.block.hash).collect::<Vec<_>>(),
        want[..50]
    );
    assert_eq!(
        f.account_lookups.load(Ordering::Acquire),
        UNRECEIVED_QUERY_SIZE as usize
    );

    let deep = f.get(15, 50);
    assert_eq!(
        deep.list.iter().map(|b| b.block.hash).collect::<Vec<_>>(),
        want[750..800]
    );
    assert!(deep.more);
    assert_eq!(deep.count, 800);
    assert_eq!(f.account_lookups.load(Ordering::Acquire), 1000);
    f.mock.stop_panic();
}

#[test]
fn test_get_unreceived_blocks_by_address_widens_past_received_entries() {
    let f = UnreceivedFixture::new(2000, |pos| (450..600).contains(&pos));
    let want = f.unreceived(&f.pending);

    let page = f.get(9, 50);
    assert_eq!(
        page.list.iter().map(|b| b.block.hash).collect::<Vec<_>>(),
        want[450..500]
    );
    assert!(page.more);
    assert_eq!(page.count, 500);
    assert_eq!(f.account_lookups.load(Ordering::Acquire), 650);

    let (got, last) = f.walk(50);
    assert_eq!(got, want);
    assert_eq!(last.count, want.len());
    assert!(!last.more);
    f.mock.stop_panic();
}

#[test]
fn test_get_unreceived_blocks_by_address_small_mailbox_unchanged() {
    let f = UnreceivedFixture::new(30, |pos| pos % 6 == 0);
    let want = f.unreceived(&f.pending);

    let page = f.get(2, 10);
    assert_eq!(
        page.list.iter().map(|b| b.block.hash).collect::<Vec<_>>(),
        want[20..25]
    );
    assert_eq!(page.count, 25);
    assert!(!page.more);

    let past = f.get(3, 10);
    assert!(past.list.is_empty());
    assert_eq!(past.count, 25);
    assert!(!past.more);

    let twelfth = f.get(12, 2);
    assert_eq!(
        twelfth
            .list
            .iter()
            .map(|b| b.block.hash)
            .collect::<Vec<_>>(),
        want[24..25]
    );

    let err = f.query(0, UNRECEIVED_MAX_PAGE_SIZE + 1).unwrap_err();
    assert_eq!(err.message(), err_page_size_param_too_big().message());
    f.mock.stop_panic();

    let full = UnreceivedFixture::new(UNRECEIVED_QUERY_SIZE as usize, |_| false);
    let res = full.get(0, 50);
    assert_eq!(res.count, UNRECEIVED_QUERY_SIZE as usize);
    assert!(res.more);
    let after = full.get(10, 50);
    assert!(after.list.is_empty());
    assert_eq!(after.count, UNRECEIVED_QUERY_SIZE as usize);
    assert!(!after.more);
    full.mock.stop_panic();
}

#[test]
fn test_get_unreceived_blocks_by_address_stops_before_trailing_tombstones() {
    let f = UnreceivedFixture::new(2000, |_| false);
    for &h in &f.pending[UNRECEIVED_QUERY_SIZE as usize..] {
        f.tombstones.lock().insert(h);
    }
    let res = f.get(0, 50);
    assert_eq!(
        res.list.iter().map(|b| b.block.hash).collect::<Vec<_>>(),
        f.pending[..50]
    );
    assert_eq!(res.count, UNRECEIVED_QUERY_SIZE as usize);
    assert!(res.more);
    assert_eq!(
        f.next_advances.load(Ordering::Acquire),
        UNRECEIVED_QUERY_SIZE as usize
    );
    f.mock.stop_panic();
}

#[test]
fn test_get_unreceived_blocks_by_address_scan_bound() {
    let f = UnreceivedFixture::new(UNRECEIVED_MAX_SCAN as usize + 200, |pos| pos % 100 == 0);
    let want = f.unreceived(&f.pending[..UNRECEIVED_MAX_SCAN as usize]);
    assert_eq!(want.len(), 9900);

    let last = f.get(197, 50);
    assert_eq!(
        last.list.iter().map(|b| b.block.hash).collect::<Vec<_>>(),
        want[9850..9900]
    );
    assert_eq!(last.count, 9900);
    assert!(last.more);
    assert_eq!(
        f.account_lookups.load(Ordering::Acquire),
        UNRECEIVED_MAX_SCAN as usize
    );

    f.reset_counters();
    let err = f.query(198, 50).unwrap_err();
    assert_eq!(err.message(), err_page_index_param_too_big().message());
    assert!(f.account_lookups.load(Ordering::Acquire) <= UNRECEIVED_MAX_SCAN as usize);
    assert_eq!(f.block_reads.load(Ordering::Acquire), 0);

    // Page whose offset alone is past the bound is rejected before touching any store.
    f.reset_counters();
    let err = f.query((UNRECEIVED_MAX_SCAN / 50) as u32, 50).unwrap_err();
    assert_eq!(err.message(), err_page_index_param_too_big().message());
    assert_eq!(f.momentum_pins.load(Ordering::Acquire), 0);
    assert_eq!(f.account_pins.load(Ordering::Acquire), 0);

    let err = f.query(u32::MAX, UNRECEIVED_MAX_PAGE_SIZE).unwrap_err();
    assert_eq!(err.message(), err_page_index_param_too_big().message());
    f.mock.stop_panic();
}

#[test]
fn test_get_unreceived_blocks_by_address_exactly_at_scan_bound() {
    let f = UnreceivedFixture::new(UNRECEIVED_MAX_SCAN as usize, |_| false);
    let last = f.get((UNRECEIVED_MAX_SCAN / 50 - 1) as u32, 50);
    assert_eq!(
        last.list.iter().map(|b| b.block.hash).collect::<Vec<_>>(),
        f.pending[UNRECEIVED_MAX_SCAN as usize - 50..]
    );
    assert_eq!(last.count, UNRECEIVED_MAX_SCAN as usize);
    assert!(last.more);

    let err = f.query((UNRECEIVED_MAX_SCAN / 50) as u32, 50).unwrap_err();
    assert_eq!(err.message(), err_page_index_param_too_big().message());
    f.mock.stop_panic();
}

#[test]
fn test_check_token_id_valid_unknown_returns_data_non_existent() {
    let mock = MockZenonImpl::new();
    let chain = mock.chain();

    // Known token (ZNN) and zero token succeed.
    assert!(crate::rpc::api::check_token_id_valid(&chain, Some(ZNN_TOKEN_STANDARD)).is_ok());
    assert!(crate::rpc::api::check_token_id_valid(&chain, Some(ZenonTokenStandard::ZERO)).is_ok());
    assert!(crate::rpc::api::check_token_id_valid(&chain, None).is_ok());

    // Unknown token standard propagates `data non existent` matching Go `rpc/api/utils.go:72-74`.
    let unknown = ZenonTokenStandard::from_bytes(&[0xab; 10]).unwrap();
    let err = crate::rpc::api::check_token_id_valid(&chain, Some(unknown)).unwrap_err();
    assert!(
        err.message().contains("data non existent"),
        "expected 'data non existent', got {:?}",
        err.message()
    );
    mock.stop_panic();
}
