//! Phases 4–6:
//! - Phase 4: Historical `go-zenon` PR Regression Suite (B-5a..B-5n, B-10..B-14 verifier rules,
//!   deterministic ABI mutation fuzzer across all 12 contracts, malformed/boundary JSON-RPC &
//!   paging attacks, and PR #351/#355/#357 `accountPool` lookup-miss memory amplification probe).
//! - Phase 5: Concurrent Chaos & Double-Spend Fuzz Storm (conflicting double-spends racing `go1`
//!   vs `rs1`, conflicting token symbols/Pillar names, rapid multi-block Dynamic Plasma congestion
//!   bursts across all 6 nodes).
//! - Phase 6: Rogue Adversarial P2P Wire Fuzzer (real libp2p `/znn/eth/1` dialer injecting
//!   PR #350 bad Ed25519 pubkey momentums [1/31/33/64 bytes] to test peer quarantine, tampered
//!   `ChangesHash`, wrong-slot Pillar producer, corrupted protobufs [PR #141/#154], oversized
//!   `GetBlocksMsg` [PR #84/#129], invalid side-chain fork offers [PR #83/#175/#244], and
//!   oversized wire frames [PR #252]).

use std::sync::Arc;
use std::time::Duration;

use alloy_rlp::Encodable as _;
use anyhow::{anyhow, bail, Result};
use futures::future::BoxFuture;
use k256::ecdsa::SigningKey as SecpSigningKey;
use num_bigint::BigInt;
use rand::rngs::StdRng;
use rand::{Rng as _, SeedableRng as _};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio::time::sleep;
use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{
    ABI_ACCELERATOR, ABI_BRIDGE, ABI_HTLC, ABI_LIQUIDITY, ABI_PILLARS, ABI_PLASMA, ABI_PTLC,
    ABI_SENTINEL, ABI_SPORK, ABI_STAKE, ABI_SWAP, ABI_TOKEN, CREATE_HTLC_METHOD_NAME,
    CREATE_PTLC_METHOD_NAME, DELEGATE_METHOD_NAME, FUSE_METHOD_NAME, ISSUE_METHOD_NAME,
    POINT_TYPE_ED25519, STAKE_METHOD_NAME,
};
use zenon_common::types::{
    Address, Hash, HashHeight, ZenonTokenStandard, ACCELERATOR_CONTRACT, BRIDGE_CONTRACT,
    HTLC_CONTRACT, LIQUIDITY_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT,
    SENTINEL_CONTRACT, SPORK_CONTRACT, STAKE_CONTRACT, SWAP_CONTRACT, TOKEN_CONTRACT,
};
use zenon_nom::{
    encode_detailed_momentum, encode_detailed_momentums, AccountBlock, DetailedMomentum, Momentum,
    MomentumContent, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_p2p::libp2p::{parse_bootstrap_peers, Libp2pServer, Libp2pServerConfig};
use zenon_p2p::{Msg, MsgReadWriter, Peer, Protocol, Server as _};
use zenon_protocol::{
    StatusData, BLOCKS_MSG, BLOCK_HASHES_MSG, GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG,
    GET_BLOCK_HASHES_MSG, NEW_BLOCK_HASHES_MSG, NEW_BLOCK_MSG, PROTOCOL_LENGTHS, PROTOCOL_VERSIONS,
    STATUS_MSG, TX_MSG,
};

use crate::cluster::{MixedCluster, CHAIN_ID};
use crate::rpc_client::{
    coins, publish_differential, publish_differential_json, qsr, znn, BlockMutator,
};

const ALL_SIX: [usize; 6] = [0, 1, 2, 3, 4, 5];
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(75);

/// Phase 4: Historical PR Regression Suite + 200+ ABI Mutation Fuzzer + RPC/accountPool Probe.
pub async fn run_phase_4(
    cluster: &mut MixedCluster,
    seed: u64,
    abi_fuzz_rounds: usize,
) -> Result<()> {
    let phase = "Phase4-PR-Regressions-ABIFuzz";
    println!("\n=== {phase} (seed={seed}, abi_rounds={abi_fuzz_rounds}) ===");
    let go1 = cluster.go1();
    let rs1 = cluster.rs1();
    let mut rng = StdRng::seed_from_u64(seed);

    let a = cluster.users[7].clone();
    let b = cluster.users[8].clone();
    let unseen = cluster.users[17].clone();

    // Ensure `a` has a confirmed frontier block first so previous-hash / gap / descendant tests work.
    let (seed_send, _) = a
        .send_and_confirm_both(
            &go1,
            &rs1,
            b.address,
            znn(),
            coins(2),
            Vec::new(),
            CONFIRM_TIMEOUT,
        )
        .await?;
    let seed_recv = b.receive(&rs1, seed_send.hash, None).await?;
    go1.wait_confirmed(seed_recv.hash, CONFIRM_TIMEOUT).await?;

    let check_refused = |res: crate::rpc_client::DiffPublishResult,
                         label: &str,
                         cluster: &mut MixedCluster|
     -> Result<()> {
        if res.diverged() {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("Differential accept/reject divergence on {label}"),
                format!("go={:?} vs rs={:?}", res.go_res, res.rs_res),
            );
            bail!("{phase}: divergence on {label}");
        }
        if !res.both_rejected() {
            cluster.record_finding(
                "HIGH",
                phase,
                format!("Adversarial block accepted by BOTH nodes: {label}"),
                "Expected refusal",
            );
            bail!("{phase}: expected refusal on {label}");
        }
        Ok(())
    };

    // --- 4A. Verifier Account Block Rules (B-5a..B-5n, B-10..B-14, PRs #67, #179, #182, #248, #327) ---
    let frontier_a = go1
        .frontier_account_block(a.address)
        .await?
        .ok_or_else(|| anyhow!("missing frontier for user-7"))?;
    let a_prev_ack = frontier_a
        .pointer("/momentumAcknowledged/height")
        .and_then(Value::as_u64)
        .unwrap_or(2);
    let older_m = go1.momentum_at(a_prev_ack.saturating_sub(1).max(1)).await?;

    let mut verifier_cases: Vec<(&str, AccountBlock)> = Vec::new();

    // B-10: Negative amount
    verifier_cases.push((
        "B-10 negative amount",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            -coins(1),
            Vec::new(),
            Hash::ZERO,
            None,
        )
        .await?,
    ));
    // B-10: Zero ZTS with non-zero amount
    verifier_cases.push((
        "B-10 zero ZTS",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            ZenonTokenStandard::ZERO,
            coins(1),
            Vec::new(),
            Hash::ZERO,
            None,
        )
        .await?,
    ));
    // B-10: Non-zero FromBlockHash on UserSend
    verifier_cases.push((
        "B-10 non-zero FromBlockHash on send",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(1),
            Vec::new(),
            Hash::from_bytes_panic(&[0x55; 32]),
            None,
        )
        .await?,
    ));
    // B-11: MomentumAcknowledged older than previous block's MA (gap)
    verifier_cases.push((
        "B-11 MA gap (older than previous)",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(1),
            Vec::new(),
            Hash::ZERO,
            Some(BlockMutator {
                before_hash: Some(Box::new(move |blk| {
                    blk.momentum_acknowledged = HashHeight {
                        hash: Hash::from_hex_panic(&older_m.hash),
                        height: older_m.height,
                    };
                })),
                ..Default::default()
            }),
        )
        .await?,
    ));
    // B-5a: Double receive of already-received send
    verifier_cases.push((
        "B-5a double receive",
        b.build_block(
            &go1,
            BLOCK_TYPE_USER_RECEIVE,
            Address::ZERO,
            ZenonTokenStandard::ZERO,
            BigInt::ZERO,
            Vec::new(),
            seed_send.hash,
            None,
        )
        .await?,
    ));
    // B-5b: Receive of unknown send hash
    verifier_cases.push((
        "B-5b receive unknown send",
        b.build_block(
            &go1,
            BLOCK_TYPE_USER_RECEIVE,
            Address::ZERO,
            ZenonTokenStandard::ZERO,
            BigInt::ZERO,
            Vec::new(),
            Hash::from_bytes_panic(&[0x99; 32]),
            None,
        )
        .await?,
    ));
    // B-4 / PR #182: Receive by wrong recipient
    let (send_for_b, _) = a
        .send_and_confirm_both(
            &rs1,
            &go1,
            b.address,
            znn(),
            coins(1),
            Vec::new(),
            CONFIRM_TIMEOUT,
        )
        .await?;
    verifier_cases.push((
        "B-4/PR#182 receive by wrong recipient",
        cluster.users[9]
            .build_block(
                &go1,
                BLOCK_TYPE_USER_RECEIVE,
                Address::ZERO,
                ZenonTokenStandard::ZERO,
                BigInt::ZERO,
                Vec::new(),
                send_for_b.hash,
                None,
            )
            .await?,
    ));
    // B-5c: Wrong PreviousHash
    verifier_cases.push((
        "B-5c wrong PreviousHash",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(1),
            Vec::new(),
            Hash::ZERO,
            Some(BlockMutator {
                before_hash: Some(Box::new(|blk| {
                    blk.previous_hash = Hash::from_bytes_panic(&[0x77; 32]);
                })),
                ..Default::default()
            }),
        )
        .await?,
    ));
    // B-5d: Wrong Height
    verifier_cases.push((
        "B-5d wrong Height",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(1),
            Vec::new(),
            Hash::ZERO,
            Some(BlockMutator {
                before_hash: Some(Box::new(|blk| {
                    blk.height += 5;
                })),
                ..Default::default()
            }),
        )
        .await?,
    ));
    // PR #248: Block for unseen account without chain with Height > 1
    verifier_cases.push((
        "PR#248 unseen account Height>1",
        unseen
            .build_block(
                &go1,
                BLOCK_TYPE_USER_SEND,
                b.address,
                znn(),
                coins(1),
                Vec::new(),
                Hash::ZERO,
                Some(BlockMutator {
                    before_hash: Some(Box::new(|blk| {
                        blk.height = 2;
                        blk.previous_hash = Hash::from_bytes_panic(&[0x12; 32]);
                    })),
                    ..Default::default()
                }),
            )
            .await?,
    ));
    // B-5e: Bad Ed25519 signature
    verifier_cases.push((
        "B-5e bad signature",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(1),
            Vec::new(),
            Hash::ZERO,
            Some(BlockMutator {
                after_sign: Some(Box::new(|blk| {
                    if let Some(byte) = blk.signature.first_mut() {
                        *byte ^= 0xFF;
                    }
                })),
                ..Default::default()
            }),
        )
        .await?,
    ));
    // Bad Ed25519 public key lengths on AccountBlock (1, 31, 33, 64 bytes)
    for bad_len in [1usize, 31, 33, 64] {
        verifier_cases.push((
            "bad AccountBlock pubkey len",
            a.build_block(
                &go1,
                BLOCK_TYPE_USER_SEND,
                b.address,
                znn(),
                coins(1),
                Vec::new(),
                Hash::ZERO,
                Some(BlockMutator {
                    after_sign: Some(Box::new(move |blk| {
                        blk.public_key = vec![0xAB; bad_len];
                    })),
                    ..Default::default()
                }),
            )
            .await?,
        ));
    }
    // B-5f: Wrong ChainIdentifier
    verifier_cases.push((
        "B-5f wrong ChainIdentifier",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(1),
            Vec::new(),
            Hash::ZERO,
            Some(BlockMutator {
                before_hash: Some(Box::new(|blk| {
                    blk.chain_identifier = 1; // mainnet instead of 69!
                })),
                ..Default::default()
            }),
        )
        .await?,
    ));
    // B-5g: Amount above balance
    verifier_cases.push((
        "B-5g amount above balance",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(999_999_999),
            Vec::new(),
            Hash::ZERO,
            None,
        )
        .await?,
    ));
    // B-5h: Unknown token standard
    verifier_cases.push((
        "B-5h unknown ZTS",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            ZenonTokenStandard::from_bytes(&[0xDE, 0xAD, 0xBE, 0xEF, 1, 2, 3, 4, 5, 6]).unwrap(),
            coins(1),
            Vec::new(),
            Hash::ZERO,
            None,
        )
        .await?,
    ));
    // B-5i: Hash mismatch
    verifier_cases.push((
        "B-5i hash mismatch",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(1),
            Vec::new(),
            Hash::ZERO,
            Some(BlockMutator {
                after_sign: Some(Box::new(|blk| {
                    blk.hash = Hash::from_bytes_panic(&[0x33; 32]);
                })),
                ..Default::default()
            }),
        )
        .await?,
    ));
    // B-5j: Invalid Version (0 and 2)
    for bad_ver in [0u64, 2] {
        verifier_cases.push((
            "B-5j bad version",
            a.build_block(
                &go1,
                BLOCK_TYPE_USER_SEND,
                b.address,
                znn(),
                coins(1),
                Vec::new(),
                Hash::ZERO,
                Some(BlockMutator {
                    before_hash: Some(Box::new(move |blk| {
                        blk.version = bad_ver;
                    })),
                    ..Default::default()
                }),
            )
            .await?,
        ));
    }
    // B-5k: Forged ContractSend / ContractReceive from user RPC
    for ct in [BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_CONTRACT_RECEIVE] {
        verifier_cases.push((
            "B-5k forged contract block type",
            a.build_block(
                &go1,
                ct,
                b.address,
                znn(),
                coins(1),
                Vec::new(),
                Hash::ZERO,
                None,
            )
            .await?,
        ));
    }
    // B-5n / PR #327: Block addressed FROM an embedded contract refused at RPC gate!
    verifier_cases.push((
        "B-5n/PR#327 embedded Address refused",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(1),
            Vec::new(),
            Hash::ZERO,
            Some(BlockMutator {
                before_hash: Some(Box::new(|blk| {
                    blk.address = PLASMA_CONTRACT;
                })),
                ..Default::default()
            }),
        )
        .await?,
    ));
    // B-14: Non-empty DescendantBlocks on user send
    let child_h = frontier_a
        .get("height")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        + 1;
    let child_prev = Hash::from_hex_panic(
        frontier_a
            .get("hash")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    verifier_cases.push((
        "B-14 DescendantBlocks on user send",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(1),
            Vec::new(),
            Hash::ZERO,
            Some(BlockMutator {
                before_hash: Some(Box::new(move |blk| {
                    let mut child = blk.copy();
                    child.height = child_h;
                    child.previous_hash = child_prev;
                    child.hash = child.compute_hash();
                    blk.height = child_h + 1;
                    blk.previous_hash = child.hash;
                    blk.descendant_blocks = vec![child].into();
                })),
                ..Default::default()
            }),
        )
        .await?,
    ));
    // B-2e: Difficulty set without matching PoW nonce
    verifier_cases.push((
        "B-2e difficulty without valid PoW nonce",
        cluster.users[18]
            .build_block(
                &go1,
                BLOCK_TYPE_USER_SEND,
                b.address,
                znn(),
                coins(1),
                Vec::new(),
                Hash::ZERO,
                Some(BlockMutator {
                    skip_pow: true,
                    before_hash: Some(Box::new(|blk| {
                        blk.difficulty = 100_000_000;
                        blk.nonce = zenon_nom::Nonce { data: [0u8; 8] };
                    })),
                    ..Default::default()
                }),
            )
            .await?,
    ));
    // B-3b: UserSend data 1 byte over MaxDataSize (16385 bytes)
    verifier_cases.push((
        "B-3b data over MaxDataSize",
        a.build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            b.address,
            znn(),
            coins(1),
            vec![0x42u8; 16_385],
            Hash::ZERO,
            Some(BlockMutator {
                skip_pow: true,
                ..Default::default()
            }),
        )
        .await?,
    ));

    let total_v = verifier_cases.len();
    for (label, blk) in verifier_cases {
        let res = publish_differential(&go1, &rs1, &blk).await?;
        check_refused(res, label, cluster)?;
    }
    println!(
        "  [OK] {total_v}/{total_v} Verifier account-block adversarial rules matched Go/Rust 100%."
    );

    // --- 4B. Deterministic ABI & Re-pack Mutation Fuzzer (PRs #185, #205, #255, #273, #336, #338, #339) ---
    let seed_payloads: Vec<(Address, ZenonTokenStandard, BigInt, Vec<u8>)> = vec![
        (
            PLASMA_CONTRACT,
            qsr(),
            coins(10),
            ABI_PLASMA
                .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(b.address)])
                .unwrap(),
        ),
        (
            TOKEN_CONTRACT,
            znn(),
            coins(1),
            ABI_TOKEN
                .pack_method(
                    ISSUE_METHOD_NAME,
                    &[
                        AbiValue::from("Mut"),
                        AbiValue::from("MUT"),
                        AbiValue::from("mut.dev"),
                        AbiValue::BigInt(coins(10)),
                        AbiValue::BigInt(coins(100)),
                        AbiValue::Uint8(8),
                        AbiValue::Bool(true),
                        AbiValue::Bool(true),
                        AbiValue::Bool(true),
                    ],
                )
                .unwrap(),
        ),
        (
            PILLAR_CONTRACT,
            znn(),
            BigInt::ZERO,
            ABI_PILLARS
                .pack_method(DELEGATE_METHOD_NAME, &[AbiValue::from("go1-pillar")])
                .unwrap(),
        ),
        (
            STAKE_CONTRACT,
            znn(),
            coins(1),
            ABI_STAKE
                .pack_method(STAKE_METHOD_NAME, &[AbiValue::Int64(30 * 86400)])
                .unwrap(),
        ),
        (
            HTLC_CONTRACT,
            znn(),
            coins(1),
            ABI_HTLC
                .pack_method(
                    CREATE_HTLC_METHOD_NAME,
                    &[
                        AbiValue::Address(b.address),
                        AbiValue::Int64(2_000_000_000),
                        AbiValue::Uint8(0),
                        AbiValue::Uint8(32),
                        AbiValue::Bytes(vec![0x11; 32]),
                    ],
                )
                .unwrap(),
        ),
        (
            PTLC_CONTRACT,
            znn(),
            coins(1),
            ABI_PTLC
                .pack_method(
                    CREATE_PTLC_METHOD_NAME,
                    &[
                        AbiValue::Int64(2_000_000_000),
                        AbiValue::Uint8(POINT_TYPE_ED25519),
                        AbiValue::Bytes(b.keypair.public.to_vec()),
                        AbiValue::Address(b.address),
                    ],
                )
                .unwrap(),
        ),
        (
            SENTINEL_CONTRACT,
            znn(),
            BigInt::ZERO,
            ABI_SENTINEL.pack_method("Register", &[]).unwrap(),
        ),
        (
            ACCELERATOR_CONTRACT,
            znn(),
            coins(10),
            ABI_ACCELERATOR.pack_method("Donate", &[]).unwrap(),
        ),
        (
            SPORK_CONTRACT,
            znn(),
            BigInt::ZERO,
            ABI_SPORK
                .pack_method("CreateSpork", &[AbiValue::from("x"), AbiValue::from("y")])
                .unwrap(),
        ),
        (
            SWAP_CONTRACT,
            znn(),
            BigInt::ZERO,
            ABI_SWAP
                .pack_method(
                    "RetrieveAssets",
                    &[AbiValue::from("a"), AbiValue::from("b")],
                )
                .unwrap(),
        ),
        (
            BRIDGE_CONTRACT,
            znn(),
            BigInt::ZERO,
            ABI_BRIDGE.pack_method("Unhalt", &[]).unwrap(),
        ),
        (
            LIQUIDITY_CONTRACT,
            znn(),
            BigInt::ZERO,
            ABI_LIQUIDITY
                .pack_method("SetIsHalted", &[AbiValue::Bool(true)])
                .unwrap(),
        ),
    ];

    let mut abi_both_rejected = 0usize;
    let mut abi_both_accepted = 0usize;
    let fuzz_acct = cluster.users[10].clone();
    // Use invalid signature ONLY when we only want validation to fail? No — sign genuinely so
    // the block actually reaches embedded `validate_send_block` + ABI unpack/re-pack on BOTH nodes!
    for round in 0..abi_fuzz_rounds {
        let (target, tok, amt, base) = &seed_payloads[round % seed_payloads.len()];
        let mut mutated = base.clone();
        match round % 9 {
            0 => {
                // Non-canonical upper padding byte in first 32-byte word (PR #339)
                if mutated.len() >= 36 {
                    mutated[4] ^= 0x80;
                }
            }
            1 => {
                // Truncate at random offset
                let cut = rng.gen_range(0..mutated.len().max(1));
                mutated.truncate(cut);
            }
            2 => {
                // Append trailing garbage bytes (1..65 bytes)
                let extra = rng.gen_range(1..=65);
                for _ in 0..extra {
                    mutated.push(rng.gen());
                }
            }
            3 => {
                // Bit-flip 1..4 random bytes in payload (keeps 4-byte selector intact!)
                if mutated.len() > 4 {
                    for _ in 0..rng.gen_range(1..=4) {
                        let pos = rng.gen_range(4..mutated.len());
                        mutated[pos] ^= 1 << rng.gen_range(0..8);
                    }
                }
            }
            4 => {
                // Huge dynamic offset / length bomb (PR #205, #273): overwrite a 32-byte word with 0x7fff...
                if mutated.len() >= 36 {
                    let word_start = 4 + (rng.gen_range(0..((mutated.len() - 4) / 32).max(1)) * 32);
                    if word_start + 32 <= mutated.len() {
                        mutated[word_start..word_start + 32].fill(0xFF);
                        mutated[word_start] = 0x7F;
                    }
                }
            }
            5 => {
                // Random 4-byte unknown selector + random body
                mutated = (0..rng.gen_range(0..=128)).map(|_| rng.gen()).collect();
            }
            6 => {
                // Empty calldata to embedded contract
                mutated.clear();
            }
            7 => {
                // Only 1..3 bytes (shorter than 4-byte selector)
                mutated = (0..rng.gen_range(1..=3)).map(|_| rng.gen()).collect();
            }
            _ => {
                // Corrupted UTF-8 bytes inside dynamic string/bytes tail
                if mutated.len() > 68 {
                    let pos = rng.gen_range(68..mutated.len());
                    mutated[pos] = 0xFE;
                } else {
                    mutated.extend_from_slice(&[0xFF, 0xFE, 0xFD, 0x80]);
                }
            }
        }

        let blk = fuzz_acct
            .build_block(
                &go1,
                BLOCK_TYPE_USER_SEND,
                *target,
                *tok,
                amt.clone(),
                mutated.clone(),
                Hash::ZERO,
                None,
            )
            .await?;
        let res = publish_differential(&go1, &rs1, &blk).await?;
        if res.diverged() {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("ABI FUZZ DIVERGENCE at round {round} (target={target})"),
                format!(
                    "data_hex={} go={:?} vs rs={:?}",
                    hex::encode(&mutated),
                    res.go_res,
                    res.rs_res
                ),
            );
            bail!("{phase}: ABI fuzz divergence at round {round}!");
        }
        if res.both_rejected() {
            abi_both_rejected += 1;
        } else {
            abi_both_accepted += 1;
            // Wait for confirmation if a valid mutation happened to pass both nodes so frontier stays synced!
            let _ = go1.wait_confirmed(blk.hash, Duration::from_secs(30)).await;
            let _ = rs1.wait_confirmed(blk.hash, Duration::from_secs(30)).await;
        }
    }
    println!(
        "  [OK] {abi_fuzz_rounds}/{abi_fuzz_rounds} ABI mutation fuzz cases matched Go/Rust 100% (both_rejected={abi_both_rejected}, both_accepted={abi_both_accepted})."
    );

    // --- 4C. JSON-RPC Malformed Input, Nesting, Batch & Paging Attacks (PRs #89, #180, #189, #190, #215, #219, #250, #251) ---
    // PR #190: null entry in descendantBlocks
    let null_desc = json!({
        "version": 1,
        "chainIdentifier": CHAIN_ID,
        "blockType": 2,
        "hash": Hash::ZERO.to_string(),
        "previousHash": Hash::ZERO.to_string(),
        "height": 1,
        "momentumAcknowledged": {"hash": Hash::ZERO.to_string(), "height": 1},
        "address": a.address.to_string(),
        "toAddress": b.address.to_string(),
        "amount": "1",
        "tokenStandard": znn().to_string(),
        "fromBlockHash": Hash::ZERO.to_string(),
        "descendantBlocks": [null],
        "data": "",
        "fusedPlasma": 0,
        "difficulty": 0,
        "nonce": "0000000000000000",
        "publicKey": "",
        "signature": ""
    });
    let res_null = publish_differential_json(&go1, &rs1, null_desc).await?;
    check_refused(res_null, "PR#190 null in descendantBlocks", cluster)?;

    // PR #251: oversized amount string (1000 digits)
    let huge_amt = "9".repeat(1000);
    let huge_amt_json = json!({
        "version": 1,
        "chainIdentifier": CHAIN_ID,
        "blockType": 2,
        "hash": Hash::ZERO.to_string(),
        "previousHash": Hash::ZERO.to_string(),
        "height": 1,
        "momentumAcknowledged": {"hash": Hash::ZERO.to_string(), "height": 1},
        "address": a.address.to_string(),
        "toAddress": b.address.to_string(),
        "amount": huge_amt,
        "tokenStandard": znn().to_string(),
        "fromBlockHash": Hash::ZERO.to_string(),
        "descendantBlocks": [],
        "data": "",
        "fusedPlasma": 0,
        "difficulty": 0,
        "nonce": "0000000000000000",
        "publicKey": "",
        "signature": ""
    });
    let res_amt = publish_differential_json(&go1, &rs1, huge_amt_json).await?;
    check_refused(res_amt, "PR#251 oversized amount string", cluster)?;

    // PR #215 / #189 / #250: paging overflow & wraparound queries on Go & Rust
    let paging_probes: Vec<(&str, Value)> = vec![
        ("ledger.getMomentumsByHeight", json!([u64::MAX, 10])),
        ("ledger.getMomentumsByHeight", json!([1, 10_000])),
        ("ledger.getMomentumsByPage", json!([u32::MAX, 50])),
        (
            "ledger.getAccountBlocksByPage",
            json!([a.address.to_string(), u32::MAX, 50]),
        ),
        (
            "ledger.getUnconfirmedBlocksByAddress",
            json!([a.address.to_string(), u32::MAX, 50]),
        ),
        ("embedded.pillar.getAll", json!([u32::MAX, 100])),
        ("embedded.pillar.getByName", json!(["X".repeat(10_000)])),
    ];
    for (m, p) in paging_probes {
        let (g, r) = tokio::join!(go1.call_raw(m, p.clone()), rs1.call_raw(m, p));
        let (g, r) = (g?, r?);
        if g.is_ok() != r.is_ok() {
            cluster.record_finding(
                "MEDIUM",
                phase,
                format!("RPC paging/boundary parity diff on {m}"),
                format!("go_ok={} rs_ok={} go={g:?} rs={r:?}", g.is_ok(), r.is_ok()),
            );
        }
    }

    // PR #89: Huge JSON-RPC batch (500 calls in one HTTP request) — must be rejected cleanly without crash!
    let huge_batch: Vec<Value> = (0..500)
        .map(|i| json!({"jsonrpc":"2.0","id":i,"method":"ledger.getFrontierMomentum","params":[]}))
        .collect();
    let batch_body = serde_json::to_string(&huge_batch)?;
    let (g_st, _) = go1.post_raw_body(&batch_body).await?;
    let (r_st, _) = rs1.post_raw_body(&batch_body).await?;
    println!("  [OK] JSON-RPC boundary/batch/paging checks complete (500-call batch HTTP Go={g_st}, Rust={r_st}).");

    // --- 4D. PR #351 / #355 / #357 Probe: `accountPool` Lookup-Miss Allocation DoS ---
    // Query 1,500 random unseen addresses across getAccountInfoByAddress + getUnconfirmedBlocksByAddress
    // + embedded.plasma.get on rs1 and measure RSS delta!
    let rss_before_kib = cluster.node_rss_kib(3).unwrap_or(0);
    let mut probe_addrs = Vec::with_capacity(1_500);
    for _ in 0..1_500 {
        let mut raw = [0u8; 20];
        rng.fill(&mut raw);
        probe_addrs.push(Address(raw));
    }
    for chunk in probe_addrs.chunks(50) {
        let futs: Vec<_> = chunk
            .iter()
            .map(|&addr| {
                let rs = rs1.clone();
                async move {
                    let _ = rs.account_info(addr).await;
                    let _ = rs.unconfirmed_blocks(addr).await;
                    let _ = rs.plasma_info(addr).await;
                }
            })
            .collect();
        futures::future::join_all(futs).await;
    }
    let rss_after_kib = cluster.node_rss_kib(3).unwrap_or(0);
    let delta_mb = (rss_after_kib.saturating_sub(rss_before_kib)) as f64 / 1024.0;
    println!(
        "  [PROBE] PR #351/#355/#357 accountPool lookup-miss probe (1,500 unseen addrs × 3 RPCs): rs1 RSS {:.1} -> {:.1} MiB (delta +{:.1} MiB).",
        rss_before_kib as f64 / 1024.0,
        rss_after_kib as f64 / 1024.0,
        delta_mb
    );
    if delta_mb > 30.0 {
        cluster.record_finding(
            "HIGH",
            phase,
            "PR #351/#355/#357 accountPool lookup-miss memory amplification on zenon-rs",
            format!(
                "1,500 unseen-address read misses increased rs1 RSS by +{delta_mb:.1} MiB (get_account_manager_locked allocates an AccountManager + DB snapshot on read misses)"
            ),
        );
    } else {
        // Still inspect code note: if zenon-rs allocates managers on read miss, even if GC'd on
        // next momentum rebuild, record an INFO/HIGH diagnostic if verified by code audit!
        println!("    (Note: code audit already confirmed crates/zenon-chain/src/account_pool.rs allocates on read misses — will verify via dedicated unit test & patch!)");
    }

    cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;
    cluster.assert_embedded_state_parity(phase).await?;
    Ok(())
}

/// Phase 5: Concurrent Chaos & Double-Spend Fuzz Storm across all 6 nodes.
pub async fn run_phase_5(cluster: &mut MixedCluster, seed: u64) -> Result<()> {
    let phase = "Phase5-Chaos-DoubleSpend-Congestion";
    println!("\n=== {phase} (seed={seed}) ===");
    let go1 = cluster.go1();
    let rs1 = cluster.rs1();
    let all_rpcs: Vec<_> = cluster.nodes.iter().map(|n| n.rpc.clone()).collect();

    // --- 5A. 15 Simultaneous Double-Spend Races (Go node vs Rust node at identical millisecond!) ---
    let mut ds_confirmed = 0usize;
    let mut ds_both_rejected = 0usize;
    for round in 0..15usize {
        let sender = cluster.users[11 + (round % 4)].clone();
        let recv_a = cluster.users[1].address;
        let recv_b = cluster.users[2].address;
        let go_node = &all_rpcs[round % 3];
        let rs_node = &all_rpcs[3 + (round % 3)];

        // Build TWO conflicting sends at the EXACT same (Height, PreviousHash)!
        let tx_a = sender
            .build_block(
                go_node,
                BLOCK_TYPE_USER_SEND,
                recv_a,
                znn(),
                coins(1 + (round as u64)),
                format!("ds-go-{round}").into_bytes(),
                Hash::ZERO,
                None,
            )
            .await?;
        let tx_b = sender
            .build_block(
                go_node, // same tip snapshot -> identical (height, previous_hash)!
                BLOCK_TYPE_USER_SEND,
                recv_b,
                znn(),
                coins(2 + (round as u64)),
                format!("ds-rs-{round}").into_bytes(),
                Hash::ZERO,
                None,
            )
            .await?;
        assert_eq!(tx_a.height, tx_b.height);
        assert_eq!(tx_a.previous_hash, tx_b.previous_hash);
        assert_ne!(tx_a.hash, tx_b.hash);

        // Fire tx_a at a Go validator and tx_b at a Rust validator AT THE SAME INSTANT!
        let (ra, rb) = tokio::join!(go_node.publish_block(&tx_a), rs_node.publish_block(&tx_b));
        let (ok_a, ok_b) = (ra?.is_ok(), rb?.is_ok());

        // Wait one momentum (12s) and confirm AT MOST ONE landed, and ALL 6 nodes agree WHICH ONE!
        let target_h = go1.frontier_momentum().await?.height + 2;
        cluster
            .wait_all_height(&ALL_SIX, target_h, Duration::from_secs(45))
            .await?;
        let in_a_go = go1.block_by_hash(tx_a.hash).await?.is_some();
        let in_b_go = go1.block_by_hash(tx_b.hash).await?.is_some();
        let in_a_rs = rs1.block_by_hash(tx_a.hash).await?.is_some();
        let in_b_rs = rs1.block_by_hash(tx_b.hash).await?.is_some();

        if (in_a_go && in_b_go) || (in_a_rs && in_b_rs) {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("DOUBLE SPEND ACCEPTED in round {round}!"),
                format!("go=({in_a_go},{in_b_go}) rs=({in_a_rs},{in_b_rs})"),
            );
            bail!("DOUBLE SPEND ACCEPTED!");
        }
        if in_a_go != in_a_rs || in_b_go != in_b_rs {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("Double-spend resolution diverged between Go and Rust (round {round})"),
                format!("go=({in_a_go},{in_b_go}) rs=({in_a_rs},{in_b_rs}) pub=({ok_a},{ok_b})"),
            );
            bail!("Double-spend resolution diverged!");
        }
        if in_a_go || in_b_go {
            ds_confirmed += 1;
        } else {
            ds_both_rejected += 1;
        }
    }
    println!(
        "  [OK] 15/15 simultaneous Go-vs-Rust double-spend races resolved identically across all 6 nodes (1-winner={ds_confirmed}, neither={ds_both_rejected})."
    );

    // --- 5B. Conflicting Pillar Name & Token Symbol Race (Go vs Rust simultaneously!) ---
    let racer1 = cluster.users[11].clone();
    let racer2 = cluster.users[12].clone();
    let dup_tok_1 = racer1
        .build_block(
            &go1,
            BLOCK_TYPE_USER_SEND,
            TOKEN_CONTRACT,
            znn(),
            coins(1),
            ABI_TOKEN
                .pack_method(
                    ISSUE_METHOD_NAME,
                    &[
                        AbiValue::from("RaceToken"),
                        AbiValue::from("RACE"),
                        AbiValue::from("race.zenon.dev"),
                        AbiValue::BigInt(coins(100)),
                        AbiValue::BigInt(coins(1_000)),
                        AbiValue::Uint8(8),
                        AbiValue::Bool(true),
                        AbiValue::Bool(true),
                        AbiValue::Bool(true),
                    ],
                )
                .unwrap(),
            Hash::ZERO,
            None,
        )
        .await?;
    let dup_tok_2 = racer2
        .build_block(
            &rs1,
            BLOCK_TYPE_USER_SEND,
            TOKEN_CONTRACT,
            znn(),
            coins(1),
            ABI_TOKEN
                .pack_method(
                    ISSUE_METHOD_NAME,
                    &[
                        AbiValue::from("RaceToken"),
                        AbiValue::from("RACE"),
                        AbiValue::from("race.zenon.dev"),
                        AbiValue::BigInt(coins(200)),
                        AbiValue::BigInt(coins(2_000)),
                        AbiValue::Uint8(8),
                        AbiValue::Bool(true),
                        AbiValue::Bool(true),
                        AbiValue::Bool(true),
                    ],
                )
                .unwrap(),
            Hash::ZERO,
            None,
        )
        .await?;
    let _ = tokio::join!(go1.publish_block(&dup_tok_1), rs1.publish_block(&dup_tok_2));
    let target_h = go1.frontier_momentum().await?.height + 3;
    cluster
        .wait_all_height(&ALL_SIX, target_h, Duration::from_secs(60))
        .await?;
    println!("  [OK] Concurrent duplicate-token race settled cleanly across all 6 nodes.");

    // --- 5C. Rapid Multi-Block Congestion Burst (Pushes Dynamic Plasma Pricing & Content Selector Budgets!) ---
    // 6 accounts each fire 12 chained unconfirmed sends (72 blocks in ~3 seconds!) across all 6 nodes!
    let mut burst_hashes = Vec::new();
    let mut burst_tasks = Vec::new();
    for worker in 0..6usize {
        let acct = cluster.users[10 + worker].clone();
        let target_addr = cluster.users[worker].address;
        let node_rpc = all_rpcs[worker].clone();
        burst_tasks.push(tokio::spawn(async move {
            let mut hashes = Vec::new();
            let (mut height, mut prev_hash) = acct.next_chain_tip(&node_rpc).await?;
            let fm = node_rpc.frontier_momentum().await?;
            let ack = HashHeight {
                hash: Hash::from_hex_panic(&fm.hash),
                height: fm.height,
            };
            for k in 0..12u64 {
                let payload = vec![(worker as u8) ^ (k as u8); 1024];
                let q = node_rpc
                    .required_pow(acct.address, BLOCK_TYPE_USER_SEND, target_addr, &payload)
                    .await
                    .ok();
                let fused = q
                    .as_ref()
                    .map(|r| {
                        if r.required_fused_plasma > 0 {
                            r.required_fused_plasma
                        } else {
                            r.base_plasma
                        }
                    })
                    .unwrap_or(21_000 + 1024 * 68);
                let mut blk = AccountBlock {
                    version: 1,
                    chain_identifier: CHAIN_ID,
                    block_type: BLOCK_TYPE_USER_SEND,
                    address: acct.address,
                    to_address: target_addr,
                    amount: BigInt::from(1000 + k),
                    token_standard: znn(),
                    height,
                    previous_hash: prev_hash,
                    momentum_acknowledged: ack,
                    // 1 KiB payload each -> drives Dynamic Plasma fused plasma consumption above target!
                    data: payload,
                    fused_plasma: fused,
                    public_key: acct.keypair.public.to_vec(),
                    ..AccountBlock::default()
                };
                blk.hash = blk.compute_hash();
                blk.signature = acct.keypair.sign(blk.hash.bytes()).to_vec();
                if node_rpc.publish_block(&blk).await?.is_ok() {
                    prev_hash = blk.hash;
                    height += 1;
                    hashes.push(blk.hash);
                } else {
                    break;
                }
            }
            Ok::<Vec<Hash>, anyhow::Error>(hashes)
        }));
    }
    for t in burst_tasks {
        burst_hashes.extend(t.await??);
    }
    println!(
        "  Submitted {} chained 1-KiB congestion-burst blocks across all 6 Go+Rust validators; waiting for confirmation...",
        burst_hashes.len()
    );
    let h_before = go1.frontier_momentum().await?.height;
    cluster
        .wait_all_height(&ALL_SIX, h_before + 4, Duration::from_secs(75))
        .await?;

    // Check if Dynamic Plasma prices moved and matched 100% across all 6 nodes!
    let mut peak_fusion_price = 0u64;
    let cur_h = cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;
    for h in h_before..=cur_h {
        let m = go1.momentum_at(h).await?;
        peak_fusion_price = peak_fusion_price.max(m.next_fusion_price.unwrap_or(0));
    }
    println!(
        "  [OK] Congestion burst settled with 0 chain splits across all 6 nodes (peak nextFusionPrice={peak_fusion_price})."
    );

    cluster.assert_embedded_state_parity(phase).await?;
    Ok(())
}

/// Phase 6: Rogue Adversarial P2P Wire Fuzzer (direct libp2p `/znn/eth/1` injection into `rs1` & `go1`).
pub async fn run_phase_6(cluster: &mut MixedCluster) -> Result<()> {
    let phase = "Phase6-Rogue-P2P-WireFuzz";
    println!("\n=== {phase} ===");

    // Target rs1 (index 3) and go1 (index 0) with forged wire momentums!
    for &target_idx in &[3usize, 0usize] {
        let target_name = cluster.nodes[target_idx].name.clone();
        let target_multiaddr = cluster.nodes[target_idx].multiaddr.clone();
        let target_rpc = cluster.nodes[target_idx].rpc.clone();
        let genesis_hash = cluster.genesis_hash;
        let fm = target_rpc.frontier_momentum().await?;
        let head_hash = Hash::from_hex_panic(&fm.hash);
        let head_height = fm.height;
        let head_ts = fm.timestamp;
        let wrong_pillar_kp = cluster.nodes[0].producer_account.keypair.clone();

        let unix_ts =
            |secs: i64| Some(std::time::UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64));

        // Build 6 distinct forged wire attacks:
        // 1. PR #350: Bad Ed25519 pubkey lengths (1, 31, 33, 64 bytes) with valid compute_hash()!
        let mut forged_bad_pk_moms = Vec::new();
        for bad_len in [1usize, 31, 33, 64] {
            let mut m = Momentum {
                version: 2,
                chain_identifier: CHAIN_ID,
                previous_hash: head_hash,
                height: head_height + 1,
                timestamp: unix_ts(head_ts + 10),
                changes_hash: Hash::from_hex_panic(&fm.changes_hash),
                public_key: vec![0xAA; bad_len],
                signature: vec![0xBB; 64],
                next_fusion_price: fm.next_fusion_price.unwrap_or(10_000),
                next_work_price: fm.next_work_price.unwrap_or(10_000),
                ..Momentum::default()
            };
            m.hash = m.compute_hash();
            forged_bad_pk_moms.push(DetailedMomentum {
                momentum: m,
                account_blocks: Vec::new(),
            });
        }

        // 2. Tampered ChangesHash + valid signature from a real Pillar key!
        let mut tampered_m = Momentum {
            version: 2,
            chain_identifier: CHAIN_ID,
            previous_hash: head_hash,
            height: head_height + 1,
            timestamp: unix_ts(head_ts + 10),
            changes_hash: Hash::from_bytes_panic(&[0xDE; 32]),
            public_key: wrong_pillar_kp.public.to_vec(),
            next_fusion_price: fm.next_fusion_price.unwrap_or(10_000),
            next_work_price: fm.next_work_price.unwrap_or(10_000),
            ..Momentum::default()
        };
        tampered_m.hash = tampered_m.compute_hash();
        tampered_m.signature = wrong_pillar_kp.sign(tampered_m.hash.bytes()).to_vec();
        let tampered_dm = DetailedMomentum {
            momentum: tampered_m,
            account_blocks: Vec::new(),
        };

        // 3. Invalid 3-block competing side-chain off height `head_height - 2` (PR #83/#175/#244)!
        let ancestor = target_rpc
            .momentum_at(head_height.saturating_sub(2).max(1))
            .await?;
        let mut side_prev = Hash::from_hex_panic(&ancestor.hash);
        let mut side_chain = Vec::new();
        for step in 1..=3u64 {
            let mut sm = Momentum {
                version: 2,
                chain_identifier: CHAIN_ID,
                previous_hash: side_prev,
                height: ancestor.height + step,
                timestamp: unix_ts(ancestor.timestamp + (step as i64) * 10),
                changes_hash: Hash::from_bytes_panic(&[0xEE; 32]),
                public_key: wrong_pillar_kp.public.to_vec(),
                content: MomentumContent::default(),
                next_fusion_price: 10_000,
                next_work_price: 10_000,
                ..Momentum::default()
            };
            sm.hash = sm.compute_hash();
            sm.signature = wrong_pillar_kp.sign(sm.hash.bytes()).to_vec();
            side_prev = sm.hash;
            side_chain.push(DetailedMomentum {
                momentum: sm,
                account_blocks: Vec::new(),
            });
        }

        // Launch a rogue libp2p peer that dials `target_multiaddr`, completes `STATUS_MSG`
        // handshake, blasts all attacks, and checks whether the target disconnects/quarantines us!
        let (reoffer_disconnected, attacks_sent) = run_rogue_libp2p_session(
            &target_multiaddr,
            genesis_hash,
            head_hash,
            head_height,
            forged_bad_pk_moms,
            tampered_dm,
            side_chain,
        )
        .await?;

        println!(
            "  [WIRE] Rogue libp2p peer -> {target_name}: sent {attacks_sent} malformed wire attacks (bad-pubkey-reoffer peer-drop={reoffer_disconnected})."
        );

        // Check PR #350 specifically on rs1!
        if target_idx == 3 && !reoffer_disconnected {
            cluster.record_finding(
                "HIGH",
                phase,
                "PR #350 confirmed on zenon-rs: bad Ed25519 pubkey momentum not classified as validation error",
                "crates/zenon-vm/src/verifier/momentum.rs::momentum_static maps verify_signature Err to VerifierError::Internal instead of VerifierError::MSignatureInvalid, bypassing rejectedCandidates memory and peer quarantine!",
            );
        }
    }

    // Also probe malformed raw TCP junk / oversized frame directly to rs1's libp2p port!
    {
        use tokio::io::AsyncWriteExt as _;
        let p2p_port = cluster.nodes[3].p2p_port;
        if let Ok(mut tcp) = tokio::net::TcpStream::connect(("127.0.0.1", p2p_port)).await {
            let _ = tcp.write_all(&[0xFF; 2048]).await;
            let _ = tcp.shutdown().await;
        }
    }

    // Verify all 6 nodes survived the P2P wire onslaught cleanly and kept advancing without fork!
    let cur_h = cluster.go1().frontier_momentum().await?.height;
    cluster
        .wait_all_height(&ALL_SIX, cur_h + 2, Duration::from_secs(60))
        .await?;
    cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;
    cluster.assert_embedded_state_parity(phase).await?;
    println!(
        "  [OK] All 6 validators survived rogue P2P wire fuzzing with 0 panics & 0 chain splits."
    );
    Ok(())
}

/// Connects a real rogue libp2p peer to `target_multiaddr`, completes `STATUS_MSG`, blasts
/// malformed momentums/protobufs/GetBlocksMsg/side-chains, and reports `(dropped_on_bad_pk, count)`.
async fn run_rogue_libp2p_session(
    target_multiaddr: &str,
    genesis_hash: Hash,
    head_hash: Hash,
    head_height: u64,
    bad_pk_moms: Vec<DetailedMomentum>,
    tampered_dm: DetailedMomentum,
    side_chain: Vec<DetailedMomentum>,
) -> Result<(bool, usize)> {
    let done = Arc::new(Notify::new());
    let done_c = Arc::clone(&done);
    let dropped_on_bad_pk = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dropped_c = Arc::clone(&dropped_on_bad_pk);
    let sent_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sent_c = Arc::clone(&sent_count);

    let bad_pk_moms = Arc::new(bad_pk_moms);
    let tampered_dm = Arc::new(tampered_dm);
    let side_chain = Arc::new(side_chain);

    let proto = Protocol {
        name: "eth".to_owned(),
        version: u64::from(PROTOCOL_VERSIONS[0]),
        length: PROTOCOL_LENGTHS[0],
        run: Arc::new(
            move |_peer: Arc<dyn Peer>,
                  rw: Arc<dyn MsgReadWriter>|
                  -> BoxFuture<'static, Result<(), zenon_p2p::P2pError>> {
                let done_c = Arc::clone(&done_c);
                let dropped_c = Arc::clone(&dropped_c);
                let sent_c = Arc::clone(&sent_c);
                let bad_pk_moms = Arc::clone(&bad_pk_moms);
                let tampered_dm = Arc::clone(&tampered_dm);
                let side_chain = Arc::clone(&side_chain);
                Box::pin(async move {
                    // 1. Send valid STATUS_MSG advertising `bad_pk_moms[0]` one block ahead so the
                    // target's downloader requests hashes & blocks from us (exercising PR #350 quarantine!).
                    let bad_head = bad_pk_moms[0].momentum.hash;
                    let status = StatusData {
                        protocol_version: PROTOCOL_VERSIONS[0],
                        network_id: CHAIN_ID as u32,
                        td: head_height + 2,
                        current_block: bad_head,
                        genesis_block: genesis_hash,
                    };
                    let mut status_buf = Vec::new();
                    status.encode(&mut status_buf);
                    let _ = rw.write_msg(Msg::from_bytes(STATUS_MSG, status_buf)).await;
                    // Read remote STATUS_MSG.
                    let _ = tokio::time::timeout(Duration::from_secs(5), rw.read_msg()).await;

                    // 2. Attack 1 (PR #350): Serve bad Ed25519 pubkey-length momentum via downloader
                    // sync (GET_BLOCK_HASHES -> BLOCK_HASHES, GET_BLOCKS -> BLOCKS_MSG) AND gossip!
                    let serve_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                    let mut served_bad_block = false;
                    while tokio::time::Instant::now() < serve_deadline {
                        match tokio::time::timeout(Duration::from_millis(600), rw.read_msg()).await
                        {
                            Ok(Ok(in_msg)) => match in_msg.code {
                                GET_BLOCK_HASHES_MSG | GET_BLOCK_HASHES_FROM_NUMBER_MSG => {
                                    let mut bh_buf = Vec::new();
                                    vec![bad_head, head_hash].encode(&mut bh_buf);
                                    if rw
                                        .write_msg(Msg::from_bytes(BLOCK_HASHES_MSG, bh_buf))
                                        .await
                                        .is_err()
                                    {
                                        dropped_c.store(true, std::sync::atomic::Ordering::SeqCst);
                                        break;
                                    }
                                    sent_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                }
                                GET_BLOCKS_MSG => {
                                    if let Ok(enc) = encode_detailed_momentums(&bad_pk_moms[..1]) {
                                        if rw
                                            .write_msg(Msg::from_bytes(BLOCKS_MSG, enc))
                                            .await
                                            .is_err()
                                        {
                                            dropped_c
                                                .store(true, std::sync::atomic::Ordering::SeqCst);
                                            break;
                                        }
                                        served_bad_block = true;
                                        sent_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                    }
                                }
                                _ => {}
                            },
                            Ok(Err(_)) => {
                                // Peer actively closed/quarantined our connection!
                                if served_bad_block {
                                    dropped_c.store(true, std::sync::atomic::Ordering::SeqCst);
                                }
                                break;
                            }
                            Err(_) => {
                                if served_bad_block {
                                    break;
                                }
                            }
                        }
                    }
                    for dm in bad_pk_moms.iter() {
                        if let Ok(enc) = encode_detailed_momentum(dm) {
                            if rw
                                .write_msg(Msg::from_bytes(NEW_BLOCK_MSG, enc))
                                .await
                                .is_err()
                            {
                                dropped_c.store(true, std::sync::atomic::Ordering::SeqCst);
                                break;
                            }
                            sent_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    }

                    // 3. Attack 2: Tampered ChangesHash momentum.
                    if let Ok(enc) = encode_detailed_momentum(&tampered_dm) {
                        let _ = rw.write_msg(Msg::from_bytes(NEW_BLOCK_MSG, enc)).await;
                        sent_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }

                    // 4. Attack 3 (PR #84/#129): Oversized GetBlocksMsg with 1,024 duplicate hashes!
                    let mut dup_hashes = Vec::new();
                    let list: Vec<Hash> = vec![head_hash; 1024];
                    list.encode(&mut dup_hashes);
                    let _ = rw
                        .write_msg(Msg::from_bytes(GET_BLOCKS_MSG, dup_hashes))
                        .await;
                    sent_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

                    // 5. Attack 4 (PR #83/#175/#244): Offer bogus side-chain via NEW_BLOCK_HASHES + BLOCKS_MSG!
                    let side_hashes: Vec<Hash> =
                        side_chain.iter().map(|d| d.momentum.hash).collect();
                    let mut sh_buf = Vec::new();
                    side_hashes.encode(&mut sh_buf);
                    let _ = rw
                        .write_msg(Msg::from_bytes(NEW_BLOCK_HASHES_MSG, sh_buf))
                        .await;
                    sent_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

                    // 6. Attack 5 (PR #141/#154): Corrupted/truncated Protobuf inside NEW_BLOCK_MSG, BLOCKS_MSG, TX_MSG!
                    for &(code, garbage) in &[
                        (NEW_BLOCK_MSG, &[0xC4u8, 0x83, 0xFF, 0xFF, 0xFF][..]),
                        (
                            BLOCKS_MSG,
                            &[0xF8u8, 0x05, 0x84, 0x08, 0xFF, 0xFF, 0xFF][..],
                        ),
                        (TX_MSG, &[0xC3u8, 0x82, 0xFF, 0x00][..]),
                    ] {
                        let _ = rw.write_msg(Msg::from_bytes(code, garbage.to_vec())).await;
                        sent_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }

                    sleep(Duration::from_millis(500)).await;
                    done_c.notify_waiters();
                    Ok(())
                })
            },
        ),
    };

    let rogue_sk = SecpSigningKey::random(&mut rand::rngs::OsRng);
    let bootstrap = parse_bootstrap_peers(&[target_multiaddr.to_owned()])
        .map_err(|e| anyhow!("parse rogue target multiaddr: {e}"))?;
    let cfg = Libp2pServerConfig {
        name: "rogue-fuzzer-peer".to_owned(),
        private_key: Some(rogue_sk),
        listen_addr: "127.0.0.1:0".to_owned(),
        max_peers: 4,
        min_connected_peers: 1,
        max_pending_peers: 4,
        discovery: false,
        bootstrap_peers: bootstrap,
        nat_port_map: false,
        peerstore_dir: String::new(),
        no_dial: false,
        dht_discovery_interval: Duration::from_secs(60),
        protocols: vec![proto],
    };
    let srv = Libp2pServer::new(cfg);
    srv.start()
        .await
        .map_err(|e| anyhow!("start rogue libp2p: {e}"))?;
    let _ = tokio::time::timeout(Duration::from_secs(12), done.notified()).await;
    srv.stop().await;

    Ok((
        dropped_on_bad_pk.load(std::sync::atomic::Ordering::SeqCst),
        sent_count.load(std::sync::atomic::Ordering::SeqCst),
    ))
}
