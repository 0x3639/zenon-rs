//! Selection before Dynamic Plasma: the same as with it but for the price and the number of blocks
//! (go-zenon-v1 `internal/pillar/pillar_test.go`, `IsDP: false`). Most of these tests drove the
//! account pool's own filter before go-zenon-v1's single selector replaced it.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use zenon_common::math::WireInt;
use zenon_common::types::{Address, PLASMA_CONTRACT, STAKE_CONTRACT, TOKEN_CONTRACT};
use zenon_nom::{
    AccountBlock, DescendantBlocks, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_pow::DpError;
use zenon_protocol::MAX_DETAILED_MOMENTUM_WIRE_SIZE;

use crate::content_selector::{
    block_wire_size, content_entry_size, new_legacy_momentum_content_selector,
    worst_case_momentum_header_size, ContentSelector, Rules, LIST_PREFIX_ALLOWANCE,
};

fn user(n: u8) -> Address {
    let mut raw = [0u8; 20];
    raw[19] = n;
    Address(raw)
}

fn pending(address: Address, height: u64, block_type: u64, data_len: usize) -> AccountBlock {
    let mut block = AccountBlock {
        address,
        block_type,
        height,
        data: vec![0u8; data_len],
        ..Default::default()
    };
    block.hash = block.compute_hash();
    block
}

fn paying(address: Address, height: u64, total: u64, base: u64) -> AccountBlock {
    let mut block = pending(address, height, BLOCK_TYPE_USER_SEND, 0);
    block.base_plasma = base;
    block.total_plasma = total;
    block
}

fn select(max_blocks: usize, blocks: &[AccountBlock]) -> Vec<AccountBlock> {
    new_legacy_momentum_content_selector(max_blocks).content(blocks)
}

/// `want` is chosen out of `blocks`, whatever the order between accounts, and each account's
/// blocks come in the order of their heights.
fn expect_selected(max_blocks: usize, blocks: &[AccountBlock], want: &[&AccountBlock]) {
    let got = select(max_blocks, blocks);
    let by_account = |blocks: &[&AccountBlock]| {
        let mut accounts: BTreeMap<Address, Vec<_>> = BTreeMap::new();
        for block in blocks {
            let chain = accounts.entry(block.address).or_default();
            chain.push(block.identifier());
        }
        accounts
    };
    assert_eq!(
        by_account(&got.iter().collect::<Vec<_>>()),
        by_account(want)
    );
}

#[test]
fn the_most_plasma_per_base_plasma_comes_first() {
    // Best 100 of 120: each account pays another ratio, over two base plasmas.
    let blocks: Vec<AccountBlock> = (0..120)
        .map(|n| {
            let base = if n % 2 == 0 { 21_000 } else { 89_000 };
            paying(user(n), 1, base + base / 1_000 * u64::from(n) * 7, base)
        })
        .collect();
    let got = select(100, &blocks);
    let best: Vec<Address> = (20..120).rev().map(user).collect();
    assert_eq!(got.iter().map(|b| b.address).collect::<Vec<_>>(), best);
}

#[test]
fn the_larger_hash_breaks_a_tie() {
    let mut blocks: Vec<AccountBlock> = (0..105)
        .map(|n| {
            paying(
                user(n),
                1,
                2 * 21_000 * (1 + u64::from(n % 3)),
                21_000 * (1 + u64::from(n % 3)),
            )
        })
        .collect();
    let got = select(100, &blocks);
    blocks.sort_by_key(|block| Reverse(block.hash));
    assert_eq!(got, blocks[..100]);
}

#[test]
fn compare_block_priority_before_dynamic_plasma() {
    let rules = Rules::Legacy { max_blocks: 100 };
    let higher = |a: (u64, u64), b: (u64, u64)| {
        rules.higher_price(&paying(user(1), 1, a.0, a.1), &paying(user(2), 1, b.0, b.1))
    };
    assert_eq!(higher((3, 1), (5, 2)), Ok(()));
    assert_eq!(higher((5, 2), (3, 1)), Err(DpError::BlockPriceWorse));
    assert_eq!(higher((6, 2), (3, 1)), Err(DpError::BlockPriceSame));
    // The products don't fit 64 bits.
    assert_eq!(higher((u64::MAX, 2), (u64::MAX, 3)), Ok(()));
    // Without a base plasma the plasma alone counts.
    assert_eq!(higher((3, 0), (2, 1)), Ok(()));
    assert_eq!(higher((2, 1), (3, 0)), Err(DpError::BlockPriceWorse));
    assert_eq!(higher((3, 0), (3, 1)), Err(DpError::BlockPriceSame));
}

#[test]
fn a_momentum_has_room_for_a_number_of_blocks() {
    let blocks: Vec<AccountBlock> = (1..=3)
        .map(|height| pending(user(1), height, BLOCK_TYPE_USER_SEND, 0))
        .collect();
    expect_selected(2, &blocks, &[&blocks[0], &blocks[1]]);
}

/// A contract's receive is confirmed together with the sends it made or not at all, and one that
/// does not fit only keeps back its own contract.
#[test]
fn a_contract_batch_without_room_keeps_back_nobody_else() {
    let batch = |contract, sends: u64| {
        let mut blocks: Vec<AccountBlock> = (1..=sends)
            .map(|height| pending(contract, height, BLOCK_TYPE_CONTRACT_SEND, 0))
            .collect();
        let mut receive = pending(contract, sends + 1, BLOCK_TYPE_CONTRACT_RECEIVE, 8);
        receive.descendant_blocks = DescendantBlocks(blocks.clone());
        receive.hash = receive.compute_hash();
        blocks.push(receive);
        blocks
    };
    let (large, small) = (batch(PLASMA_CONTRACT, 3), batch(TOKEN_CONTRACT, 1));
    let behind_large = pending(PLASMA_CONTRACT, 5, BLOCK_TYPE_CONTRACT_RECEIVE, 8);
    let users = [
        pending(user(1), 1, BLOCK_TYPE_USER_RECEIVE, 0),
        pending(user(2), 1, BLOCK_TYPE_USER_RECEIVE, 0),
    ];
    let mut blocks = large.clone();
    blocks.push(behind_large);
    blocks.extend(small.clone());
    blocks.extend(users.clone());

    expect_selected(2, &large, &[]);
    let [a, b] = &users;
    let first_user = if a.hash > b.hash { a } else { b };
    expect_selected(3, &blocks, &[&small[0], &small[1], first_user]);
}

/// With no room for all contracts, those with the lower address go first.
#[test]
fn contracts_are_served_in_the_order_of_the_pool() {
    let mut contracts = [PLASMA_CONTRACT, TOKEN_CONTRACT, STAKE_CONTRACT];
    contracts.sort_unstable();
    let blocks: Vec<AccountBlock> = contracts
        .iter()
        .flat_map(|contract| {
            (1..=2).map(|height| pending(*contract, height, BLOCK_TYPE_CONTRACT_RECEIVE, 8))
        })
        .chain([paying(user(1), 1, 1 << 40, 21_000)])
        .collect();
    assert_eq!(select(3, &blocks), blocks[..3]);
}

#[test]
fn an_oversized_block_keeps_back_nobody_else() {
    let oversized = pending(
        user(1),
        1,
        BLOCK_TYPE_USER_RECEIVE,
        MAX_DETAILED_MOMENTUM_WIRE_SIZE,
    );
    let b1 = pending(user(2), 1, BLOCK_TYPE_USER_SEND, 16);
    let b2 = pending(user(2), 2, BLOCK_TYPE_USER_RECEIVE, 16);
    let c1 = pending(user(3), 1, BLOCK_TYPE_USER_SEND, 16);
    for place in 0..=3 {
        let mut blocks = vec![b1.clone(), b2.clone(), c1.clone()];
        blocks.insert(place, oversized.clone());
        expect_selected(100, &blocks, &[&b1, &b2, &c1]);
    }
    expect_selected(100, &[oversized], &[]);
}

#[test]
fn an_oversized_block_keeps_back_those_above_it() {
    let a1 = pending(user(1), 1, BLOCK_TYPE_USER_SEND, 16);
    let a2 = pending(
        user(1),
        2,
        BLOCK_TYPE_USER_RECEIVE,
        MAX_DETAILED_MOMENTUM_WIRE_SIZE,
    );
    let a3 = pending(user(1), 3, BLOCK_TYPE_USER_SEND, 16);
    let b1 = pending(user(2), 1, BLOCK_TYPE_USER_SEND, 16);
    let blocks = [a1.clone(), a2, a3, b1.clone()];
    expect_selected(100, &blocks, &[&a1, &b1]);
}

#[test]
fn an_oversized_contract_batch_is_left_out_whole() {
    let send1 = pending(
        PLASMA_CONTRACT,
        1,
        BLOCK_TYPE_CONTRACT_SEND,
        MAX_DETAILED_MOMENTUM_WIRE_SIZE,
    );
    let send2 = pending(PLASMA_CONTRACT, 2, BLOCK_TYPE_CONTRACT_SEND, 16);
    let mut receive = pending(PLASMA_CONTRACT, 3, BLOCK_TYPE_CONTRACT_RECEIVE, 8);
    receive.descendant_blocks = DescendantBlocks(vec![send1.clone(), send2.clone()]);
    receive.hash = receive.compute_hash();
    let u1 = pending(user(2), 1, BLOCK_TYPE_USER_SEND, 16);
    expect_selected(100, &[send1, send2, receive, u1.clone()], &[&u1]);
}

#[test]
fn the_byte_budget_is_used_to_the_last_byte() {
    let total = |block: &AccountBlock| -> usize {
        worst_case_momentum_header_size()
            + LIST_PREFIX_ALLOWANCE
            + block_wire_size(block).unwrap()
            + content_entry_size(block)
    };
    let large = |len| AccountBlock {
        data: vec![0; len],
        ..paying(user(1), 1, 42_000, 21_000)
    };
    let probe = large(8 * 1000 * 1000);
    let exact_len = probe.data.len() + MAX_DETAILED_MOMENTUM_WIRE_SIZE - total(&probe);
    let exact = large(exact_len);
    assert_eq!(total(&exact), MAX_DETAILED_MOMENTUM_WIRE_SIZE);
    assert_eq!(select(100, std::slice::from_ref(&exact)), [exact]);

    // One byte more is too much, also for an empty momentum, and the next block has its turn.
    let over = large(exact_len + 1);
    let other = paying(user(2), 1, 21_000, 21_000);
    assert_eq!(select(100, std::slice::from_ref(&over)), []);
    assert_eq!(select(100, &[over, other.clone()]), [other]);
}

#[test]
fn a_block_that_cannot_be_encoded_keeps_back_nobody_else() {
    let mut receive = pending(PLASMA_CONTRACT, 1, BLOCK_TYPE_CONTRACT_RECEIVE, 8);
    receive.descendant_blocks = DescendantBlocks(vec![AccountBlock::default()]);
    expect_selected(100, std::slice::from_ref(&receive), &[&receive]);

    let mut bad = pending(user(1), 1, BLOCK_TYPE_USER_SEND, 8);
    bad.amount = WireInt::from_i64(-1);
    let good = pending(user(2), 1, BLOCK_TYPE_USER_SEND, 8);
    expect_selected(100, &[bad, good.clone()], &[&good]);
}

#[test]
fn a_full_momentum_still_takes_the_small_blocks_that_fit() {
    // The best price first, so that the small one comes after the one without room.
    let blocks = [(5 << 20, 3), (4 << 20, 2), (16, 1)].map(|(len, price)| AccountBlock {
        data: vec![0; len],
        ..paying(user(price as u8), 1, 21_000 * price, 21_000)
    });
    let [first, _, small] = blocks.clone();
    assert_eq!(select(100, &blocks), [first, small]);
}

#[test]
fn many_accounts_next_to_an_oversized_receive() {
    let mut blocks = vec![pending(
        user(1),
        1,
        BLOCK_TYPE_USER_RECEIVE,
        MAX_DETAILED_MOMENTUM_WIRE_SIZE,
    )];
    for n in 2..8 {
        for height in 1..=2 {
            blocks.push(pending(user(n), height, BLOCK_TYPE_USER_SEND, 16));
        }
    }
    let all_but_first: Vec<&AccountBlock> = blocks[1..].iter().collect();
    expect_selected(100, &blocks, &all_but_first);
}

/// What is selected if `invalid` fails when it is executed again, and which blocks are executed.
fn select_without(
    max_blocks: usize,
    blocks: &[AccountBlock],
    invalid: &AccountBlock,
) -> (Vec<AccountBlock>, Vec<AccountBlock>) {
    let mut executed = Vec::new();
    let is_valid = |block: &AccountBlock| {
        executed.push(block.clone());
        block != invalid
    };
    let selected =
        new_legacy_momentum_content_selector(max_blocks).content_owned(blocks.to_vec(), is_valid);
    (selected, executed)
}

#[test]
fn a_block_that_is_no_longer_valid_keeps_back_those_above_it() {
    let base = 21_000;
    let a = [1, 2, 3].map(|height| paying(user(1), height, 3 * base, base));
    let [b, c] = [2, 1].map(|price| paying(user(1 + price as u8), 1, price * base, base));
    let blocks = [a.to_vec(), vec![b.clone(), c]].concat();
    let (selected, executed) = select_without(2, &blocks, &a[1]);
    assert_eq!(selected, [a[0].clone(), b.clone()], "it takes no room");
    assert_eq!(executed, [a[0].clone(), a[1].clone(), b]);
}

#[test]
fn a_receive_that_is_no_longer_valid_keeps_back_its_contract() {
    let batch = |contract, height| {
        let send = pending(contract, height, BLOCK_TYPE_CONTRACT_SEND, 0);
        let mut receive = pending(contract, height + 1, BLOCK_TYPE_CONTRACT_RECEIVE, 8);
        receive.descendant_blocks = DescendantBlocks(vec![send.clone()]);
        receive.hash = receive.compute_hash();
        [send, receive]
    };
    let [first, above] = [1, 3].map(|height| batch(PLASMA_CONTRACT, height));
    let other = batch(TOKEN_CONTRACT, 1);
    let blocks = [first.clone(), above, other.clone()].concat();
    let (selected, executed) = select_without(2, &blocks, &first[1]);
    assert_eq!(selected, other, "it takes no room");
    assert_eq!(executed, [first[1].clone(), other[1].clone()]);
}
