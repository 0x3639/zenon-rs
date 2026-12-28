//! Contract calls for the nets that are watched while they work: islands and side networks.

use serde_json::Value;
use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{
    ABI_ACCELERATOR, ABI_COMMON, ABI_HTLC, ABI_PILLARS, ABI_PLASMA, ABI_STAKE, ABI_TOKEN,
    COLLECT_REWARD_METHOD_NAME, CREATE_HTLC_METHOD_NAME, CREATE_PROJECT_METHOD_NAME,
    DELEGATE_METHOD_NAME, DEPOSIT_QSR_METHOD_NAME, DONATE_METHOD_NAME, FUSE_METHOD_NAME,
    ISSUE_METHOD_NAME, STAKE_METHOD_NAME, WITHDRAW_QSR_METHOD_NAME,
};
use zenon_common::math::I512;
use zenon_common::types::{
    Address, Hash, ZenonTokenStandard, ACCELERATOR_CONTRACT, HTLC_CONTRACT, PILLAR_CONTRACT,
    PLASMA_CONTRACT, SENTINEL_CONTRACT, STAKE_CONTRACT, TOKEN_CONTRACT,
};
use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND};

use crate::rpc_client::{coins, qsr, znn, RpcClient, TestAccount};
use crate::shim::{Result, StdRng};

const MONTH_SEC: i64 = 30 * 24 * 60 * 60;

/// One call: receiver, token, amount and data.
type Call = (Address, ZenonTokenStandard, I512, Vec<u8>);

fn pack(abi: &zenon_abi::abi::AbiContract, method: &str, args: &[AbiValue]) -> Result<Vec<u8>> {
    abi.pack_method(method, args)
        .map_err(|e| anyhow!("ABI pack {method}: {e}"))
}

/// A call that `rng` chooses. `tag` makes names unique, `now` is the time of the frontier.
fn choose(rng: &mut StdRng, others: &[TestAccount], tag: u64, now: i64) -> Result<Call> {
    let other = others[rng.gen_range(0..others.len())].address;
    let pillars = [
        "go1-pillar",
        "go2-pillar",
        "rs1-pillar",
        "rs3-pillar",
        "nobody",
    ];
    Ok(match rng.gen_range(0..13u32) {
        0 | 1 => (other, znn(), coins(rng.gen_range(1..5u64)), Vec::new()),
        2 => (
            PLASMA_CONTRACT,
            qsr(),
            coins(rng.gen_range(10..40u64)),
            pack(&ABI_PLASMA, FUSE_METHOD_NAME, &[AbiValue::Address(other)])?,
        ),
        3 => (
            STAKE_CONTRACT,
            znn(),
            coins(rng.gen_range(1..20u64)),
            pack(
                &ABI_STAKE,
                STAKE_METHOD_NAME,
                &[AbiValue::Int64(MONTH_SEC * rng.gen_range(1..13i64))],
            )?,
        ),
        4 => (
            TOKEN_CONTRACT,
            znn(),
            coins(1),
            pack(
                &ABI_TOKEN,
                ISSUE_METHOD_NAME,
                &[
                    AbiValue::from(format!("Token{tag}").as_str()),
                    AbiValue::from(format!("T{tag}").as_str()),
                    AbiValue::from("traffic.zenon.dev"),
                    AbiValue::BigInt(coins(100)),
                    AbiValue::BigInt(coins(1_000)),
                    AbiValue::Uint8(8),
                    AbiValue::Bool(true),
                    AbiValue::Bool(true),
                    AbiValue::Bool(false),
                ],
            )?,
        ),
        5 => (
            ACCELERATOR_CONTRACT,
            if rng.gen_range(0..2u32) == 0 {
                znn()
            } else {
                qsr()
            },
            coins(rng.gen_range(1..4u64)),
            pack(&ABI_COMMON, DONATE_METHOD_NAME, &[])?,
        ),
        6 => (
            PILLAR_CONTRACT,
            znn(),
            I512::ZERO,
            pack(
                &ABI_PILLARS,
                DELEGATE_METHOD_NAME,
                &[AbiValue::from(pillars[rng.gen_range(0..pillars.len())])],
            )?,
        ),
        7 => (
            HTLC_CONTRACT,
            znn(),
            coins(rng.gen_range(1..4u64)),
            pack(
                &ABI_HTLC,
                CREATE_HTLC_METHOD_NAME,
                &[
                    AbiValue::Address(other),
                    AbiValue::Int64(now + 3_600),
                    AbiValue::Uint8(0),
                    AbiValue::Uint8(32),
                    AbiValue::Bytes(vec![tag as u8; 32]),
                ],
            )?,
        ),
        8 => (
            ACCELERATOR_CONTRACT,
            znn(),
            coins(1),
            pack(
                &ABI_ACCELERATOR,
                CREATE_PROJECT_METHOD_NAME,
                &[
                    AbiValue::from(format!("Project {tag}").as_str()),
                    AbiValue::from("made by the mixed net"),
                    AbiValue::from("project.zenon.dev"),
                    AbiValue::BigInt(coins(100)),
                    AbiValue::BigInt(coins(1_000)),
                ],
            )?,
        ),
        9 => (
            if rng.gen_range(0..2u32) == 0 {
                PILLAR_CONTRACT
            } else {
                SENTINEL_CONTRACT
            },
            qsr(),
            coins(rng.gen_range(1..9u64)),
            pack(&ABI_COMMON, DEPOSIT_QSR_METHOD_NAME, &[])?,
        ),
        10 => (
            if rng.gen_range(0..2u32) == 0 {
                PILLAR_CONTRACT
            } else {
                SENTINEL_CONTRACT
            },
            znn(),
            I512::ZERO,
            pack(&ABI_COMMON, WITHDRAW_QSR_METHOD_NAME, &[])?,
        ),
        _ => (
            [PILLAR_CONTRACT, STAKE_CONTRACT, SENTINEL_CONTRACT][rng.gen_range(0..3usize)],
            znn(),
            I512::ZERO,
            pack(&ABI_COMMON, COLLECT_REWARD_METHOD_NAME, &[])?,
        ),
    })
}

/// One signed block for each of `accounts` on the chain of `rpc`: every third one receives what
/// waits for it, if anything does, and the others make a call that `rng` chooses.
pub async fn blocks(
    rpc: &RpcClient,
    rng: &mut StdRng,
    accounts: &[TestAccount],
    round: u64,
) -> Result<Vec<AccountBlock>> {
    let now = rpc.frontier_momentum().await?.timestamp;
    let mut out = Vec::new();
    for (i, account) in accounts.iter().enumerate() {
        if (round + i as u64).is_multiple_of(3) {
            let waiting = rpc.unreceived_blocks(account.address).await?;
            if let Some(hash) = waiting
                .first()
                .and_then(|b| b.get("hash"))
                .and_then(Value::as_str)
            {
                out.push(
                    account
                        .build_block(
                            rpc,
                            BLOCK_TYPE_USER_RECEIVE,
                            Address::ZERO,
                            ZenonTokenStandard::ZERO,
                            I512::ZERO,
                            Vec::new(),
                            Hash::from_hex_panic(hash),
                            None,
                        )
                        .await?,
                );
                continue;
            }
        }
        let tag = round * 100 + i as u64;
        let (to, zts, amount, data) = choose(rng, accounts, tag, now)?;
        out.push(
            account
                .build_block(
                    rpc,
                    BLOCK_TYPE_USER_SEND,
                    to,
                    zts,
                    amount,
                    data,
                    Hash::ZERO,
                    None,
                )
                .await?,
        );
    }
    Ok(out)
}
