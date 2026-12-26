//! Comprehensive tests for `rpc::api`, `rpc::api::subscribe`, `rpc::api::embedded`, and `rpc::apis`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use zenon_abi::abi::GoString;
use zenon_abi::constants::PILLAR_NAME_LENGTH_MAX;
use zenon_abi::definition::WrapTokenRequest as DefWrapTokenRequest;
use zenon_common::math::{WireInt, I512};
use zenon_common::types::{Address, Hash, ZNN_TOKEN_STANDARD};
use zenon_nom::{
    AccountBlock as NomAccountBlock, DetailedMomentum as NomDetailedMomentum,
    Momentum as NomMomentum, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_USER_SEND, MAX_AMOUNT_DIGITS,
};
use zenon_p2p::RemoteAddr;

use crate::rpc::api::embedded::{
    check_pillar_name, countdown_from, select_unsigned_wrap_requests, AcceleratorApi, BridgeApi,
    FusionEntry, FusionEntryList, GetRequiredParam, HtlcApi, LiquidityApi, LiquidityStakeList,
    PillarApi, PillarInfo, PillarStats, PlasmaApi, PlasmaInfo, Project, PtlcApi,
    RewardHistoryEntry, SentinelApi, SporkApi, StakeApi, StakeEntry, StakeList, SwapApi,
    SwapAssetEntry, TokenApi,
};
use crate::rpc::api::errors::{
    err_count_param_too_big, err_embedded_address_not_allowed, err_height_param_is_zero,
    err_name_param_too_long, err_page_index_param_too_big, err_page_size_param_too_big,
};
use crate::rpc::api::ledger::LedgerApi;
use crate::rpc::api::ledger_types::{
    AccountBlock, AccountBlockList, BalanceInfo, DetailedMomentumList, Token,
};
use crate::rpc::api::stats::{remote_host, StatsApi};
use crate::rpc::api::subscribe::{
    account_block_events, AccountBlock as SubAccountBlock, Momentum as SubMomentum,
    SubscribeServer, ERR_SUBSCRIBE_SERVER_STOPPED, ERR_SUBSCRIPTION_LIMIT_REACHED,
};
use crate::rpc::api::utils::{get_range, RPC_MAX_COUNT_SIZE, RPC_MAX_PAGE_SIZE};
use crate::rpc::apis::get_apis;
use crate::rpc::server::decode::FromArg;
use crate::rpc::server::{dial_in_proc, Server};
use crate::zenon::mock::{new_mock_zenon, MockZenon};
use crate::zenon::Zenon;

#[test]
fn test_get_range_overflow_and_clamping() {
    assert_eq!(get_range(0, 10, 25), (0, 10));
    assert_eq!(get_range(2, 10, 25), (20, 25));
    assert_eq!(get_range(3, 10, 25), (25, 25));
    assert_eq!(get_range(0, 0, 25), (0, 0));
    // u32 multiplication overflow must NOT wrap into a valid page
    assert_eq!(get_range(u32::MAX, 2, 100), (100, 100));
    assert_eq!(get_range(0x8000_0001, 2, 100), (100, 100));
}

#[test]
fn test_ledger_types_json_wire_parity() {
    // AccountBlock empty data serializes as "" and amount as base-10 string
    let mut ab = AccountBlock::default();
    ab.block.amount = WireInt::from(123_456_789_012_345_678_u64);
    let encoded = serde_json::to_value(&ab).unwrap();
    assert_eq!(encoded["data"], json!(""));
    assert_eq!(encoded["amount"], json!("123456789012345678"));
    let decoded: AccountBlock = serde_json::from_value(encoded).unwrap();
    assert_eq!(
        decoded.block.amount,
        WireInt::from(123_456_789_012_345_678_u64)
    );

    // Oversized amount (> MAX_AMOUNT_DIGITS) rejected before BigInt parse
    let huge = "9".repeat(MAX_AMOUNT_DIGITS + 1);
    let bad_ab = json!({
        "amount": huge,
        "descendantBlocks": []
    });
    assert!(serde_json::from_value::<AccountBlock>(bad_ab).is_err());

    // Oversized token supply inside pairedAccountBlock names paired depth
    let bad_paired = json!({
        "amount": "0",
        "descendantBlocks": [],
        "pairedAccountBlock": {
            "amount": "0",
            "descendantBlocks": [],
            "token": {
                "name": "T",
                "symbol": "T",
                "domain": "t.io",
                "totalSupply": huge,
                "maxSupply": "10",
                "decimals": 8,
                "owner": Address::ZERO,
                "tokenStandard": ZNN_TOKEN_STANDARD,
                "isBurnable": false,
                "isMintable": false,
                "isUtility": true
            }
        }
    });
    let err = serde_json::from_value::<AccountBlock>(bad_paired).unwrap_err();
    assert!(
        err.to_string().contains("paired block at depth 1"),
        "unexpected error: {err}"
    );

    // AccountBlockList skips null elements
    let list_json = json!({
        "list": [null, {"amount": "42", "descendantBlocks": []}],
        "count": 1,
        "more": false
    });
    let list: AccountBlockList = serde_json::from_value(list_json).unwrap();
    assert_eq!(list.list.len(), 1);
    assert_eq!(list.list[0].block.amount, WireInt::from(42_i64));

    // DetailedMomentumList omits "more" when false, includes when true
    let dm_false = DetailedMomentumList {
        list: Vec::new(),
        count: 5,
        more: false,
    };
    let v_false = serde_json::to_value(&dm_false).unwrap();
    assert!(v_false.get("more").is_none());

    let dm_true = DetailedMomentumList {
        list: Vec::new(),
        count: 5,
        more: true,
    };
    let v_true = serde_json::to_value(&dm_true).unwrap();
    assert_eq!(v_true["more"], json!(true));

    // Token & BalanceInfo stringified BigInt round-trip
    let tok = Token {
        token_name: "Zenon".into(),
        token_symbol: "ZNN".into(),
        token_domain: "zenon.network".into(),
        total_supply: WireInt::from(1_000_000_000_u64),
        decimals: 8,
        owner: Address::ZERO,
        zenon_token_standard: ZNN_TOKEN_STANDARD,
        max_supply: WireInt::from(9_000_000_000_u64),
        is_burnable: true,
        is_mintable: true,
        is_utility: true,
    };
    let bal = BalanceInfo {
        token_info: Some(tok),
        balance: WireInt::from(500_000_000_u64),
    };
    let bal_json = serde_json::to_value(&bal).unwrap();
    assert_eq!(bal_json["balance"], json!("500000000"));
    assert_eq!(bal_json["token"]["totalSupply"], json!("1000000000"));
    let bal_rt: BalanceInfo = serde_json::from_value(bal_json).unwrap();
    assert_eq!(bal_rt, bal);
}

#[test]
fn test_embedded_wire_types_stringified_bigints_and_helpers() {
    // countdown_from handles start > height and u64 saturation cleanly
    assert_eq!(countdown_from(100, 10, 105), 5);
    assert_eq!(countdown_from(100, 10, 110), 0);
    assert_eq!(countdown_from(100, 10, 200), 0);
    assert_eq!(countdown_from(120, 10, 100), 30);
    assert_eq!(countdown_from(u64::MAX, 10, 0), u64::MAX);

    // select_unsigned_wrap_requests orders oldest-first (reversing storage newest-first)
    let make_wrap = |height: u64, sig: &str| DefWrapTokenRequest {
        network_class: 2,
        chain_id: 1,
        id: Hash::new(&height.to_be_bytes()),
        to_address: GoString::from("0xabc"),
        token_standard: ZNN_TOKEN_STANDARD,
        token_address: GoString::from("0x111"),
        amount: I512::from(100_i64),
        fee: I512::from(1_i64),
        signature: GoString::from(sig),
        creation_momentum_height: height,
    };
    let storage_order = vec![
        make_wrap(30, ""),
        make_wrap(20, "signed"),
        make_wrap(10, ""),
        make_wrap(5, ""),
    ];
    let (page, count) = select_unsigned_wrap_requests(&storage_order, 0, 2);
    assert_eq!(count, 3);
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].creation_momentum_height, 5);
    assert_eq!(page[1].creation_momentum_height, 10);

    // Pillar name length check
    assert!(check_pillar_name(&"a".repeat(PILLAR_NAME_LENGTH_MAX)).is_ok());
    assert_eq!(
        check_pillar_name(&"a".repeat(PILLAR_NAME_LENGTH_MAX + 1))
            .unwrap_err()
            .message(),
        err_name_param_too_long().message()
    );

    // Stringified BigInt JSON round-trips across embedded structs
    let rh = RewardHistoryEntry {
        epoch: 7,
        znn: WireInt::from(1000_i64),
        qsr: WireInt::from(2000_i64),
    };
    let v = serde_json::to_value(&rh).unwrap();
    assert_eq!(v["znnAmount"], json!("1000"));
    assert_eq!(v["qsrAmount"], json!("2000"));
    assert_eq!(serde_json::from_value::<RewardHistoryEntry>(v).unwrap(), rh);

    let pi = PillarInfo {
        name: "Alpha".into(),
        rank: 0,
        pillar_type: 2,
        stake_address: Address::ZERO,
        block_producing_address: Address::ZERO,
        reward_withdraw_address: Address::ZERO,
        can_be_revoked: false,
        revoke_cooldown: 100,
        revoke_time: 0,
        give_momentum_reward_percentage: 50,
        give_delegate_reward_percentage: 50,
        current_stats: PillarStats {
            produced_momentums: 10,
            expected_momentums: 10,
        },
        weight: WireInt::from(999_999_i64),
    };
    let v = serde_json::to_value(&pi).unwrap();
    assert_eq!(v["weight"], json!("999999"));
    assert_eq!(serde_json::from_value::<PillarInfo>(v).unwrap(), pi);

    let plasma = PlasmaInfo {
        current_plasma: 21000,
        max_plasma: 42000,
        qsr_amount: WireInt::from(10_000_000_000_u64),
    };
    let v = serde_json::to_value(&plasma).unwrap();
    assert_eq!(v["qsrAmount"], json!("10000000000"));
    assert_eq!(serde_json::from_value::<PlasmaInfo>(v).unwrap(), plasma);

    let fl = FusionEntryList {
        qsr_amount: WireInt::from(100_i64),
        count: 1,
        fusions: vec![FusionEntry {
            qsr_amount: WireInt::from(100_i64),
            beneficiary: Address::ZERO,
            expiration_height: 50,
            id: Hash::ZERO,
            is_revocable: true,
        }],
    };
    let v = serde_json::to_value(&fl).unwrap();
    assert_eq!(v["qsrAmount"], json!("100"));
    assert_eq!(v["list"][0]["qsrAmount"], json!("100"));
    assert_eq!(serde_json::from_value::<FusionEntryList>(v).unwrap(), fl);

    let sl = StakeList {
        total_amount: WireInt::from(500_i64),
        total_weighted_amount: WireInt::from(600_i64),
        count: 1,
        entries: vec![StakeEntry {
            amount: WireInt::from(500_i64),
            weighted_amount: WireInt::from(600_i64),
            start_timestamp: 10,
            expiration_timestamp: 20,
            address: Address::ZERO,
            id: Hash::ZERO,
        }],
    };
    let v = serde_json::to_value(&sl).unwrap();
    assert_eq!(v["totalAmount"], json!("500"));
    assert_eq!(v["list"][0]["weightedAmount"], json!("600"));
    assert_eq!(serde_json::from_value::<StakeList>(v).unwrap(), sl);

    let swap = SwapAssetEntry {
        key_id_hash: "aa".repeat(32),
        znn: WireInt::from(11_i64),
        qsr: WireInt::from(22_i64),
    };
    let v = serde_json::to_value(&swap).unwrap();
    assert_eq!(v["znn"], json!("11"));
    assert_eq!(serde_json::from_value::<SwapAssetEntry>(v).unwrap(), swap);

    let liq = LiquidityStakeList {
        total_amount: WireInt::from(33_i64),
        total_weighted_amount: WireInt::from(44_i64),
        count: 0,
        entries: Vec::new(),
    };
    let v = serde_json::to_value(&liq).unwrap();
    assert_eq!(v["totalWeightedAmount"], json!("44"));
    assert_eq!(
        serde_json::from_value::<LiquidityStakeList>(v).unwrap(),
        liq
    );

    // GetRequiredParam accepts null and base64 data
    let raw = json!({
        "address": Address::ZERO,
        "blockType": BLOCK_TYPE_USER_SEND,
        "data": null
    });
    let gp = GetRequiredParam::from_arg(raw.to_string().as_bytes())
        .unwrap()
        .unwrap();
    assert!(gp.data.is_empty());

    // Project JSON round-trip
    let proj: Project = serde_json::from_value(json!({
        "id": Hash::ZERO,
        "owner": Address::ZERO,
        "name": "P",
        "description": "D",
        "url": "https://example.com",
        "znnFundsNeeded": "100",
        "qsrFundsNeeded": "200",
        "creationTimestamp": 1,
        "lastUpdateTimestamp": 2,
        "status": 0,
        "phaseIds": [],
        "phases": []
    }))
    .unwrap();
    assert_eq!(proj.znn_funds_needed, WireInt::from(100_i64));
    assert_eq!(proj.qsr_funds_needed, WireInt::from(200_i64));
}

#[test]
fn test_stats_remote_host_legacy_and_libp2p() {
    let tcp = RemoteAddr::Custom {
        network: "tcp".to_owned(),
        addr: "192.0.2.10:35995".to_owned(),
    };
    assert_eq!(remote_host(&tcp), "192.0.2.10");

    let lp = RemoteAddr::Custom {
        network: "libp2p".to_owned(),
        addr: "/ip4/1.2.3.4/tcp/35995/p2p/12D3KooWTest".to_owned(),
    };
    assert_eq!(remote_host(&lp), "1.2.3.4");

    let lp_dns = RemoteAddr::Custom {
        network: "libp2p".to_owned(),
        addr: "/dns4/seed.zenon.network/tcp/35995".to_owned(),
    };
    assert_eq!(remote_host(&lp_dns), "seed.zenon.network");
}

#[test]
fn test_subscribe_account_block_events_flattening() {
    let child_listed = NomAccountBlock {
        hash: Hash::new(b"child-listed"),
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        ..Default::default()
    };

    let child_unlisted = NomAccountBlock {
        hash: Hash::new(b"child-unlisted"),
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        ..Default::default()
    };

    let parent = NomAccountBlock {
        hash: Hash::new(b"parent"),
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        descendant_blocks: zenon_nom::DescendantBlocks(vec![
            child_unlisted.clone(),
            child_listed.clone(),
        ]),
        ..Default::default()
    };

    // parent + child_listed are top-level; child_unlisted is expanded after parent without duplicating child_listed
    let events = account_block_events(&[parent.clone(), child_listed.clone()]);
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].hash, parent.hash);
    assert_eq!(events[1].hash, child_unlisted.hash);
    assert_eq!(events[2].hash, child_listed.hash);
}

#[tokio::test]
async fn test_subscribe_server_end_to_end_and_limits() {
    let mock = new_mock_zenon();
    let chain = mock.chain();

    // Per-instance SubscribeServer (zero global singleton!)
    let sub_srv = SubscribeServer::new(Arc::clone(&chain));
    sub_srv.set_max_subscriptions(2);
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let rpc_srv = Server::new();
    rpc_srv
        .register_name("ledger", sub_srv.api().as_ref())
        .unwrap();
    let client = dial_in_proc(Arc::clone(&rpc_srv));

    let addr_a = Address::from_bytes(&[
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19,
    ])
    .unwrap();
    let addr_b = Address::from_bytes(&[
        0, 9, 8, 7, 6, 5, 4, 3, 2, 1, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19,
    ])
    .unwrap();

    let mut m_sub = client
        .subscribe::<Vec<SubMomentum>>("ledger", vec![json!("momentums")], 4)
        .await
        .unwrap();
    let mut unrecv_sub = client
        .subscribe::<Vec<SubAccountBlock>>(
            "ledger",
            vec![json!("unreceivedAccountBlocksByAddress"), json!(addr_b)],
            4,
        )
        .await
        .unwrap();

    // Global limit = 2: third subscription fails with ERR_SUBSCRIPTION_LIMIT_REACHED
    let err = client
        .subscribe::<Vec<SubAccountBlock>>("ledger", vec![json!("allAccountBlocks")], 4)
        .await
        .err()
        .expect("expected global subscription limit error");
    assert_eq!(err.message(), ERR_SUBSCRIPTION_LIMIT_REACHED);

    // Wait briefly for worker to install both subscriptions
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Emit a momentum containing a send block from addr_a -> addr_b
    let send = NomAccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        hash: Hash::new(b"send-1"),
        height: 1,
        address: addr_a,
        to_address: addr_b,
        ..Default::default()
    };

    let momentum = NomMomentum {
        height: 42,
        hash: Hash::new(b"momentum-42"),
        ..Default::default()
    };

    let detailed = NomDetailedMomentum {
        momentum: momentum.clone(),
        account_blocks: vec![send.clone()],
    };
    zenon_chain::MomentumEventListener::insert_momentum(sub_srv.as_ref(), &detailed);

    let got_m = tokio::time::timeout(Duration::from_secs(2), m_sub.recv())
        .await
        .expect("momentum sub timeout")
        .unwrap();
    assert_eq!(got_m.len(), 1);
    assert_eq!(got_m[0].height, 42);
    assert_eq!(got_m[0].hash, momentum.hash);

    let got_ab = tokio::time::timeout(Duration::from_secs(2), unrecv_sub.recv())
        .await
        .expect("account block sub timeout")
        .unwrap();
    assert_eq!(got_ab.len(), 1);
    assert_eq!(got_ab[0].hash, send.hash);
    assert_eq!(got_ab[0].to_address, addr_b);

    // Unsubscribe frees global slot
    unrecv_sub.unsubscribe().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let all_sub = client
        .subscribe::<Vec<SubAccountBlock>>("ledger", vec![json!("allAccountBlocks")], 4)
        .await
        .unwrap();
    all_sub.unsubscribe().await;
    m_sub.unsubscribe().await;

    // Stopping SubscribeServer rejects new subscriptions cleanly
    sub_srv.stop().await.unwrap();
    let stopped_err = client
        .subscribe::<Vec<SubMomentum>>("ledger", vec![json!("momentums")], 4)
        .await
        .err()
        .expect("stopped subscribe server must reject");
    assert_eq!(stopped_err.message(), ERR_SUBSCRIBE_SERVER_STOPPED);

    client.close().await;
    rpc_srv.stop();
    mock.stop_panic();
}

/// A 200-call `stats.osInfo` batch is served from the cached host facts and at most one
/// `memoryFree` sample per started 1 s TTL window (no per-call subprocess or file read), and
/// every answer is populated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_stats_os_info_batch_shares_cached_samples() {
    use crate::os_info::{go_os, MEMORY_FREE};
    use crate::rpc::server::RpcContext;
    use zenon_common::cancel::CancellationToken;

    let mock = new_mock_zenon();
    let z: Arc<dyn Zenon> = mock.clone();
    let srv = Server::new();
    for api in get_apis(&z, None, &["stats"]) {
        srv.register_name(&api.namespace, api.service.as_ref())
            .unwrap();
    }
    let batch: Vec<Value> = (0..200)
        .map(|i| json!({"jsonrpc": "2.0", "id": i, "method": "stats.osInfo", "params": []}))
        .collect();
    let body = serde_json::to_vec(&batch).unwrap();

    let before = MEMORY_FREE.refreshes();
    let started = std::time::Instant::now();
    let reply = srv
        .serve_single_request_bytes(RpcContext::new(CancellationToken::new()), &body)
        .await
        .expect("batch reply");
    let elapsed = started.elapsed();
    let refreshes = MEMORY_FREE.refreshes() - before;

    let answers: Vec<Value> = serde_json::from_slice(&reply).unwrap();
    assert_eq!(answers.len(), 200);
    for a in &answers {
        assert!(a["error"].is_null(), "{a}");
        let r = &a["result"];
        assert_eq!(r["os"], go_os());
        assert!(r["numCPU"].as_u64().unwrap() >= 1, "{r}");
        assert!(r["numGoroutine"].as_u64().unwrap() >= 1, "{r}");
        if matches!(go_os(), "linux" | "darwin") {
            assert!(r["memoryTotal"].as_u64().unwrap() > 0, "{r}");
            assert!(r["memoryFree"].as_u64().unwrap() > 0, "{r}");
            assert!(!r["kernelVersion"].as_str().unwrap().is_empty(), "{r}");
        }
    }
    // One sample per started TTL window that the batch overlapped (shared with any concurrent
    // test), never one per call.
    assert!(
        refreshes as u64 <= elapsed.as_secs() + 2,
        "{refreshes} memoryFree samples for 200 calls in {elapsed:?}"
    );
    mock.stop_panic();
}

#[tokio::test]
async fn test_mock_zenon_all_rpc_namespaces_and_validation_errors() {
    let mock = new_mock_zenon();
    let z: Arc<dyn Zenon> = mock.clone();

    let srv = Server::new();
    let apis = get_apis(&z, None, &["ledger", "embedded", "stats"]);
    assert_eq!(apis.len(), 14); // ledger + 12 embedded + stats
    for api in &apis {
        srv.register_name(&api.namespace, api.service.as_ref())
            .unwrap();
    }

    let client = dial_in_proc(Arc::clone(&srv));

    // Verify all namespaces registered via rpc.modules
    let modules = client.supported_modules().await.unwrap();
    for expected in [
        "rpc",
        "ledger",
        "stats",
        "embedded.pillar",
        "embedded.plasma",
        "embedded.sentinel",
        "embedded.stake",
        "embedded.swap",
        "embedded.token",
        "embedded.accelerator",
        "embedded.spork",
        "embedded.htlc",
        "embedded.ptlc",
        "embedded.bridge",
        "embedded.liquidity",
    ] {
        assert_eq!(
            modules.get(expected).map(String::as_str),
            Some("1.0"),
            "missing registered namespace {expected}"
        );
    }

    // Ledger calls & validation error codes
    let ledger_name: String = client.call("ledger.string", vec![]).await.unwrap();
    assert_eq!(ledger_name, "LedgerApi");

    let fm: Value = client
        .call("ledger.getFrontierMomentum", vec![])
        .await
        .unwrap();
    assert_eq!(fm["height"], json!(1));

    let err = client
        .call::<Value>("ledger.getMomentumsByHeight", vec![json!(0), json!(1)])
        .await
        .unwrap_err();
    assert_eq!(err.message(), err_height_param_is_zero().message());

    let err = client
        .call::<Value>(
            "ledger.getMomentumsByHeight",
            vec![json!(1), json!(RPC_MAX_COUNT_SIZE + 1)],
        )
        .await
        .unwrap_err();
    assert_eq!(err.message(), err_count_param_too_big().message());

    let err = client
        .call::<Value>(
            "ledger.getMomentumsByPage",
            vec![json!(0), json!(RPC_MAX_PAGE_SIZE + 1)],
        )
        .await
        .unwrap_err();
    assert_eq!(err.message(), err_page_size_param_too_big().message());

    let err = client
        .call::<Value>("ledger.publishRawTransaction", vec![Value::Null])
        .await
        .unwrap_err();
    assert_eq!(err.message(), "account block must not be null");

    let err = client
        .call::<Value>(
            "ledger.publishRawTransaction",
            vec![json!({"address": zenon_common::types::PILLAR_CONTRACT, "amount": "0", "descendantBlocks": []})],
        )
        .await
        .unwrap_err();
    assert_eq!(err.message(), err_embedded_address_not_allowed().message());

    let err = client
        .call::<Value>(
            "ledger.getUnreceivedBlocksByAddress",
            vec![json!(Address::ZERO), json!(200), json!(50)],
        )
        .await
        .unwrap_err();
    assert_eq!(err.message(), err_page_index_param_too_big().message());

    // Stats calls
    let proc_info: Value = client.call("stats.processInfo", vec![]).await.unwrap();
    assert!(proc_info["version"].is_string());
    let os_info: Value = client.call("stats.osInfo", vec![]).await.unwrap();
    assert!(os_info["numCPU"].as_u64().unwrap() >= 1);
    let sync_info: Value = client.call("stats.syncInfo", vec![]).await.unwrap();
    assert!(sync_info["currentHeight"].is_number());

    // Smoke-test all 12 embedded namespaces via JSON-RPC wire calls
    let tokens: Value = client
        .call("embedded.token.getAll", vec![json!(0), json!(10)])
        .await
        .unwrap();
    assert!(tokens["count"].as_u64().unwrap() >= 2); // ZNN & QSR

    let sporks: Value = client
        .call("embedded.spork.getAll", vec![json!(0), json!(10)])
        .await
        .unwrap();
    assert!(sporks["list"].is_array());

    let pillars: Value = client
        .call("embedded.pillar.getAll", vec![json!(0), json!(10)])
        .await
        .unwrap();
    assert!(pillars["list"].is_array());

    let qsr_cost: String = client
        .call("embedded.pillar.getQsrRegistrationCost", vec![])
        .await
        .unwrap();
    assert!(!qsr_cost.is_empty());

    let plasma_vars: Value = client
        .call("embedded.plasma.getVariables", vec![])
        .await
        .unwrap();
    assert!(plasma_vars["MaxBasePlasmaInMomentum"].is_number());
    assert!(plasma_vars["FusedPlasmaTarget"].is_number());
    assert!(plasma_vars["PowPlasmaTarget"].is_number());

    let sentinels: Value = client
        .call("embedded.sentinel.getAllActive", vec![json!(0), json!(10)])
        .await
        .unwrap();
    assert!(sentinels["list"].is_array());

    let stakes: Value = client
        .call(
            "embedded.stake.getEntriesByAddress",
            vec![json!(Address::ZERO), json!(0), json!(10)],
        )
        .await
        .unwrap();
    assert_eq!(stakes["count"], json!(0));

    let swap_assets: Value = client
        .call(
            "embedded.swap.getAssetsByKeyIdHash",
            vec![json!(Hash::ZERO)],
        )
        .await
        .unwrap();
    assert_eq!(swap_assets["znn"], json!("0"));

    let accel_projects: Value = client
        .call("embedded.accelerator.getAll", vec![json!(0), json!(10)])
        .await
        .unwrap();
    assert_eq!(accel_projects["count"], json!(0));

    let too_many_hashes = vec![Hash::ZERO; (RPC_MAX_PAGE_SIZE + 1) as usize];
    let err = client
        .call::<Value>(
            "embedded.accelerator.getPillarVotes",
            vec![json!("PillarA"), json!(too_many_hashes)],
        )
        .await
        .unwrap_err();
    assert_eq!(err.message(), "hashes count 1025 exceeds max 1024");

    let htlc_proxy: bool = client
        .call(
            "embedded.htlc.getProxyUnlockStatus",
            vec![json!(Address::ZERO)],
        )
        .await
        .unwrap();
    assert!(htlc_proxy); // defaults to true

    let ptlc_err = client
        .call::<Value>("embedded.ptlc.getById", vec![json!(Hash::ZERO)])
        .await
        .unwrap_err();
    assert!(ptlc_err.message().contains("data non existent"));

    let bridge_info: Value = client
        .call("embedded.bridge.getBridgeInfo", vec![])
        .await
        .unwrap();
    assert!(bridge_info["administrator"].is_string());

    let liq_info: Value = client
        .call("embedded.liquidity.getLiquidityInfo", vec![])
        .await
        .unwrap();
    assert!(liq_info["administrator"].is_string());

    // Direct Rust API sanity check (ensuring all constructors remain directly callable)
    let _ = LedgerApi::new(Arc::clone(&z));
    let _ = StatsApi::new(Arc::clone(&z), None);
    let _ = PillarApi::new(&z, true);
    let _ = PlasmaApi::new(&z);
    let _ = SentinelApi::new(&z);
    let _ = StakeApi::new(&z);
    let _ = SwapApi::new(&z);
    let _ = TokenApi::new(&z);
    let _ = SporkApi::new(&z);
    let _ = AcceleratorApi::new(&z);
    let _ = HtlcApi::new(&z);
    let _ = PtlcApi::new(&z);
    let _ = BridgeApi::new(&z);
    let _ = LiquidityApi::new(&z);

    client.close().await;
    srv.stop();
    mock.stop_panic();
}

#[tokio::test]
async fn test_ledger_methods_and_subscriptions_coexist_and_pagination() {
    let mock = new_mock_zenon();
    let chain = mock.chain();
    let sub_srv = SubscribeServer::new(Arc::clone(&chain));
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let z: Arc<dyn crate::zenon::Zenon> = mock.clone();
    let srv = Server::new();
    // Register LedgerApi first, then SubscribeApi under the same "ledger" namespace
    // (exact order produced by rpc::apis::get_public_apis).
    srv.register_name("ledger", &LedgerApi::new(Arc::clone(&z)))
        .unwrap();
    srv.register_name("ledger", sub_srv.api().as_ref()).unwrap();

    let client = dial_in_proc(Arc::clone(&srv));

    // Method call on "ledger" namespace works
    let frontier: Value = client
        .call("ledger.getFrontierMomentum", vec![])
        .await
        .unwrap();
    assert_eq!(frontier["height"], json!(1));

    // Detailed momentums & page endpoints work
    let detailed: Value = client
        .call(
            "ledger.getDetailedMomentumsByHeight",
            vec![json!(1), json!(5)],
        )
        .await
        .unwrap();
    assert_eq!(detailed["count"], json!(1));
    assert!(detailed.get("more").is_none());

    let page: Value = client
        .call("ledger.getMomentumsByPage", vec![json!(0), json!(10)])
        .await
        .unwrap();
    assert_eq!(page["count"], json!(1));

    let unreceived: Value = client
        .call(
            "ledger.getUnreceivedBlocksByAddress",
            vec![json!(Address::ZERO), json!(0), json!(10)],
        )
        .await
        .unwrap();
    assert_eq!(unreceived["count"], json!(0));
    assert_eq!(unreceived["more"], json!(false));

    let ab_page: Value = client
        .call(
            "ledger.getAccountBlocksByPage",
            vec![json!(Address::ZERO), json!(0), json!(10)],
        )
        .await
        .unwrap();
    assert_eq!(ab_page["count"], json!(0));
    assert_eq!(ab_page["more"], json!(false));

    // Subscription on the SAME "ledger" namespace ALSO works without clobbering methods!
    use zenon_chain::MomentumEventListener;
    let mut sub = client
        .subscribe::<Value>("ledger", vec![json!("momentums")], 4)
        .await
        .unwrap();
    let mut dm = zenon_nom::DetailedMomentum::default();
    dm.momentum.height = 42;
    dm.momentum.hash = Hash::new(b"coexist-m-42");
    sub_srv.insert_momentum(&dm);

    let ev = tokio::time::timeout(std::time::Duration::from_secs(2), sub.recv())
        .await
        .expect("timed out waiting for momentum event")
        .expect("expected momentum event");
    assert_eq!(ev.as_array().unwrap()[0]["height"], json!(42));

    sub.unsubscribe().await;
    client.close().await;
    srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_phase6_l1_null_positional_args_on_real_apis() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let z: Arc<dyn crate::zenon::Zenon> = mock.clone();
    let srv = Server::new();
    for api in crate::rpc::get_public_apis(&z, None) {
        srv.register_name(&api.namespace, api.service.as_ref())
            .unwrap();
    }
    srv.register_name("ledger", sub_srv.api().as_ref()).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    // embedded.plasma.getRequiredPoWForAccountBlock [null] -> substitutes default GetRequiredParam
    // (does NOT fail with -32602 invalid params; proceeds to handler validation)
    let res: Result<Value, _> = client
        .call(
            "embedded.plasma.getRequiredPoWForAccountBlock",
            vec![Value::Null],
        )
        .await;
    if let Err(ref e) = res {
        assert_ne!(
            e.code(),
            crate::rpc::server::INVALID_PARAMS_CODE,
            "explicit null arg must substitute default, not -32602: {e}"
        );
    }

    // embedded.accelerator.getPillarVotes ["dev1", null] -> substitutes empty Vec<Hash>
    let votes: Value = client
        .call(
            "embedded.accelerator.getPillarVotes",
            vec![json!("dev1"), Value::Null],
        )
        .await
        .expect("null hashes list should substitute empty vec");
    assert_eq!(votes, json!([]));

    // ledger.subscribe ["accountBlocksByAddress", null] -> substitutes Address::ZERO
    let sub = match client
        .subscribe::<Value>(
            "ledger",
            vec![json!("accountBlocksByAddress"), Value::Null],
            4,
        )
        .await
    {
        Ok(s) => s,
        Err(e) => {
            panic!("null address in accountBlocksByAddress should substitute Address::ZERO: {e}")
        }
    };
    sub.unsubscribe().await;

    client.close().await;
    srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_phase6_l2_ledger_subscribe_arg_error_indices() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let z: Arc<dyn crate::zenon::Zenon> = mock.clone();
    let srv = Server::new();
    for api in crate::rpc::get_public_apis(&z, None) {
        srv.register_name(&api.namespace, api.service.as_ref())
            .unwrap();
    }
    srv.register_name("ledger", sub_srv.api().as_ref()).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    // Missing required address arg -> "too few arguments, want at least 2"
    let err_missing = match client
        .subscribe::<Value>("ledger", vec![json!("accountBlocksByAddress")], 4)
        .await
    {
        Ok(_) => panic!("missing address arg must fail"),
        Err(e) => e,
    };
    assert!(
        err_missing
            .to_string()
            .contains("too few arguments, want at least 2"),
        "expected 'argument 1', got: {err_missing}"
    );

    // Extra arg on momentums -> "too many arguments, want at most 1"
    let err_extra = match client
        .subscribe::<Value>("ledger", vec![json!("momentums"), json!("extra")], 4)
        .await
    {
        Ok(_) => panic!("extra arg on momentums must fail"),
        Err(e) => e,
    };
    assert!(
        err_extra
            .to_string()
            .contains("too many arguments, want at most 1"),
        "expected 'want at most 1', got: {err_extra}"
    );

    client.close().await;
    srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}

#[tokio::test]
async fn test_phase6_l3_genesis_paired_account_block_data_is_null() {
    let mock = new_mock_zenon();
    let genesis_ab = NomAccountBlock {
        block_type: zenon_nom::BLOCK_TYPE_GENESIS_RECEIVE,
        hash: Hash::new(b"genesis-receive-block"),
        ..Default::default()
    };
    let store = mock.chain().get_frontier_momentum_store().unwrap();
    let rpc_ab = crate::rpc::api::BlockFormatter::new(&store).format(&genesis_ab);
    let val = serde_json::to_value(&rpc_ab).unwrap();
    // Top-level genesis block has empty non-nil data -> ""
    assert_eq!(val["data"], json!(""));
    // Synthetic pairedAccountBlock matches Go `nom.AccountBlock{BlockType: ContractSend, ...}`
    // where `Data` is nil -> JSON `null`!
    assert!(
        val["pairedAccountBlock"].is_object(),
        "genesis block must have pairedAccountBlock"
    );
    assert_eq!(
        val["pairedAccountBlock"]["data"],
        Value::Null,
        "genesis pairedAccountBlock.data must be null like Go"
    );
    assert_eq!(
        val["pairedAccountBlock"]["blockType"],
        json!(zenon_nom::BLOCK_TYPE_CONTRACT_SEND)
    );
    assert_eq!(val["pairedAccountBlock"]["descendantBlocks"], json!([]));

    mock.stop_panic();
}

#[tokio::test]
async fn test_phase6_l7_publish_raw_transaction_deep_descendants_over_rpc() {
    let mock = new_mock_zenon();
    let sub_srv = SubscribeServer::new(mock.chain());
    sub_srv.init().unwrap();
    sub_srv.start().unwrap();

    let z: Arc<dyn crate::zenon::Zenon> = mock.clone();
    let srv = Server::new();
    for api in crate::rpc::get_public_apis(&z, None) {
        srv.register_name(&api.namespace, api.service.as_ref())
            .unwrap();
    }
    srv.register_name("ledger", sub_srv.api().as_ref()).unwrap();

    // Build an AccountBlock JSON with 250 nested descendantBlocks (far above serde_json's
    // 128-level recursion limit!) and send it directly over HTTP JSON-RPC.
    let mut nested = String::from(
        r#"{"version":1,"chainIdentifier":1,"blockType":4,"nonce":"0000000000000000","amount":"0","descendantBlocks":[]}"#,
    );
    for _ in 0..250 {
        nested = format!(
            r#"{{"version":1,"chainIdentifier":1,"blockType":4,"nonce":"0000000000000000","amount":"0","descendantBlocks":[{nested}]}}"#
        );
    }
    let rpc_body = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"ledger.publishRawTransaction","params":[{nested}]}}"#
    );

    let req = crate::rpc::transport::http::Request::builder()
        .method(crate::rpc::transport::http::Method::POST)
        .uri("/")
        .header(
            crate::rpc::transport::http::header::CONTENT_TYPE,
            "application/json",
        )
        .body(crate::rpc::transport::http::Body::from(rpc_body))
        .unwrap();
    let resp = crate::rpc::server::serve_http(&srv, req).await;
    assert_eq!(resp.status(), crate::rpc::transport::http::StatusCode::OK);
    let body = crate::rpc::transport::http::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    // It must NOT fail with -32602 (invalid params / recursion limit exceeded)!
    // Any error from `publish_raw_transaction` itself (e.g. validation/embedded address) has code -32000.
    if let Some(err) = parsed.get("error") {
        assert_ne!(
            err["code"],
            json!(crate::rpc::server::INVALID_PARAMS_CODE),
            "250-deep descendant AccountBlock must not hit JSON-RPC param decode recursion limit: {parsed}"
        );
    }

    srv.stop();
    sub_srv.stop().await.unwrap();
    mock.stop_panic();
}
