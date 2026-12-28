//! Phase 4: blocks that break a rule of the verifier, broken contract calls, broken and odd RPC
//! requests, and reads of unknown addresses. Both kinds of node have to refuse with the same code
//! and the same text.
//!
//! Phase 5: spends of the same height at a node of each kind at once, the same token twice, and a
//! burst of large blocks that moves the plasma price.

use std::time::Duration;

use crate::shim::{join_all, Result, StdRng};
use serde_json::{json, Value};
use tokio::time::sleep;
use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{
    ABI_ACCELERATOR, ABI_BRIDGE, ABI_HTLC, ABI_LIQUIDITY, ABI_PILLARS, ABI_PLASMA, ABI_PTLC,
    ABI_SENTINEL, ABI_SPORK, ABI_STAKE, ABI_SWAP, ABI_TOKEN, CREATE_HTLC_METHOD_NAME,
    CREATE_PTLC_METHOD_NAME, DELEGATE_METHOD_NAME, FUSE_METHOD_NAME, ISSUE_METHOD_NAME,
    POINT_TYPE_ED25519, STAKE_METHOD_NAME,
};
use zenon_common::encoding::hex::encode_hex;
use zenon_common::math::{WireInt, I512};
use zenon_common::types::{
    Address, Hash, HashHeight, ZenonTokenStandard, ACCELERATOR_CONTRACT, BRIDGE_CONTRACT,
    HTLC_CONTRACT, LIQUIDITY_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT,
    SENTINEL_CONTRACT, SPORK_CONTRACT, STAKE_CONTRACT, SWAP_CONTRACT, TOKEN_CONTRACT,
};
use zenon_nom::{
    AccountBlock, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_RECEIVE,
    BLOCK_TYPE_USER_SEND,
};

use crate::cluster::{MixedCluster, CHAIN_ID};
use crate::compare::Query;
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
        cluster.note_refusal(phase, label, &res);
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
    // Confirm the unreceived send from `a` to `b` BEFORE capturing `a`'s frontier so every
    // verifier candidate built on `a` targets `a`'s live frontier (prevents stale-predecessor masking).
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
            coins(1).negate(),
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
            I512::ZERO,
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
            I512::ZERO,
            Vec::new(),
            Hash::from_bytes_panic(&[0x99; 32]),
            None,
        )
        .await?,
    ));
    // B-4 / PR #182: Receive by wrong recipient (uses `send_for_b` confirmed above before frontier capture)
    verifier_cases.push((
        "B-4/PR#182 receive by wrong recipient",
        cluster.users[9]
            .build_block(
                &go1,
                BLOCK_TYPE_USER_RECEIVE,
                Address::ZERO,
                ZenonTokenStandard::ZERO,
                I512::ZERO,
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
    let seed_payloads: Vec<(Address, ZenonTokenStandard, I512, Vec<u8>)> = vec![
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
            I512::ZERO,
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
            I512::ZERO,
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
            I512::ZERO,
            ABI_SPORK
                .pack_method("CreateSpork", &[AbiValue::from("x"), AbiValue::from("y")])
                .unwrap(),
        ),
        (
            SWAP_CONTRACT,
            znn(),
            I512::ZERO,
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
            I512::ZERO,
            ABI_BRIDGE.pack_method("Unhalt", &[]).unwrap(),
        ),
        (
            LIQUIDITY_CONTRACT,
            znn(),
            I512::ZERO,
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
                *amt,
                mutated.clone(),
                Hash::ZERO,
                None,
            )
            .await?;
        let res = publish_differential(&go1, &rs1, &blk).await?;
        cluster.note_refusal(phase, &format!("ABI mutation {round}"), &res);
        if res.diverged() {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("ABI FUZZ DIVERGENCE at round {round} (target={target})"),
                format!(
                    "data_hex={} go={:?} vs rs={:?}",
                    encode_hex(&mutated),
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
            // Require confirmation on BOTH Go and Rust before reusing `fuzz_acct` so both nodes
            // evaluate the next mutation against identical account frontiers.
            go1.wait_confirmed(blk.hash, Duration::from_secs(45))
                .await?;
            rs1.wait_confirmed(blk.hash, Duration::from_secs(45))
                .await?;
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
    let pair = [go1.clone(), rs1.clone()];
    let mut probes: Vec<Query> = paging_probes
        .into_iter()
        .map(|(method, params)| Query {
            method: method.to_owned(),
            params: Some(params),
        })
        .collect();
    // PR #89: a batch of 500 calls, answered whole.
    probes.extend((0..500).map(|_| Query {
        method: "ledger.getFrontierMomentum".to_owned(),
        params: Some(json!([])),
    }));
    let count = probes.len();
    cluster.compare_bodies(phase, &pair, probes, count).await?;
    // Requests that are no good JSON-RPC, and a batch over the limit of 1000 calls.
    let call = r#"{"jsonrpc":"2.0","id":1,"method":"ledger.getFrontierMomentum","params":[]}"#;
    let raw: Vec<String> = [
        "",
        " ",
        "[]",
        "{}",
        "null",
        "1",
        "[1]",
        "[[]]",
        "{",
        "[{]",
        r#"{"jsonrpc":"1.0","id":1,"method":"ledger.getFrontierMomentum","params":[]}"#,
        r#"{"id":1,"method":"ledger.getFrontierMomentum","params":[]}"#,
        r#"{"jsonrpc":"2.0","method":"ledger.getFrontierMomentum","params":[]}"#,
        r#"{"jsonrpc":"2.0","id":null,"method":"ledger.getFrontierMomentum","params":[]}"#,
        r#"{"jsonrpc":"2.0","id":"a\u0000b","method":"ledger.getFrontierMomentum","params":[]}"#,
        r#"{"jsonrpc":"2.0","id":{},"method":"ledger.getFrontierMomentum","params":[]}"#,
        r#"{"jsonrpc":"2.0","id":1.50,"method":"ledger.getFrontierMomentum","params":[]}"#,
        r#"{"jsonrpc":"2.0","id":1,"id":2,"method":"ledger.getFrontierMomentum","params":[]}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":7,"params":[]}"#,
        r#"{"jsonrpc":"2.0","id":1,"params":[]}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"","params":[]}"#,
    ]
    .iter()
    .map(|t| (*t).to_owned())
    .chain([
        format!("[{}]", vec![call; 1_001].join(",")),
        format!("{}{}", "[".repeat(20_000), "]".repeat(20_000)),
        format!("{call}{call}"),
    ])
    .collect();
    let raw_count = raw.len();
    for body in raw {
        cluster.compare_raw(phase, &pair, &body).await?;
    }
    println!(
        "  [SAME] {count} paging probes and calls in one batch, {raw_count} malformed requests."
    );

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
        join_all(futs).await;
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
        println!(
            "  [OK] PR #351/#355/#357 accountPool RSS delta remained bounded (+{delta_mb:.1} MiB <= 30.0 MiB threshold)."
        );
    }

    cluster.check_all(phase).await?;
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

        // Wait two momentums and verify on ALL 6 nodes that:
        // 1) at most one candidate is confirmed (`confirmationDetail` non-null),
        // 2) the losing candidate is not confirmed in the hash index either, and
        // 3) every validator agrees on the exact same confirmed canonical winner.
        let target_h = go1.frontier_momentum().await?.height + 2;
        cluster
            .wait_all_height(&ALL_SIX, target_h, Duration::from_secs(45))
            .await?;
        let mut per_node_outcome = Vec::with_capacity(6);
        let tx_a_hex = tx_a.hash.to_string();
        let tx_b_hex = tx_b.hash.to_string();
        let is_confirmed = |blk: &Value| {
            blk.get("confirmationDetail")
                .is_some_and(|cd| !cd.is_null())
        };
        for (idx, rpc) in all_rpcs.iter().enumerate() {
            let page: Value = rpc
                .call(
                    "ledger.getAccountBlocksByHeight",
                    json!([tx_a.address.to_string(), tx_a.height, 1]),
                )
                .await?;
            let confirmed_canon_hash = page
                .get("list")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .filter(|b| is_confirmed(b))
                .and_then(|b| b.get("hash"))
                .and_then(Value::as_str);
            let conf_a_by_hash = rpc
                .block_by_hash(tx_a.hash)
                .await?
                .as_ref()
                .is_some_and(is_confirmed);
            let conf_b_by_hash = rpc
                .block_by_hash(tx_b.hash)
                .await?
                .as_ref()
                .is_some_and(is_confirmed);
            if conf_a_by_hash && conf_b_by_hash {
                cluster.record_finding(
                    "CRITICAL",
                    phase,
                    format!(
                        "DOUBLE SPEND CONFIRMED on {} in round {round}!",
                        cluster.nodes[idx].name
                    ),
                    format!(
                        "node={} confirmed both {} and {}",
                        cluster.nodes[idx].name, tx_a.hash, tx_b.hash
                    ),
                );
                bail!("DOUBLE SPEND CONFIRMED on {}!", cluster.nodes[idx].name);
            }
            let has_a = confirmed_canon_hash == Some(tx_a_hex.as_str()) && conf_a_by_hash;
            let has_b = confirmed_canon_hash == Some(tx_b_hex.as_str()) && conf_b_by_hash;
            per_node_outcome.push((idx, has_a, has_b));
        }
        let (_, ref_a, ref_b) = per_node_outcome[0];
        if per_node_outcome
            .iter()
            .any(|&(_, a_ok, b_ok)| a_ok != ref_a || b_ok != ref_b)
        {
            let detail: Vec<String> = per_node_outcome
                .iter()
                .map(|&(idx, a_ok, b_ok)| format!("{}({a_ok},{b_ok})", cluster.nodes[idx].name))
                .collect();
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("Double-spend resolution diverged across validators (round {round})"),
                format!("outcomes=[{}] pub=({ok_a},{ok_b})", detail.join(", ")),
            );
            bail!("Double-spend resolution diverged across validators!");
        }
        if ref_a || ref_b {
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
    let (pub_tok_1, pub_tok_2) =
        tokio::join!(go1.publish_block(&dup_tok_1), rs1.publish_block(&dup_tok_2));
    let (tok_1_ok, tok_2_ok) = (pub_tok_1?.is_ok(), pub_tok_2?.is_ok());
    if !tok_1_ok && !tok_2_ok {
        bail!("{phase}: both duplicate-token race publishes failed unexpectedly");
    }
    let target_h = go1.frontier_momentum().await?.height + 3;
    cluster
        .wait_all_height(&ALL_SIX, target_h, Duration::from_secs(60))
        .await?;
    // Query all 6 validators concurrently after settlement so no validator lags behind a reference
    // snapshot, and compare both submission confirmation and the RACE token entries (RPC field `symbol`).
    let racer1_str = racer1.address.to_string();
    let racer2_str = racer2.address.to_string();
    let token_checks: Vec<(bool, bool, Vec<Value>)> =
        crate::shim::try_join_all(all_rpcs.iter().map(|rpc| {
            let r1 = racer1_str.clone();
            let r2 = racer2_str.clone();
            let h1 = dup_tok_1.hash;
            let h2 = dup_tok_2.hash;
            async move {
                let has_t1 =
                    rpc.block_by_hash(h1).await?.as_ref().is_some_and(|b| {
                        b.get("confirmationDetail").is_some_and(|cd| !cd.is_null())
                    });
                let has_t2 =
                    rpc.block_by_hash(h2).await?.as_ref().is_some_and(|b| {
                        b.get("confirmationDetail").is_some_and(|cd| !cd.is_null())
                    });
                let toks: Value = rpc.call("embedded.token.getAll", json!([0, 100])).await?;
                let race_entries: Vec<Value> = toks
                    .get("list")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter(|t| {
                                t.get("symbol").and_then(Value::as_str) == Some("RACE")
                                    && matches!(
                                        t.get("owner").and_then(Value::as_str),
                                        Some(o) if o == r1 || o == r2
                                    )
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                Ok::<_, crate::shim::Error>((has_t1, has_t2, race_entries))
            }
        }))
        .await?;
    let (tok1_confirmed_ref, tok2_confirmed_ref, ref_race_tokens) = &token_checks[0];
    for (idx, (has_t1, has_t2, race_entries)) in token_checks.iter().enumerate().skip(1) {
        if has_t1 != tok1_confirmed_ref
            || has_t2 != tok2_confirmed_ref
            || race_entries != ref_race_tokens
        {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!(
                    "Duplicate-token race diverged on {}",
                    cluster.nodes[idx].name
                ),
                format!(
                    "ref=({tok1_confirmed_ref},{tok2_confirmed_ref},races={}) vs {}=({has_t1},{has_t2},races={})",
                    ref_race_tokens.len(),
                    cluster.nodes[idx].name,
                    race_entries.len()
                ),
            );
            bail!("{phase}: duplicate-token race diverged across validators");
        }
    }
    if !tok1_confirmed_ref && !tok2_confirmed_ref {
        bail!(
            "{phase}: neither current duplicate-token submission confirmed (pub=({tok_1_ok},{tok_2_ok}))"
        );
    }
    if ref_race_tokens.is_empty() {
        bail!(
            "{phase}: duplicate-token race settled with no confirmed RACE token owned by current racers (confirmed=({tok1_confirmed_ref},{tok2_confirmed_ref}))"
        );
    }
    println!(
        "  [OK] Concurrent duplicate-token race settled cleanly across all 6 nodes (pub=({tok_1_ok},{tok_2_ok}), confirmed=({tok1_confirmed_ref},{tok2_confirmed_ref}), RACE entries={}).",
        ref_race_tokens.len()
    );

    // --- 5C. Rapid Multi-Block Congestion Burst (Pushes Dynamic Plasma Pricing & Content Selector Budgets!) ---
    // 6 accounts each fire 12 chained unconfirmed sends (72 blocks in ~3 seconds!) across all 6 nodes!
    let baseline_fm = go1.frontier_momentum().await?;
    let baseline_fusion_price = baseline_fm.next_fusion_price.unwrap_or(0);
    let h_before = baseline_fm.height;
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
                    amount: WireInt::from(1000 + k),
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
            Ok::<Vec<Hash>, crate::shim::Error>(hashes)
        }));
    }
    for t in burst_tasks {
        burst_hashes.extend(t.await??);
    }
    if burst_hashes.is_empty() {
        bail!("{phase}: congestion burst submitted 0 blocks");
    }
    let h_after_submit = go1.frontier_momentum().await?.height;
    println!(
        "  Submitted {} chained 1-KiB congestion-burst blocks across all 6 Go+Rust validators; waiting for confirmation...",
        burst_hashes.len()
    );
    cluster
        .wait_all_height(
            &ALL_SIX,
            h_after_submit.max(h_before) + 3,
            Duration::from_secs(75),
        )
        .await?;

    // Poll with a bounded deadline so blocks submitted right before `h_after_submit` have time to
    // confirm on both nodes before tallying.
    let burst_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut confirmed_burst = 0usize;
    for &bh in &burst_hashes {
        let (mut on_go, mut on_rs) = (
            go1.block_by_hash(bh).await?.is_some(),
            rs1.block_by_hash(bh).await?.is_some(),
        );
        while (!on_go || !on_rs) && tokio::time::Instant::now() < burst_deadline {
            if on_go == on_rs {
                break;
            }
            sleep(Duration::from_millis(500)).await;
            on_go = go1.block_by_hash(bh).await?.is_some();
            on_rs = rs1.block_by_hash(bh).await?.is_some();
        }
        if on_go != on_rs {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("Congestion burst confirmation diverged on {bh}"),
                format!("on_go={on_go} vs on_rs={on_rs}"),
            );
            bail!("{phase}: congestion burst confirmation mismatch on {bh}");
        }
        if on_go {
            confirmed_burst += 1;
        }
    }
    let min_required = burst_hashes.len().div_ceil(2);
    if confirmed_burst < min_required {
        bail!(
            "{phase}: congestion burst confirmed only {confirmed_burst}/{} blocks (expected >= {min_required})",
            burst_hashes.len()
        );
    }

    let mut peak_fusion_price = baseline_fusion_price;
    let mut min_fusion_price = baseline_fusion_price;
    let cur_h = cluster.assert_no_chain_split(phase, &ALL_SIX, None).await?;
    for h in h_before..=cur_h {
        let m = go1.momentum_at(h).await?;
        if let Some(p) = m.next_fusion_price {
            peak_fusion_price = peak_fusion_price.max(p);
            min_fusion_price = min_fusion_price.min(p);
        }
    }
    let price_note = if peak_fusion_price > baseline_fusion_price {
        format!("nextFusionPrice peaked {baseline_fusion_price} -> {peak_fusion_price} (min {min_fusion_price})")
    } else if min_fusion_price < baseline_fusion_price {
        format!("nextFusionPrice decreased {baseline_fusion_price} -> min {min_fusion_price} (no increase above baseline)")
    } else {
        format!("nextFusionPrice unchanged at {baseline_fusion_price}")
    };
    println!(
        "  [OK] Congestion burst settled ({confirmed_burst}/{} blocks confirmed, 0 chain splits, {price_note}).",
        burst_hashes.len()
    );

    cluster.assert_same_answers(phase, &ALL_SIX).await?;
    Ok(())
}
