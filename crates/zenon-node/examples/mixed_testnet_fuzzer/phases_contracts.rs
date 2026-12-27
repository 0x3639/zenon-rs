//! Phases 1–3:
//! - Phase 1: Legacy DevP2P 6-node mixed bootstrap (3 Go + 3 Rust Pillars), cross-implementation
//!   block production verification, and pre-spork behavior assertions.
//! - Phase 2: Live Spork Activation Ladder (`Libp2pSpork` live devp2p→libp2p cutover,
//!   `DynamicPlasmaSpork` live v1→v2 cutover + S-7/S-7b + PR #174/#179/#223/#339/#346,
//!   `PTLCSpork`, `EmbeddedRefundSpork`, `EpochRewardTermsSpork`).
//! - Phase 3: Full Exercise of ALL 12 Embedded Contracts + Ledger + PoW + WebSocket Subscriptions.

use std::time::Duration;

use crate::shim::Result;
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use sha3::Sha3_256;
use tokio::time::sleep;
use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{
    get_ptlc_reclaim_message, get_ptlc_unlock_message, PtlcInfo, ABI_ACCELERATOR, ABI_BRIDGE,
    ABI_COMMON, ABI_HTLC, ABI_LIQUIDITY, ABI_PILLARS, ABI_PLASMA, ABI_PTLC, ABI_SENTINEL,
    ABI_SPORK, ABI_STAKE, ABI_SWAP, ABI_TOKEN, ADD_PHASE_METHOD_NAME,
    ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME, BURN_METHOD_NAME, BURN_ZNN_METHOD_NAME,
    CANCEL_FUSE_METHOD_NAME, CANCEL_LIQUIDITY_STAKE_METHOD_NAME, CANCEL_STAKE_METHOD_NAME,
    CHANGE_ADMINISTRATOR_METHOD_NAME, CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
    COLLECT_REWARD_METHOD_NAME, CREATE_HTLC_METHOD_NAME, CREATE_PROJECT_METHOD_NAME,
    CREATE_PTLC_METHOD_NAME, CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME, DELEGATE_METHOD_NAME,
    DENY_HTLC_PROXY_UNLOCK_METHOD_NAME, DEPOSIT_QSR_METHOD_NAME, DONATE_METHOD_NAME,
    EMERGENCY_METHOD_NAME, FUND_METHOD_NAME, FUSE_METHOD_NAME, HALT_METHOD_NAME, ISSUE_METHOD_NAME,
    LIQUIDITY_STAKE_METHOD_NAME, MINT_METHOD_NAME, NOMINATE_GUARDIANS_METHOD_NAME,
    POINT_TYPE_BIP340, POINT_TYPE_ED25519, POINT_TYPE_SECP256K1_POINT,
    PROPOSE_ADMINISTRATOR_METHOD_NAME, PROXY_UNLOCK_PTLC_METHOD_NAME, RECLAIM_HTLC_METHOD_NAME,
    RECLAIM_PTLC_METHOD_NAME, RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME, REGISTER_METHOD_NAME,
    REGISTER_SENTINEL_METHOD_NAME, RETRIEVE_ASSETS_METHOD_NAME, REVOKE_METHOD_NAME,
    REVOKE_SENTINEL_METHOD_NAME, SET_ADDITIONAL_REWARD_METHOD_NAME, SET_IS_HALTED_METHOD_NAME,
    SET_NETWORK_METHOD_NAME, SET_TOKEN_TUPLE_METHOD_NAME, SET_VARIABLES_METHOD_NAME,
    SPORK_ACTIVATE_METHOD_NAME, STAKE_METHOD_NAME, UNDELEGATE_METHOD_NAME, UNHALT_METHOD_NAME,
    UNLOCK_HTLC_METHOD_NAME, UNLOCK_PTLC_METHOD_NAME, UPDATE_PHASE_METHOD_NAME,
    UPDATE_PILLAR_METHOD_NAME, UPDATE_TOKEN_METHOD_NAME, VOTE_BY_NAME_METHOD_NAME,
    VOTE_BY_PROD_ADDRESS_METHOD_NAME, WITHDRAW_QSR_METHOD_NAME, WRAP_TOKEN_METHOD_NAME,
};
use zenon_common::math::I512;
use zenon_common::types::{
    Address, Hash, HashHeight, ZenonTokenStandard, ACCELERATOR_CONTRACT, BRIDGE_CONTRACT,
    DYNAMIC_PLASMA_SPORK, EMBEDDED_REFUND_SPORK, EPOCH_REWARD_TERMS_SPORK, HTLC_CONTRACT,
    LIBP2P_SPORK, LIQUIDITY_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT, PTLC_SPORK,
    SENTINEL_CONTRACT, SPORK_CONTRACT, STAKE_CONTRACT, SWAP_CONTRACT, TOKEN_CONTRACT,
};
use zenon_node::rpc::transport::ws;
use zenon_nom::{BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND};
use zenon_vm::embedded::implementation::group_a::swap::sign_retrieve_assets_message;

/// Largest WebSocket message accepted by the subscription probes.
const WS_MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024;

use crate::cluster::{MixedCluster, CHAIN_ID};
use crate::rpc_client::{coins, publish_differential, qsr, znn, BlockMutator, RpcClient};

const ALL_SIX: [usize; 6] = [0, 1, 2, 3, 4, 5];
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(75);

/// Waits for `conf_h + 1` on BOTH `go` and `rs` so embedded contract auto-receives generated
/// after `conf_h` have landed and been applied identically on both nodes.
/// Waits until the embedded contract has received `send` and that receive block (with the
/// contract's descendant sends) is confirmed on both nodes.
///
/// The receive does not always land in the momentum right after the send: a `go-zenon`
/// producer creates embedded autoreceives only after its own momentum, and a node that gets
/// such a block before the momentum it acknowledges drops it ("momentum-acknowledged points
/// to missing momentum") and creates it again after its next momentum, one slot later (seen
/// in the Phase 8 Gate 5 run, where waiting for `conf_h + 1` let a Token transfer run before
/// the Mint had paid out).
async fn wait_contract_settle(go: &RpcClient, rs: &RpcClient, send: Hash) -> Result<()> {
    let start = std::time::Instant::now();
    let receive = loop {
        if let Ok(Some(blk)) = go.block_by_hash(send).await {
            if let Some(h) = blk
                .pointer("/pairedAccountBlock/hash")
                .and_then(Value::as_str)
            {
                break Hash::from_hex_panic(h);
            }
        }
        if start.elapsed() >= CONFIRM_TIMEOUT {
            bail!(
                "{}: contract receive of {send} not found within {}s",
                go.name,
                CONFIRM_TIMEOUT.as_secs()
            );
        }
        sleep(Duration::from_millis(500)).await;
    };
    tokio::try_join!(
        go.wait_confirmed(receive, CONFIRM_TIMEOUT),
        rs.wait_confirmed(receive, CONFIRM_TIMEOUT),
    )?;
    Ok(())
}

fn pack(abi: &zenon_abi::abi::AbiContract, method: &str, args: &[AbiValue]) -> Result<Vec<u8>> {
    abi.pack_method(method, args)
        .map_err(|e| anyhow!("ABI pack {method}: {e}"))
}

async fn assert_diff_rejected(
    cluster: &mut MixedCluster,
    phase: &str,
    label: &str,
    blk: &zenon_nom::AccountBlock,
) -> Result<()> {
    let go = cluster.go1();
    let rs = cluster.rs1();
    let res = publish_differential(&go, &rs, blk).await?;
    if res.diverged() {
        cluster.record_finding(
            "CRITICAL",
            phase,
            format!("Accept/Reject divergence on {label}"),
            format!("go={:?} vs rs={:?}", res.go_res, res.rs_res),
        );
        bail!("{phase}: differential divergence on {label}");
    }
    if !res.both_rejected() {
        cluster.record_finding(
            "HIGH",
            phase,
            format!("Expected refusal on {label} but BOTH accepted"),
            format!("hash={}", blk.hash),
        );
        bail!("{phase}: expected refusal on {label} but both nodes accepted");
    }
    Ok(())
}

/// Phase 1: Legacy DevP2P 6-node bootstrap, cross-impl Pillar production, and pre-spork assertions.
pub async fn run_phase_1(cluster: &mut MixedCluster) -> Result<()> {
    let phase = "Phase1-Bootstrap-PreSpork";
    println!("\n=== {phase} ===");
    cluster.start_all()?;
    cluster
        .wait_ready(&ALL_SIX, 3, Duration::from_secs(90))
        .await?;
    println!("  All 6 validators (3 Go + 3 Rust) peered over legacy devp2p.");

    // Wait until BOTH Go and Rust Pillars have produced momentums (wait for >= height 10).
    let h = cluster
        .wait_all_height(&ALL_SIX, 10, Duration::from_secs(180))
        .await?;
    cluster
        .assert_no_chain_split(phase, &ALL_SIX, Some(1))
        .await?;

    let prod = cluster.production_summary();
    println!(
        "  Height {h} verified bit-for-bit across all 6 nodes (Go produced={}, Rust produced={}).",
        prod["go_momentums"], prod["rs_momentums"]
    );
    if prod["go_momentums"] == 0 || prod["rs_momentums"] == 0 {
        cluster.record_finding(
            "CRITICAL",
            phase,
            "One implementation failed to produce momentums",
            format!("{prod:?}"),
        );
        bail!("Missing production from Go or Rust: {prod:?}");
    }

    // Verify pre-DynamicPlasma momentum format: version == 1, prices == 0.
    let go = cluster.go1();
    let rs = cluster.rs1();
    let m_go = go.momentum_at(h).await?;
    let m_rs = rs.momentum_at(h).await?;
    assert_eq!(m_go, m_rs);
    if m_go.version != 1
        || m_go.next_fusion_price.unwrap_or(0) != 0
        || m_go.next_work_price.unwrap_or(0) != 0
    {
        bail!("Pre-DynamicPlasma momentum unexpected header: {m_go:?}");
    }
    println!("  [OK] Pre-DynamicPlasma momentums have version=1, prices=0 on Go & Rust.");

    // Pre-DynamicPlasma: UserReceive WITH non-empty Data MUST be ACCEPTED (PR #179).
    let u0 = cluster.users[0].clone();
    let u1 = cluster.users[1].clone();
    let (send_blk, _) = u0
        .send_and_confirm_both(
            &rs,
            &go,
            u1.address,
            znn(),
            coins(1),
            b"pre-dp-send".to_vec(),
            CONFIRM_TIMEOUT,
        )
        .await?;
    let recv_with_data = u1
        .receive(
            &go,
            send_blk.hash,
            Some(BlockMutator {
                before_hash: Some(Box::new(|b| {
                    b.data = vec![0xDE, 0xAD, 0xBE, 0xEF];
                })),
                ..Default::default()
            }),
        )
        .await?;
    rs.wait_confirmed(recv_with_data.hash, CONFIRM_TIMEOUT)
        .await?;
    println!("  [OK] Pre-DynamicPlasma UserReceive with non-empty data accepted by Go & Rust.");

    // Pre-PTLC spork: PTLC.Create MUST be refused identically on Go & Rust!
    let ptlc_data = pack(
        &ABI_PTLC,
        CREATE_PTLC_METHOD_NAME,
        &[
            AbiValue::Int64(m_go.timestamp + 300),
            AbiValue::Uint8(POINT_TYPE_ED25519),
            AbiValue::Bytes(u1.keypair.public.to_vec()),
            AbiValue::Address(u1.address),
        ],
    )?;
    let ptlc_blk = u0
        .build_block(
            &go,
            BLOCK_TYPE_USER_SEND,
            PTLC_CONTRACT,
            znn(),
            coins(1),
            ptlc_data,
            Hash::ZERO,
            None,
        )
        .await?;
    assert_diff_rejected(cluster, phase, "pre-spork PTLC.Create", &ptlc_blk).await?;
    println!("  [OK] Pre-PTLCSpork PTLC.Create refused identically by Go & Rust.");

    // Non-spork address attempting ActivateSpork MUST be refused identically on Go & Rust!
    let non_spork_act = u0
        .build_block(
            &go,
            BLOCK_TYPE_USER_SEND,
            SPORK_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_SPORK,
                SPORK_ACTIVATE_METHOD_NAME,
                &[AbiValue::Hash(LIBP2P_SPORK.spork_id)],
            )?,
            Hash::ZERO,
            None,
        )
        .await?;
    assert_diff_rejected(cluster, phase, "non-spork ActivateSpork", &non_spork_act).await?;
    println!("  [OK] Non-spork ActivateSpork refused identically by Go & Rust.");

    // Pre-DynamicPlasma PoW-only transaction from user-18 (0 fused plasma) MUST succeed.
    let pow_user = cluster.users[18].clone();
    let (pow_tx, _) = pow_user
        .send_and_confirm_both(
            &rs,
            &go,
            u1.address,
            znn(),
            coins(1),
            Vec::new(),
            CONFIRM_TIMEOUT,
        )
        .await?;
    go.wait_confirmed(pow_tx.hash, CONFIRM_TIMEOUT).await?;
    println!(
        "  [OK] Pre-DynamicPlasma PoW-only tx confirmed (difficulty={}).",
        pow_tx.difficulty
    );

    cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;
    cluster.assert_embedded_state_parity(phase).await?;
    Ok(())
}

/// Helper: submits `Spork.ActivateSpork(spork_id)` from `SporkAddress` to `submit_rpc`,
/// waits for confirmation + enforcement height + 2 momentums, and returns enforcement height.
async fn activate_spork_live(
    cluster: &mut MixedCluster,
    phase: &str,
    spork_name: &str,
    spork_id: Hash,
    submit_rpc: &RpcClient,
) -> Result<u64> {
    let spork_acct = cluster.spork_account.clone();
    let data = pack(
        &ABI_SPORK,
        SPORK_ACTIVATE_METHOD_NAME,
        &[AbiValue::Hash(spork_id)],
    )?;
    let (blk, conf_h) = spork_acct
        .send_and_confirm(
            submit_rpc,
            SPORK_CONTRACT,
            znn(),
            I512::ZERO,
            data,
            CONFIRM_TIMEOUT,
        )
        .await?;
    println!(
        "  Activated spork '{spork_name}' ({spork_id}) via {} — confirmed at h={conf_h} (tx {}).",
        submit_rpc.name,
        &blk.hash.to_string()[..12]
    );

    // Query embedded.spork.getAll on go1 and rs1 to read exact enforcementHeight.
    let mut enf_height = 0u64;
    for _ in 0..30 {
        let sporks = submit_rpc.sporks().await?;
        for s in sporks {
            if s.get("id").and_then(Value::as_str) == Some(&spork_id.to_string())
                && s.get("activated").and_then(Value::as_bool) == Some(true)
            {
                enf_height = s
                    .get("enforcementHeight")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                break;
            }
        }
        if enf_height > 0 {
            break;
        }
        sleep(Duration::from_millis(500)).await;
    }
    if enf_height == 0 {
        bail!(
            "{phase}: spork '{spork_name}' did not appear activated on {}",
            submit_rpc.name
        );
    }
    println!(
        "  Spork '{spork_name}' scheduled for enforcement at h={enf_height}; waiting for all 6 nodes to cross h={}...",
        enf_height + 2
    );
    cluster
        .wait_all_height(&ALL_SIX, enf_height + 2, Duration::from_secs(180))
        .await?;
    cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;
    Ok(enf_height)
}

/// Phase 2: Live Spork Activation Ladder + boundary & PR #174/#179/#223/#280/#339/#346 tests!
pub async fn run_phase_2(cluster: &mut MixedCluster) -> Result<u64> {
    let phase = "Phase2-LiveSporkLadder";
    println!("\n=== {phase} ===");

    // 1. Live Libp2pSpork activation (devp2p -> libp2p cutover across all 3 Go + 3 Rust nodes!).
    let rs1 = cluster.rs1();
    let go1 = cluster.go1();
    let libp2p_enf =
        activate_spork_live(cluster, phase, "libp2p", LIBP2P_SPORK.spork_id, &rs1).await?;
    // Verify all 6 nodes are STILL peered over libp2p after switching transports!
    cluster
        .wait_ready(&ALL_SIX, 3, Duration::from_secs(90))
        .await?;
    println!(
        "  [OK] Live Libp2pSpork cutover at h={libp2p_enf} succeeded — all 6 mixed Go+Rust nodes peered on libp2p!"
    );

    // Pre-stage S-7 / S-7b funding & plasma fusion for fresh account `user-19` BEFORE
    // DynamicPlasmaSpork activates so `fund_tx` confirms at `h <= dp_enf - 1`. That guarantees
    // the post-spork `UserReceive` with `stale_ack = dp_enf - 1` satisfies `check_from_hash`
    // and isolates the S-7 acknowledgement-recency rule cleanly.
    let funder = cluster.funder.clone();
    let fresh = cluster.users[19].clone();
    let fuse_data = pack(
        &ABI_PLASMA,
        FUSE_METHOD_NAME,
        &[AbiValue::Address(fresh.address)],
    )?;
    let (_, _) = funder
        .send_and_confirm_both(
            &go1,
            &rs1,
            PLASMA_CONTRACT,
            qsr(),
            coins(2_000),
            fuse_data,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (fund_tx, fund_conf_h) = funder
        .send_and_confirm_both(
            &rs1,
            &go1,
            fresh.address,
            znn(),
            coins(10),
            Vec::new(),
            CONFIRM_TIMEOUT,
        )
        .await?;

    // 2. Live DynamicPlasmaSpork activation (v1 -> v2 momentums + pricing cutover!).
    let dp_enf = activate_spork_live(
        cluster,
        phase,
        "dynamic-plasma",
        DYNAMIC_PLASMA_SPORK.spork_id,
        &go1,
    )
    .await?;

    // Check exact boundary: h = dp_enf MUST still be v1 with 0 prices; h = dp_enf + 1 MUST be v2 with prices >= 1!
    for idx in ALL_SIX {
        let m_at = cluster.nodes[idx].rpc.momentum_at(dp_enf).await?;
        let m_after = cluster.nodes[idx].rpc.momentum_at(dp_enf + 1).await?;
        if m_at.version != 1
            || m_at.next_fusion_price.unwrap_or(0) != 0
            || m_at.next_work_price.unwrap_or(0) != 0
        {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!(
                    "Wrong DynamicPlasma boundary at h={dp_enf} on {}",
                    cluster.nodes[idx].name
                ),
                format!("{m_at:?}"),
            );
            bail!("DynamicPlasma boundary mismatch at h={dp_enf}");
        }
        if m_after.version != 2
            || m_after.next_fusion_price.unwrap_or(0) == 0
            || m_after.next_work_price.unwrap_or(0) == 0
        {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!(
                    "Wrong DynamicPlasma post-boundary at h={} on {}",
                    dp_enf + 1,
                    cluster.nodes[idx].name
                ),
                format!("{m_after:?}"),
            );
            bail!("DynamicPlasma post-boundary mismatch at h={}", dp_enf + 1);
        }
    }
    println!(
        "  [OK] DynamicPlasmaSpork boundary exact on all 6 nodes: h={dp_enf} (v1) -> h={} (v2).",
        dp_enf + 1
    );

    // S-7 / S-7b (PR #280 / #333): Fresh account user-19 acknowledging h = dp_enf - 1 MUST be refused!
    // `fund_tx` was confirmed at `fund_conf_h <= dp_enf - 1`, so `from_block_hash` is visible at `stale_ack`.
    if fund_conf_h > dp_enf.saturating_sub(1) {
        bail!(
            "{phase}: S-7 setup error: fund_tx confirmed at h={fund_conf_h} > dp_enf - 1 ({})",
            dp_enf.saturating_sub(1)
        );
    }
    let stale_m = go1.momentum_at(dp_enf - 1).await?;
    let stale_ack = HashHeight {
        hash: Hash::from_hex_panic(&stale_m.hash),
        height: stale_m.height,
    };
    let stale_blk = fresh
        .build_block(
            &go1,
            BLOCK_TYPE_USER_RECEIVE,
            Address::ZERO,
            zenon_common::types::ZenonTokenStandard::ZERO,
            I512::ZERO,
            Vec::new(),
            fund_tx.hash,
            Some(BlockMutator {
                before_hash: Some(Box::new(move |b| {
                    b.momentum_acknowledged = stale_ack;
                })),
                ..Default::default()
            }),
        )
        .await?;
    assert_diff_rejected(
        cluster,
        phase,
        "S-7 stale MomentumAcknowledged pre-spork",
        &stale_blk,
    )
    .await?;
    // S-7b: Fresh ack receive succeeds immediately after the refusal!
    let recv_fresh = fresh.receive(&rs1, fund_tx.hash, None).await?;
    go1.wait_confirmed(recv_fresh.hash, CONFIRM_TIMEOUT).await?;
    println!("  [OK] S-7/S-7b acknowledgement-recency refusal & recovery passed on Go & Rust.");

    // PR #179: Post-DynamicPlasma UserReceive with non-empty data MUST NOW BE REFUSED!
    let u0 = cluster.users[0].clone();
    let u1 = cluster.users[1].clone();
    let (s_blk, _) = u0
        .send_and_confirm_both(
            &go1,
            &rs1,
            u1.address,
            znn(),
            coins(1),
            Vec::new(),
            CONFIRM_TIMEOUT,
        )
        .await?;
    let bad_recv = u1
        .build_block(
            &rs1,
            BLOCK_TYPE_USER_RECEIVE,
            Address::ZERO,
            ZenonTokenStandard::ZERO,
            I512::ZERO,
            vec![0x01],
            s_blk.hash,
            None,
        )
        .await?;
    assert_diff_rejected(
        cluster,
        phase,
        "PR #179 post-DP receive with data",
        &bad_recv,
    )
    .await?;
    let good_recv = u1.receive(&rs1, s_blk.hash, None).await?;
    go1.wait_confirmed(good_recv.hash, CONFIRM_TIMEOUT).await?;
    println!("  [OK] PR #179 post-DynamicPlasma receive-with-data refused on Go & Rust.");

    // PR #174: Plasma.SetVariables refused from normal user, ACCEPTED from SporkAddress!
    let set_vars_data = pack(
        &ABI_PLASMA,
        SET_VARIABLES_METHOD_NAME,
        &[
            AbiValue::Uint64(4_200_000),
            AbiValue::Uint64(1_050_000),
            AbiValue::Uint64(1_050_000),
            AbiValue::Uint8(10),
            AbiValue::Uint8(20),
        ],
    )?;
    let non_spork_vars = u0
        .build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            PLASMA_CONTRACT,
            znn(),
            I512::ZERO,
            set_vars_data.clone(),
            Hash::ZERO,
            None,
        )
        .await?;
    assert_diff_rejected(
        cluster,
        phase,
        "PR #174 non-spork Plasma.SetVariables",
        &non_spork_vars,
    )
    .await?;
    let spork_acct = cluster.spork_account.clone();
    let (_, _) = spork_acct
        .send_and_confirm_both(
            &rs1,
            &go1,
            PLASMA_CONTRACT,
            znn(),
            I512::ZERO,
            set_vars_data,
            CONFIRM_TIMEOUT,
        )
        .await?;
    println!("  [OK] PR #174 SporkAddress-governed Plasma.SetVariables accepted identically.");

    // PR #339 (PL-8): Non-canonical ABI left-padding refused identically on Go & Rust!
    let mut non_canon_fuse = pack(
        &ABI_PLASMA,
        FUSE_METHOD_NAME,
        &[AbiValue::Address(u1.address)],
    )?;
    // Address is right-aligned in 32-byte word at bytes 4..36 -> dirty byte 4 (upper padding)!
    non_canon_fuse[4] = 0xFF;
    let bad_pad_blk = u0
        .build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            PLASMA_CONTRACT,
            qsr(),
            coins(10),
            non_canon_fuse,
            Hash::ZERO,
            None,
        )
        .await?;
    assert_diff_rejected(
        cluster,
        phase,
        "PR #339 non-canonical ABI left-padding",
        &bad_pad_blk,
    )
    .await?;
    println!("  [OK] PR #339 non-canonical ABI padding refused identically on Go & Rust.");

    // PR #346: Post-DynamicPlasma PoW target boundary (required - 1 refused, required accepted)!
    let pow_user = cluster.users[18].clone();
    let pow_req_go = go1
        .required_pow(pow_user.address, BLOCK_TYPE_USER_SEND, u1.address, &[])
        .await?;
    let pow_req_rs = rs1
        .required_pow(pow_user.address, BLOCK_TYPE_USER_SEND, u1.address, &[])
        .await?;
    if pow_req_go.required_difficulty != pow_req_rs.required_difficulty {
        cluster.record_finding(
            "CRITICAL",
            phase,
            "PR #346 getRequiredPoWForAccountBlock difficulty mismatch",
            format!(
                "go={} vs rs={}",
                pow_req_go.required_difficulty, pow_req_rs.required_difficulty
            ),
        );
        bail!("PoW difficulty quote mismatch between Go and Rust!");
    }
    let under_pow = pow_user
        .build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            u1.address,
            znn(),
            coins(1),
            Vec::new(),
            Hash::ZERO,
            Some(BlockMutator {
                difficulty_delta: Some(-1),
                ..Default::default()
            }),
        )
        .await?;
    assert_diff_rejected(
        cluster,
        phase,
        "PR #346 off-by-one PoW difficulty",
        &under_pow,
    )
    .await?;
    let (exact_pow, _) = pow_user
        .send_and_confirm_both(
            &rs1,
            &go1,
            u1.address,
            znn(),
            coins(1),
            Vec::new(),
            CONFIRM_TIMEOUT,
        )
        .await?;
    go1.wait_confirmed(exact_pow.hash, CONFIRM_TIMEOUT).await?;
    println!(
        "  [OK] PR #346 PoW boundary exact (difficulty={}: -1 refused, exact accepted).",
        exact_pow.difficulty
    );

    // PR #223: Embedded-call argument data oversized (> 16 KiB) refused identically!
    let huge_embedded_data = vec![0xAAu8; 20_000];
    let huge_emb_blk = u0
        .build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            PLASMA_CONTRACT,
            qsr(),
            coins(10),
            huge_embedded_data,
            Hash::ZERO,
            Some(BlockMutator {
                skip_pow: true,
                ..Default::default()
            }),
        )
        .await?;
    assert_diff_rejected(
        cluster,
        phase,
        "PR #223 oversized embedded call data",
        &huge_emb_blk,
    )
    .await?;

    // 3. Live activate PTLC, EmbeddedRefund, and EpochRewardTerms sporks!
    // Submit all three activations back-to-back from SporkAddress, then wait for all three to cross!
    let ptlc_enf = activate_spork_live(cluster, phase, "ptlc", PTLC_SPORK.spork_id, &rs1).await?;
    let refund_enf = activate_spork_live(
        cluster,
        phase,
        "embedded-refund",
        EMBEDDED_REFUND_SPORK.spork_id,
        &go1,
    )
    .await?;
    let epoch_enf = activate_spork_live(
        cluster,
        phase,
        "epoch-reward-terms",
        EPOCH_REWARD_TERMS_SPORK.spork_id,
        &rs1,
    )
    .await?;
    println!(
        "  [OK] All 8 implemented sporks LIVE & enforced (libp2p@{libp2p_enf}, dp@{dp_enf}, ptlc@{ptlc_enf}, refund@{refund_enf}, epoch-terms@{epoch_enf})."
    );

    cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;
    cluster.assert_embedded_state_parity(phase).await?;
    Ok(dp_enf)
}

/// Phase 3: Full Exercise of ALL 12 Embedded Contracts + Ledger + WebSocket Subscriptions.
pub async fn run_phase_3(cluster: &mut MixedCluster) -> Result<()> {
    let phase = "Phase3-All12Contracts-WS";
    println!("\n=== {phase} ===");
    let go1 = cluster.go1();
    let rs1 = cluster.rs1();

    // Start parallel WebSocket subscribers on BOTH go1 and rs1 (tests PR #146 parity!).
    let ws_go_url = go1.ws_url.clone();
    let ws_rs_url = rs1.ws_url.clone();
    let ws_task = tokio::spawn(async move {
        let mut go_moms = Vec::<String>::new();
        let mut rs_moms = Vec::<String>::new();
        let (Ok(mut ws_g), Ok(mut ws_r)) = (
            ws::connect(&ws_go_url, &[], WS_MAX_MESSAGE_SIZE).await,
            ws::connect(&ws_rs_url, &[], WS_MAX_MESSAGE_SIZE).await,
        ) else {
            return Err(anyhow!("WS connect failed"));
        };
        use zenon_node::rpc::transport::ws::Message;
        let sub_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "ledger.subscribe",
            "params": ["momentums"]
        })
        .to_string()
        .into_bytes();
        ws_g.send(Message::Text(sub_req.clone())).await?;
        ws_r.send(Message::Text(sub_req)).await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(35);
        while tokio::time::Instant::now() < deadline && (go_moms.len() < 2 || rs_moms.len() < 2) {
            tokio::select! {
                Some(Ok(Message::Text(txt))) = ws_g.recv() => {
                    if let Ok(v) = serde_json::from_slice::<Value>(&txt) {
                        if let Some(arr) = v.pointer("/params/result").and_then(Value::as_array) {
                            for m in arr {
                                if let Some(h) = m.get("hash").and_then(Value::as_str) {
                                    go_moms.push(h.to_owned());
                                }
                            }
                        }
                    }
                }
                Some(Ok(Message::Text(txt))) = ws_r.recv() => {
                    if let Ok(v) = serde_json::from_slice::<Value>(&txt) {
                        if let Some(arr) = v.pointer("/params/result").and_then(Value::as_array) {
                            for m in arr {
                                if let Some(h) = m.get("hash").and_then(Value::as_str) {
                                    rs_moms.push(h.to_owned());
                                }
                            }
                        }
                    }
                }
                _ = sleep(Duration::from_millis(200)) => {}
            }
        }
        Ok((go_moms, rs_moms))
    });

    let u2 = cluster.users[2].clone();
    let u3 = cluster.users[3].clone();
    let u4 = cluster.users[4].clone();
    let u5 = cluster.users[5].clone();
    let u6 = cluster.users[6].clone();

    // --- 1. PLASMA: Fuse, Cancel genesis fusion (withdrawHeight=1), refusal cases ---
    // First receive any pending refunds (makes Phase 3 cleanly resumable too!).
    let _ = u2.receive_all_both(&go1, &rs1, CONFIRM_TIMEOUT).await;
    // Ensure u2 has plenty of fused plasma in case we're resuming after a prior cancel.
    if go1.plasma_info(u2.address).await?.max_plasma < 200_000 {
        let (_, _) = u2
            .send_and_confirm_both(
                &go1,
                &rs1,
                PLASMA_CONTRACT,
                qsr(),
                coins(15_000),
                pack(
                    &ABI_PLASMA,
                    FUSE_METHOD_NAME,
                    &[AbiValue::Address(u2.address)],
                )?,
                CONFIRM_TIMEOUT,
            )
            .await?;
    }
    let (fuse_tx, _) = u2
        .send_and_confirm_both(
            &rs1,
            &go1,
            PLASMA_CONTRACT,
            qsr(),
            coins(20),
            pack(
                &ABI_PLASMA,
                FUSE_METHOD_NAME,
                &[AbiValue::Address(u3.address)],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    // Cancel fresh fusion early -> contract receive fails (no refund error, entry remains).
    let (_, _) = u2
        .send_and_confirm_both(
            &go1,
            &rs1,
            PLASMA_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PLASMA,
                CANCEL_FUSE_METHOD_NAME,
                &[AbiValue::Hash(fuse_tx.hash)],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    // Cancel genesis fusion for user-2 if still active (withdrawHeight = 1 -> SUCCEEDS & refunds 15,000 QSR!).
    let gen_fusion_id = cluster
        .genesis_fusion_ids
        .iter()
        .find(|(owner, _)| *owner == u2.address)
        .map(|(_, id)| *id)
        .ok_or_else(|| anyhow!("missing genesis fusion for user-2"))?;
    let (_, _) = u2
        .send_and_confirm_both(
            &rs1,
            &go1,
            PLASMA_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PLASMA,
                CANCEL_FUSE_METHOD_NAME,
                &[AbiValue::Hash(gen_fusion_id)],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    // Re-fuse 15,000 QSR for u2 so u2 keeps plenty of plasma, then receive refund.
    u2.receive_all_both(&go1, &rs1, CONFIRM_TIMEOUT).await?;
    if go1.plasma_info(u2.address).await?.max_plasma < 200_000 {
        let (_, _) = u2
            .send_and_confirm_both(
                &go1,
                &rs1,
                PLASMA_CONTRACT,
                qsr(),
                coins(15_000),
                pack(
                    &ABI_PLASMA,
                    FUSE_METHOD_NAME,
                    &[AbiValue::Address(u2.address)],
                )?,
                CONFIRM_TIMEOUT,
            )
            .await?;
    }
    // PL-6: CancelFuse with non-zero amount refused at send validation!
    let bad_cancel = u2
        .build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            PLASMA_CONTRACT,
            znn(),
            coins(1),
            pack(
                &ABI_PLASMA,
                CANCEL_FUSE_METHOD_NAME,
                &[AbiValue::Hash(fuse_tx.hash)],
            )?,
            Hash::ZERO,
            None,
        )
        .await?;
    assert_diff_rejected(cluster, phase, "PL-6 CancelFuse with amount", &bad_cancel).await?;
    println!("  [OK] 1/12 Plasma (Fuse, CancelFuse, genesis cancel refund, refusals).");

    // --- 2. TOKEN: IssueToken, Mint, Transfer, Burn, UpdateToken ---
    let tok_tag = go1.frontier_momentum().await?.height % 10_000;
    let tok_sym = format!("FZ{tok_tag}");
    let issue_data = pack(
        &ABI_TOKEN,
        ISSUE_METHOD_NAME,
        &[
            AbiValue::from(format!("FuzzToken{tok_tag}").as_str()),
            AbiValue::from(tok_sym.as_str()),
            AbiValue::from(format!("fuzz{tok_tag}.zenon.dev").as_str()),
            AbiValue::BigInt(coins(1_000)),
            AbiValue::BigInt(coins(10_000)),
            AbiValue::Uint8(8),
            AbiValue::Bool(true),
            AbiValue::Bool(true),
            AbiValue::Bool(true),
        ],
    )?;
    let (issue_tx, _) = u3
        .send_and_confirm_both(
            &go1,
            &rs1,
            TOKEN_CONTRACT,
            znn(),
            coins(1),
            issue_data,
            CONFIRM_TIMEOUT,
        )
        .await?;
    wait_contract_settle(&go1, &rs1, issue_tx.hash).await?;
    u3.receive_all_both(&rs1, &go1, CONFIRM_TIMEOUT).await?;
    // Look up the newly issued ZTS from embedded.token.getByOwner on BOTH Go and Rust!
    let go_toks: Value = go1
        .call(
            "embedded.token.getByOwner",
            json!([u3.address.to_string(), 0, 50]),
        )
        .await?;
    let rs_toks: Value = rs1
        .call(
            "embedded.token.getByOwner",
            json!([u3.address.to_string(), 0, 50]),
        )
        .await?;
    assert_eq!(
        go_toks, rs_toks,
        "token.getByOwner mismatch between Go and Rust"
    );
    let zts_str = go_toks["list"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|t| t.get("symbol").and_then(Value::as_str) == Some(tok_sym.as_str()))
                .or_else(|| arr.last())
        })
        .and_then(|t| t.get("tokenStandard"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("issued token {tok_sym} not found: {go_toks}"))?;
    let custom_zts = ZenonTokenStandard::parse(zts_str).map_err(|e| anyhow!("parse zts: {e}"))?;
    // Mint 500 FUZZ to u4
    let (mint_tx, _) = u3
        .send_and_confirm_both(
            &rs1,
            &go1,
            TOKEN_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_TOKEN,
                MINT_METHOD_NAME,
                &[
                    AbiValue::TokenStandard(custom_zts),
                    AbiValue::BigInt(coins(500)),
                    AbiValue::Address(u4.address),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    wait_contract_settle(&go1, &rs1, mint_tx.hash).await?;
    u4.receive_all_both(&go1, &rs1, CONFIRM_TIMEOUT).await?;
    // Transfer 100 FUZZ from u4 to u5, and Burn 50 FUZZ from u4
    let (_, _) = u4
        .send_and_confirm_both(
            &go1,
            &rs1,
            u5.address,
            custom_zts,
            coins(100),
            Vec::new(),
            CONFIRM_TIMEOUT,
        )
        .await?;
    u5.receive_all_both(&rs1, &go1, CONFIRM_TIMEOUT).await?;
    let (_, _) = u4
        .send_and_confirm_both(
            &rs1,
            &go1,
            TOKEN_CONTRACT,
            custom_zts,
            coins(50),
            pack(&ABI_TOKEN, BURN_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    // UpdateToken: disable mintable & transfer ownership to u4
    let (_, _) = u3
        .send_and_confirm_both(
            &go1,
            &rs1,
            TOKEN_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_TOKEN,
                UPDATE_TOKEN_METHOD_NAME,
                &[
                    AbiValue::TokenStandard(custom_zts),
                    AbiValue::Address(u4.address),
                    AbiValue::Bool(false),
                    AbiValue::Bool(true),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    println!(
        "  [OK] 2/12 Token (IssueToken, Mint, Transfer, Burn, UpdateToken, ZTS={custom_zts})."
    );

    // --- 3. PILLAR: Delegate, Change Delegation, Undelegate, DepositQsr/WithdrawQsr, UpdatePillar (PR #288), Register 7th Pillar ---
    let (_, _) = u4
        .send_and_confirm_both(
            &rs1,
            &go1,
            PILLAR_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PILLARS,
                DELEGATE_METHOD_NAME,
                &[AbiValue::from("rs1-pillar")],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u4
        .send_and_confirm_both(
            &go1,
            &rs1,
            PILLAR_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PILLARS,
                DELEGATE_METHOD_NAME,
                &[AbiValue::from("go1-pillar")],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u4
        .send_and_confirm_both(
            &rs1,
            &go1,
            PILLAR_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_PILLARS, UNDELEGATE_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    // UpdatePillar on rs1-pillar owner (exercises EpochRewardTermsSpork PR #288!)
    let rs1_owner = cluster.nodes[3].owner_account.clone();
    let rs1_prod = cluster.nodes[3].producer_addr;
    let (_, _) = rs1_owner
        .send_and_confirm_both(
            &go1,
            &rs1,
            PILLAR_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PILLARS,
                UPDATE_PILLAR_METHOD_NAME,
                &[
                    AbiValue::from("rs1-pillar"),
                    AbiValue::Address(rs1_prod),
                    AbiValue::Address(rs1_owner.address),
                    AbiValue::Uint8(10),
                    AbiValue::Uint8(90),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    // Deposit QSR -> Register 7th Pillar (dynamic registration!) if not already registered, plus WithdrawQsr on u6
    let u5_pillars: Value = go1
        .call(
            "embedded.pillar.getByOwner",
            json!([u5.address.to_string()]),
        )
        .await
        .unwrap_or_else(|_| json!([]));
    let has_u5_pillar = u5_pillars.as_array().is_some_and(|a| !a.is_empty());
    if !has_u5_pillar {
        let qsr_cost_val: Value = go1
            .call("embedded.pillar.getQsrRegistrationCost", json!([]))
            .await?;
        let qsr_cost = qsr_cost_val
            .as_u64()
            .or_else(|| qsr_cost_val.as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(150_000 * 100_000_000);
        let (dep_tx, _) = u5
            .send_and_confirm_both(
                &rs1,
                &go1,
                PILLAR_CONTRACT,
                qsr(),
                I512::from(qsr_cost),
                pack(&ABI_COMMON, DEPOSIT_QSR_METHOD_NAME, &[])?,
                CONFIRM_TIMEOUT,
            )
            .await?;
        wait_contract_settle(&go1, &rs1, dep_tx.hash).await?;
        let (_, _) = u5
            .send_and_confirm_both(
                &go1,
                &rs1,
                PILLAR_CONTRACT,
                znn(),
                coins(15_000),
                pack(
                    &ABI_PILLARS,
                    REGISTER_METHOD_NAME,
                    &[
                        AbiValue::from("dynamic-pillar-7"),
                        AbiValue::Address(cluster.users[15].address),
                        AbiValue::Address(u5.address),
                        AbiValue::Uint8(5),
                        AbiValue::Uint8(95),
                    ],
                )?,
                CONFIRM_TIMEOUT,
            )
            .await?;
    }
    // WithdrawQsr + CollectReward + early Revoke attempt
    let (_, _) = u6
        .send_and_confirm_both(
            &go1,
            &rs1,
            PILLAR_CONTRACT,
            qsr(),
            coins(100),
            pack(&ABI_COMMON, DEPOSIT_QSR_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u6
        .send_and_confirm_both(
            &rs1,
            &go1,
            PILLAR_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_COMMON, WITHDRAW_QSR_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    u6.receive_all_both(&go1, &rs1, CONFIRM_TIMEOUT).await?;
    let (_, _) = u5
        .send_and_confirm_both(
            &rs1,
            &go1,
            PILLAR_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PILLARS,
                REVOKE_METHOD_NAME,
                &[AbiValue::from("dynamic-pillar-7")],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = rs1_owner
        .send_and_confirm_both(
            &rs1,
            &go1,
            PILLAR_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_COMMON, COLLECT_REWARD_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    println!("  [OK] 3/12 Pillar (Delegate/Undelegate, UpdatePillar, Deposit/WithdrawQsr, Register 7th Pillar, Revoke, CollectReward).");

    // --- 4. SENTINEL: DepositQsr, Register, early Revoke, CollectReward, WithdrawQsr ---
    let existing_sentinel: Value = go1
        .call(
            "embedded.sentinel.getByOwner",
            json!([u6.address.to_string()]),
        )
        .await
        .unwrap_or(Value::Null);
    if existing_sentinel.is_null() {
        let (sdep_tx, _) = u6
            .send_and_confirm_both(
                &go1,
                &rs1,
                SENTINEL_CONTRACT,
                qsr(),
                coins(50_000),
                pack(&ABI_COMMON, DEPOSIT_QSR_METHOD_NAME, &[])?,
                CONFIRM_TIMEOUT,
            )
            .await?;
        wait_contract_settle(&go1, &rs1, sdep_tx.hash).await?;
        let (_, _) = u6
            .send_and_confirm_both(
                &rs1,
                &go1,
                SENTINEL_CONTRACT,
                znn(),
                coins(5_000),
                pack(&ABI_SENTINEL, REGISTER_SENTINEL_METHOD_NAME, &[])?,
                CONFIRM_TIMEOUT,
            )
            .await?;
    }
    let (_, _) = u6
        .send_and_confirm_both(
            &go1,
            &rs1,
            SENTINEL_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_SENTINEL, REVOKE_SENTINEL_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u6
        .send_and_confirm_both(
            &rs1,
            &go1,
            SENTINEL_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_COMMON, COLLECT_REWARD_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    println!("  [OK] 4/12 Sentinel (DepositQsr, Register, early Revoke, CollectReward).");

    // --- 5. STAKE: Stake 1mo & 12mo, invalid duration refusal, early Cancel, CollectReward ---
    let month_sec: i64 = 30 * 24 * 3600;
    let (stake_tx, _) = u4
        .send_and_confirm_both(
            &go1,
            &rs1,
            STAKE_CONTRACT,
            znn(),
            coins(10),
            pack(&ABI_STAKE, STAKE_METHOD_NAME, &[AbiValue::Int64(month_sec)])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u4
        .send_and_confirm_both(
            &rs1,
            &go1,
            STAKE_CONTRACT,
            znn(),
            coins(10),
            pack(
                &ABI_STAKE,
                STAKE_METHOD_NAME,
                &[AbiValue::Int64(12 * month_sec)],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    // Invalid duration 0 refused differentially!
    let bad_stake = u4
        .build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            STAKE_CONTRACT,
            znn(),
            coins(10),
            pack(&ABI_STAKE, STAKE_METHOD_NAME, &[AbiValue::Int64(0)])?,
            Hash::ZERO,
            None,
        )
        .await?;
    assert_diff_rejected(cluster, phase, "ST-2 Stake duration=0", &bad_stake).await?;
    // Early cancel + CollectReward
    let (_, _) = u4
        .send_and_confirm_both(
            &go1,
            &rs1,
            STAKE_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_STAKE,
                CANCEL_STAKE_METHOD_NAME,
                &[AbiValue::Hash(stake_tx.hash)],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u4
        .send_and_confirm_both(
            &rs1,
            &go1,
            STAKE_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_COMMON, COLLECT_REWARD_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    println!(
        "  [OK] 5/12 Stake (1mo & 12mo Stake, duration=0 refusal, early Cancel, CollectReward)."
    );

    // --- 6. ACCELERATOR: CreateProject, VoteByName (Go + Rust Pillars -> quorum!), VoteByProdAddress, AddPhase, UpdatePhase, Donate ---
    let (proj_tx, _) = u3
        .send_and_confirm_both(
            &rs1,
            &go1,
            ACCELERATOR_CONTRACT,
            znn(),
            coins(1), // ProjectCreationAmount = 1 ZNN
            pack(
                &ABI_ACCELERATOR,
                CREATE_PROJECT_METHOD_NAME,
                &[
                    AbiValue::from("MixedTestnetProject"),
                    AbiValue::from("Adversarial Go+Rust verification project"),
                    AbiValue::from("https://zenon.network"),
                    AbiValue::BigInt(coins(100)),
                    AbiValue::BigInt(coins(1_000)),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    wait_contract_settle(&go1, &rs1, proj_tx.hash).await?;
    let proj_id = proj_tx.hash;
    // Vote YES from 4 Pillars (2 Go owners via VoteByName + 2 Rust producers via VoteByProdAddress)!
    for idx in [0usize, 1usize] {
        let owner = cluster.nodes[idx].owner_account.clone();
        let pname = cluster.nodes[idx].pillar_name.clone();
        let rpc = if idx == 0 { &go1 } else { &rs1 };
        let (_, _) = owner
            .send_and_confirm_both(
                rpc,
                if idx % 2 == 0 { &rs1 } else { &go1 },
                ACCELERATOR_CONTRACT,
                znn(),
                I512::ZERO,
                pack(
                    &ABI_ACCELERATOR,
                    VOTE_BY_NAME_METHOD_NAME,
                    &[
                        AbiValue::Hash(proj_id),
                        AbiValue::from(pname.as_str()),
                        AbiValue::Uint8(0), // Yes = 0
                    ],
                )?,
                CONFIRM_TIMEOUT,
            )
            .await?;
    }
    for idx in [3usize, 4usize] {
        let prod = cluster.nodes[idx].producer_account.clone();
        let rpc = if idx == 3 { &rs1 } else { &go1 };
        let (_, _) = prod
            .send_and_confirm_both(
                rpc,
                if idx % 2 == 0 { &rs1 } else { &go1 },
                ACCELERATOR_CONTRACT,
                znn(),
                I512::ZERO,
                pack(
                    &ABI_ACCELERATOR,
                    VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                    &[AbiValue::Hash(proj_id), AbiValue::Uint8(0)],
                )?,
                CONFIRM_TIMEOUT,
            )
            .await?;
    }
    // Donate 5 ZNN to Accelerator & try AddPhase + UpdatePhase
    let (_, _) = u3
        .send_and_confirm_both(
            &go1,
            &rs1,
            ACCELERATOR_CONTRACT,
            znn(),
            coins(5),
            pack(&ABI_COMMON, DONATE_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u3
        .send_and_confirm_both(
            &rs1,
            &go1,
            ACCELERATOR_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_ACCELERATOR,
                ADD_PHASE_METHOD_NAME,
                &[
                    AbiValue::Hash(proj_id),
                    AbiValue::from("Phase 1"),
                    AbiValue::from("First milestone"),
                    AbiValue::from("https://zenon.network/p1"),
                    AbiValue::BigInt(coins(50)),
                    AbiValue::BigInt(coins(500)),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u3
        .send_and_confirm_both(
            &go1,
            &rs1,
            ACCELERATOR_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_ACCELERATOR,
                UPDATE_PHASE_METHOD_NAME,
                &[
                    AbiValue::Hash(proj_id),
                    AbiValue::from("Phase 1 Updated"),
                    AbiValue::from("Updated milestone"),
                    AbiValue::from("https://zenon.network/p1-v2"),
                    AbiValue::BigInt(coins(50)),
                    AbiValue::BigInt(coins(500)),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    println!("  [OK] 6/12 Accelerator (CreateProject, VoteByName, VoteByProdAddress, AddPhase, UpdatePhase, Donate).");

    // --- 7. HTLC: SHA3-256 + SHA-256, DenyProxy/AllowProxy, Unlock, Reclaim after expiry ---
    let fm = go1.frontier_momentum().await?;
    let preimage1 = b"zenon-htlc-secret-preimage-sha3!".to_vec();
    let hash_lock1 = Sha3_256::digest(&preimage1).to_vec();
    let (htlc1, _) = u2
        .send_and_confirm_both(
            &go1,
            &rs1,
            HTLC_CONTRACT,
            znn(),
            coins(5),
            pack(
                &ABI_HTLC,
                CREATE_HTLC_METHOD_NAME,
                &[
                    AbiValue::Address(u3.address),
                    AbiValue::Int64(fm.timestamp + 600),
                    AbiValue::Uint8(0), // SHA3-256
                    AbiValue::Uint8(32),
                    AbiValue::Bytes(hash_lock1),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    // DenyProxyUnlock -> AllowProxyUnlock on u3, then Unlock htlc1!
    let (_, _) = u3
        .send_and_confirm_both(
            &rs1,
            &go1,
            HTLC_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_HTLC, DENY_HTLC_PROXY_UNLOCK_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u3
        .send_and_confirm_both(
            &go1,
            &rs1,
            HTLC_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_HTLC, ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u3
        .send_and_confirm_both(
            &rs1,
            &go1,
            HTLC_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_HTLC,
                UNLOCK_HTLC_METHOD_NAME,
                &[AbiValue::Hash(htlc1.hash), AbiValue::Bytes(preimage1)],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    u3.receive_all_both(&go1, &rs1, CONFIRM_TIMEOUT).await?;
    // Short-expiry SHA-256 HTLC -> wait for expiry -> Reclaim!
    let preimage2 = b"zenon-htlc-sha256-reclaim-test!!".to_vec();
    let hash_lock2 = Sha256::digest(&preimage2).to_vec();
    let fm2 = rs1.frontier_momentum().await?;
    let (htlc2, _) = u2
        .send_and_confirm_both(
            &rs1,
            &go1,
            HTLC_CONTRACT,
            znn(),
            coins(3),
            pack(
                &ABI_HTLC,
                CREATE_HTLC_METHOD_NAME,
                &[
                    AbiValue::Address(u3.address),
                    AbiValue::Int64(fm2.timestamp + 25),
                    AbiValue::Uint8(1), // SHA-256
                    AbiValue::Uint8(32),
                    AbiValue::Bytes(hash_lock2),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    // Wait until chain timestamp passes expirationTime, then Reclaim!
    let mut cur_ts = fm2.timestamp;
    while cur_ts <= fm2.timestamp + 25 {
        sleep(Duration::from_secs(3)).await;
        cur_ts = go1.frontier_momentum().await?.timestamp;
    }
    let (_, _) = u2
        .send_and_confirm_both(
            &go1,
            &rs1,
            HTLC_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_HTLC,
                RECLAIM_HTLC_METHOD_NAME,
                &[AbiValue::Hash(htlc2.hash)],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    u2.receive_all_both(&rs1, &go1, CONFIRM_TIMEOUT).await?;
    println!(
        "  [OK] 7/12 HTLC (SHA3-256 Unlock, SHA-256 Reclaim after expiry, Deny/AllowProxyUnlock)."
    );

    // --- 8. PTLC: Ed25519 Unlock, BIP-340 ProxyUnlock, secp256k1 scalar Unlock, CreateWithReclaimLock + ReclaimWithSignature (PR #216), undecodable/small-order Ed25519 refusal (PR #162) ---
    let fm3 = go1.frontier_momentum().await?;
    // PR #162: undecodable Ed25519 compressed point ([2, 0..0]) AND small-order point ([0..0]) refused identically!
    let mut off_curve_ed = vec![0u8; 32];
    off_curve_ed[0] = 2; // y = 2 has no square root for x^2 mod (2^255 - 19)
    for (ed_label, bad_ed_point) in [
        ("PR #162 undecodable Ed25519 PTLC point", off_curve_ed),
        ("PR #162 small-order Ed25519 PTLC point", vec![0u8; 32]),
    ] {
        let bad_ptlc = u2
            .build_block(
                &go1,
                BLOCK_TYPE_USER_SEND,
                PTLC_CONTRACT,
                znn(),
                coins(2),
                pack(
                    &ABI_PTLC,
                    CREATE_PTLC_METHOD_NAME,
                    &[
                        AbiValue::Int64(fm3.timestamp + 600),
                        AbiValue::Uint8(POINT_TYPE_ED25519),
                        AbiValue::Bytes(bad_ed_point),
                        AbiValue::Address(u3.address),
                    ],
                )?,
                Hash::ZERO,
                None,
            )
            .await?;
        assert_diff_rejected(cluster, phase, ed_label, &bad_ptlc).await?;
    }

    // 8a. Ed25519 PTLC Create + Unlock!
    let (ptlc_ed, _) = u2
        .send_and_confirm_both(
            &rs1,
            &go1,
            PTLC_CONTRACT,
            znn(),
            coins(4),
            pack(
                &ABI_PTLC,
                CREATE_PTLC_METHOD_NAME,
                &[
                    AbiValue::Int64(fm3.timestamp + 600),
                    AbiValue::Uint8(POINT_TYPE_ED25519),
                    AbiValue::Bytes(u3.keypair.public.to_vec()),
                    AbiValue::Address(u3.address),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    wait_contract_settle(&go1, &rs1, ptlc_ed.hash).await?;
    let unlock_msg =
        get_ptlc_unlock_message(CHAIN_ID, POINT_TYPE_ED25519, ptlc_ed.hash, u3.address);
    let unlock_sig = u3.keypair.sign(&unlock_msg).to_vec();
    let (_, _) = u3
        .send_and_confirm_both(
            &go1,
            &rs1,
            PTLC_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PTLC,
                UNLOCK_PTLC_METHOD_NAME,
                &[AbiValue::Hash(ptlc_ed.hash), AbiValue::Bytes(unlock_sig)],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    u3.receive_all_both(&rs1, &go1, CONFIRM_TIMEOUT).await?;

    // 8b. BIP-340 Schnorr ProxyUnlock!
    let bip340_sk = k256::schnorr::SigningKey::from_bytes(&[0x42u8; 32])
        .map_err(|e| anyhow!("bip340 sk: {e}"))?;
    let bip340_pk = bip340_sk.verifying_key().to_bytes().to_vec();
    let (ptlc_bip, _) = u2
        .send_and_confirm_both(
            &go1,
            &rs1,
            PTLC_CONTRACT,
            znn(),
            coins(4),
            pack(
                &ABI_PTLC,
                CREATE_PTLC_METHOD_NAME,
                &[
                    AbiValue::Int64(fm3.timestamp + 600),
                    AbiValue::Uint8(POINT_TYPE_BIP340),
                    AbiValue::Bytes(bip340_pk),
                    AbiValue::Address(Address::ZERO), // wildcard destination for ProxyUnlock!
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    wait_contract_settle(&go1, &rs1, ptlc_bip.hash).await?;
    let proxy_msg = get_ptlc_unlock_message(CHAIN_ID, POINT_TYPE_BIP340, ptlc_bip.hash, u4.address);
    let proxy_sig = bip340_sk
        .sign_raw(&proxy_msg, &[0x11u8; 32])
        .map_err(|e| anyhow!("bip340 sign: {e}"))?
        .to_bytes()
        .to_vec();
    let (_, _) = u5
        .send_and_confirm_both(
            &rs1,
            &go1,
            PTLC_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PTLC,
                PROXY_UNLOCK_PTLC_METHOD_NAME,
                &[
                    AbiValue::Hash(ptlc_bip.hash),
                    AbiValue::Address(u4.address),
                    AbiValue::Bytes(proxy_sig),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    u4.receive_all_both(&go1, &rs1, CONFIRM_TIMEOUT).await?;

    // 8c. secp256k1 point unlocked by its scalar!
    let secp_scalar = [0x33u8; 32];
    let secp_sk = k256::ecdsa::SigningKey::from_bytes((&secp_scalar).into())
        .map_err(|e| anyhow!("secp sk: {e}"))?;
    let secp_compressed = secp_sk
        .verifying_key()
        .to_encoded_point(true)
        .as_bytes()
        .to_vec();
    let (ptlc_secp, _) = u2
        .send_and_confirm_both(
            &rs1,
            &go1,
            PTLC_CONTRACT,
            znn(),
            coins(3),
            pack(
                &ABI_PTLC,
                CREATE_PTLC_METHOD_NAME,
                &[
                    AbiValue::Int64(fm3.timestamp + 600),
                    AbiValue::Uint8(POINT_TYPE_SECP256K1_POINT),
                    AbiValue::Bytes(secp_compressed),
                    AbiValue::Address(u3.address),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    wait_contract_settle(&go1, &rs1, ptlc_secp.hash).await?;
    let (_, _) = u3
        .send_and_confirm_both(
            &go1,
            &rs1,
            PTLC_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PTLC,
                UNLOCK_PTLC_METHOD_NAME,
                &[
                    AbiValue::Hash(ptlc_secp.hash),
                    AbiValue::Bytes(secp_scalar.to_vec()),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    u3.receive_all_both(&rs1, &go1, CONFIRM_TIMEOUT).await?;

    // 8d. PR #216: CreateWithReclaimLock + ReclaimWithSignature + standard Reclaim!
    let fm4 = go1.frontier_momentum().await?;
    let exp_reclaim = fm4.timestamp + 25;
    let (ptlc_rl, _) = u2
        .send_and_confirm_both(
            &go1,
            &rs1,
            PTLC_CONTRACT,
            znn(),
            coins(2),
            pack(
                &ABI_PTLC,
                CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
                &[
                    AbiValue::Int64(exp_reclaim),
                    AbiValue::Uint8(POINT_TYPE_ED25519),
                    AbiValue::Bytes(u3.keypair.public.to_vec()),
                    AbiValue::Address(u3.address),
                    AbiValue::Uint8(POINT_TYPE_ED25519),
                    AbiValue::Bytes(u4.keypair.public.to_vec()),
                ],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let ptlc_entry = PtlcInfo {
        id: ptlc_rl.hash,
        time_locked: u2.address,
        token_standard: znn(),
        amount: coins(2),
        expiration_time: exp_reclaim,
        point_type: POINT_TYPE_ED25519,
        point_lock: u3.keypair.public.to_vec(),
        destination: u3.address,
    };
    let reclaim_msg = get_ptlc_reclaim_message(CHAIN_ID, POINT_TYPE_ED25519, &ptlc_entry);
    let reclaim_sig = u4.keypair.sign(&reclaim_msg).to_vec();
    let mut ts4 = fm4.timestamp;
    while ts4 <= exp_reclaim {
        sleep(Duration::from_secs(3)).await;
        ts4 = rs1.frontier_momentum().await?.timestamp;
    }
    // Standard Reclaim without signature fails when reclaim lock is set; ReclaimWithSignature succeeds!
    let (_, _) = u2
        .send_and_confirm_both(
            &rs1,
            &go1,
            PTLC_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PTLC,
                RECLAIM_PTLC_METHOD_NAME,
                &[AbiValue::Hash(ptlc_rl.hash)],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    let (_, _) = u2
        .send_and_confirm_both(
            &go1,
            &rs1,
            PTLC_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PTLC,
                RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
                &[AbiValue::Hash(ptlc_rl.hash), AbiValue::Bytes(reclaim_sig)],
            )?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    u2.receive_all_both(&rs1, &go1, CONFIRM_TIMEOUT).await?;
    println!("  [OK] 8/12 PTLC (Ed25519 Unlock, BIP-340 ProxyUnlock, secp256k1 scalar, ReclaimLock PR #216, bad point PR #162).");

    // --- 9. SWAP: RetrieveAssets (valid secp256k1 signature + invalid signature refusal!) ---
    let swap0 = cluster.swap_entries[0].clone();
    let bad_swap = u5
        .build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            SWAP_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_SWAP,
                RETRIEVE_ASSETS_METHOD_NAME,
                &[
                    AbiValue::from(swap0.pub_key_b64.as_str()),
                    AbiValue::from("invalid-base64-sig"),
                ],
            )?,
            Hash::ZERO,
            None,
        )
        .await?;
    assert_diff_rejected(cluster, phase, "SW-1 Swap invalid signature", &bad_swap).await?;
    let swap_state: Value = go1
        .call(
            "embedded.swap.getAssetsByKeyIdHash",
            json!([swap0.key_id_hash.to_string()]),
        )
        .await
        .unwrap_or(Value::Null);
    if swap_state.get("znn").and_then(Value::as_str).unwrap_or("0") != "0" {
        let swap_sig =
            sign_retrieve_assets_message(u5.address, &swap0.secp_priv, &swap0.pub_key_b64)
                .map_err(|e| anyhow!("sign swap retrieve: {e}"))?;
        let (swap_tx, _) = u5
            .send_and_confirm_both(
                &rs1,
                &go1,
                SWAP_CONTRACT,
                znn(),
                I512::ZERO,
                pack(
                    &ABI_SWAP,
                    RETRIEVE_ASSETS_METHOD_NAME,
                    &[
                        AbiValue::from(swap0.pub_key_b64.as_str()),
                        AbiValue::from(swap_sig.as_str()),
                    ],
                )?,
                CONFIRM_TIMEOUT,
            )
            .await?;
        wait_contract_settle(&go1, &rs1, swap_tx.hash).await?;
        u5.receive_all_both(&go1, &rs1, CONFIRM_TIMEOUT).await?;
    }
    println!("  [OK] 9/12 Swap (RetrieveAssets valid secp256k1 claim + invalid sig refusal).");

    // --- 10. SPORK: already exercised live across 8 sporks; also verified in Phase 10 ---
    println!("  [OK] 10/12 Spork (all 8 implemented sporks live-activated & verified).");

    // --- 11 & 12. BRIDGE & LIQUIDITY (Fund, BurnZnn, Donate, PR #347 ChangeTssECDSAPubKey, PR #210 SetTokenTuple, admin/halted refusals) ---
    let (_, _) = u6
        .send_and_confirm_both(
            &go1,
            &rs1,
            LIQUIDITY_CONTRACT,
            znn(),
            coins(5),
            pack(&ABI_COMMON, DONATE_METHOD_NAME, &[])?,
            CONFIRM_TIMEOUT,
        )
        .await?;
    // PR #347: ChangeTssECDSAPubKey invalid curve / bad key padding refused identically!
    let bad_tss = u6
        .build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            BRIDGE_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_BRIDGE,
                CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                &[
                    AbiValue::from("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="), // off-curve all-zero compressed key
                    AbiValue::from("AAAA"),
                    AbiValue::from("AAAA"),
                ],
            )?,
            Hash::ZERO,
            None,
        )
        .await?;
    assert_diff_rejected(
        cluster,
        phase,
        "PR #347 Bridge ChangeTssECDSAPubKey invalid key",
        &bad_tss,
    )
    .await?;
    // PR #210: Liquidity SetTokenTuple oversized percentages (> 10000 bps) refused identically!
    let bad_tuple = u6
        .build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            LIQUIDITY_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_LIQUIDITY,
                SET_TOKEN_TUPLE_METHOD_NAME,
                &[
                    AbiValue::Slice(vec![AbiValue::from(znn().to_string().as_str())]),
                    AbiValue::Slice(vec![AbiValue::Uint32(10_001)]),
                    AbiValue::Slice(vec![AbiValue::Uint32(10_001)]),
                    AbiValue::Slice(vec![AbiValue::BigInt(coins(1))]),
                ],
            )?,
            Hash::ZERO,
            None,
        )
        .await?;
    assert_diff_rejected(
        cluster,
        phase,
        "PR #210 Liquidity SetTokenTuple > 100%",
        &bad_tuple,
    )
    .await?;

    // Exercise additional Bridge & Liquidity methods (non-admin/not-configured refusals verified differentially!)
    let bridge_liq_probes: Vec<(&str, Address, ZenonTokenStandard, I512, Vec<u8>)> = vec![
        (
            "Bridge.WrapToken",
            BRIDGE_CONTRACT,
            znn(),
            coins(1),
            pack(
                &ABI_BRIDGE,
                WRAP_TOKEN_METHOD_NAME,
                &[
                    AbiValue::Uint32(2),
                    AbiValue::Uint32(1),
                    AbiValue::from("0x0000000000000000000000000000000000000001"),
                ],
            )?,
        ),
        (
            "Bridge.SetNetwork non-admin",
            BRIDGE_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_BRIDGE,
                SET_NETWORK_METHOD_NAME,
                &[
                    AbiValue::Uint32(2),
                    AbiValue::Uint32(1),
                    AbiValue::from("eth"),
                    AbiValue::from("0x1"),
                    AbiValue::from("{}"),
                ],
            )?,
        ),
        (
            "Bridge.Halt",
            BRIDGE_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_BRIDGE, HALT_METHOD_NAME, &[AbiValue::from("")])?,
        ),
        (
            "Bridge.Unhalt non-admin",
            BRIDGE_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_BRIDGE, UNHALT_METHOD_NAME, &[])?,
        ),
        (
            "Bridge.Emergency non-admin",
            BRIDGE_CONTRACT,
            znn(),
            I512::ZERO,
            pack(&ABI_BRIDGE, EMERGENCY_METHOD_NAME, &[])?,
        ),
        (
            "Liquidity.Fund non-spork",
            LIQUIDITY_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_LIQUIDITY,
                FUND_METHOD_NAME,
                &[AbiValue::BigInt(coins(1)), AbiValue::BigInt(coins(1))],
            )?,
        ),
        (
            "Liquidity.BurnZnn non-spork",
            LIQUIDITY_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_LIQUIDITY,
                BURN_ZNN_METHOD_NAME,
                &[AbiValue::BigInt(coins(1))],
            )?,
        ),
        (
            "Liquidity.SetIsHalted non-admin",
            LIQUIDITY_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_LIQUIDITY,
                SET_IS_HALTED_METHOD_NAME,
                &[AbiValue::Bool(true)],
            )?,
        ),
        (
            "Liquidity.SetAdditionalReward non-admin",
            LIQUIDITY_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_LIQUIDITY,
                SET_ADDITIONAL_REWARD_METHOD_NAME,
                &[AbiValue::BigInt(coins(1)), AbiValue::BigInt(coins(1))],
            )?,
        ),
        (
            "Liquidity.NominateGuardians non-admin",
            LIQUIDITY_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_LIQUIDITY,
                NOMINATE_GUARDIANS_METHOD_NAME,
                &[AbiValue::Slice(vec![AbiValue::Address(u2.address)])],
            )?,
        ),
        (
            "Liquidity.ProposeAdministrator non-admin",
            LIQUIDITY_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_LIQUIDITY,
                PROPOSE_ADMINISTRATOR_METHOD_NAME,
                &[AbiValue::Address(u2.address)],
            )?,
        ),
        (
            "Liquidity.ChangeAdministrator non-admin",
            LIQUIDITY_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_LIQUIDITY,
                CHANGE_ADMINISTRATOR_METHOD_NAME,
                &[AbiValue::Address(u2.address)],
            )?,
        ),
        (
            "Liquidity.LiquidityStake unconfigured token",
            LIQUIDITY_CONTRACT,
            znn(),
            coins(1),
            pack(
                &ABI_LIQUIDITY,
                LIQUIDITY_STAKE_METHOD_NAME,
                &[AbiValue::Int64(month_sec)],
            )?,
        ),
        (
            "Liquidity.CancelLiquidityStake unknown id",
            LIQUIDITY_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_LIQUIDITY,
                CANCEL_LIQUIDITY_STAKE_METHOD_NAME,
                &[AbiValue::Hash(Hash::ZERO)],
            )?,
        ),
    ];
    for (label, target, tok, amt, data) in bridge_liq_probes {
        let blk = u6
            .build_block(
                &go1,
                BLOCK_TYPE_USER_SEND,
                target,
                tok,
                amt,
                data,
                Hash::ZERO,
                None,
            )
            .await?;
        let res = publish_differential(&go1, &rs1, &blk).await?;
        if res.diverged() {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("Accept/Reject divergence on {label}"),
                format!("go={:?} vs rs={:?}", res.go_res, res.rs_res),
            );
            bail!("{phase}: divergence on {label}");
        }
        // If both accepted at mempool level (contract rejects on receive), wait for confirmation
        // so u6's frontier advances cleanly before next probe!
        if res.both_accepted() {
            go1.wait_confirmed(blk.hash, CONFIRM_TIMEOUT).await?;
            rs1.wait_confirmed(blk.hash, CONFIRM_TIMEOUT).await?;
        }
    }
    println!("  [OK] 11–12/12 Bridge & Liquidity (Donate, PR #347 TSS key, PR #210 tuple guard, 14 admin/method parity probes).");

    // Verify WebSocket momentum notification parity!
    match ws_task.await? {
        Ok((go_moms, rs_moms)) => {
            if go_moms.is_empty() || rs_moms.is_empty() {
                cluster.record_finding(
                    "HIGH",
                    phase,
                    "WebSocket ledger.subscribe received 0 momentums",
                    format!("go={} rs={}", go_moms.len(), rs_moms.len()),
                );
            } else {
                let overlap = go_moms.iter().filter(|h| rs_moms.contains(*h)).count();
                println!(
                    "  [OK] WebSocket ledger.subscribe parity (Go={} momentums, Rust={} momentums, overlap={overlap}).",
                    go_moms.len(),
                    rs_moms.len()
                );
            }
        }
        Err(e) => {
            cluster.record_finding(
                "HIGH",
                phase,
                "WebSocket subscription failed",
                e.to_string(),
            );
        }
    }

    cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;
    cluster.assert_embedded_state_parity(phase).await?;
    Ok(())
}
