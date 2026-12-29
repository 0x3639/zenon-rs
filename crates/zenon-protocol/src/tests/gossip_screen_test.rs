//! What is refused of a gossip message before a signature or proof of work is checked
//! (go-zenon-v1 `internal/protocol/rebroadcast_internal_test.go`).

use std::sync::Arc;

use zenon_chain::ChainError;
use zenon_common::cancel::CancellationToken;
use zenon_common::math::WireInt;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{PLASMA_CONTRACT, ZERO_TOKEN_STANDARD};
use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_RECEIVE};
use zenon_vm::canonical_base_plasma_with_params;
use zenon_vm::verifier::VerifierError;

use crate::interfaces::TxPool;
use crate::rebroadcast::tests::{key, small_momentums, Node};

/// Hands `block` in as a peer does, and returns why it was refused.
fn refusal(node: &Node, block: &AccountBlock) -> String {
    let admission = node
        .f
        .bridge
        .add_account_blocks(std::slice::from_ref(block), &CancellationToken::new());
    assert_eq!(admission.admitted, [0; 0]);
    admission.refusal.expect("refused").to_string()
}

fn with_bad_signature(mut block: AccountBlock) -> AccountBlock {
    block.signature[0] ^= 1;
    block
}

/// Port of `TestCheapGossipPreCheckRejectsUnderpricedBeforeApplyBlock`.
#[tokio::test]
async fn an_underpriced_block_is_refused_before_its_signature_is_checked() {
    let node = Node::at_three(2, small_momentums());
    let bad_signature = VerifierError::AbSignatureInvalid.to_string();
    let too_cheap = with_bad_signature(node.send_with(&key(0), 1_000, Vec::new()));
    let price = ChainError::BlockPriceTooSmall.to_string();
    assert_eq!(refusal(&node, &too_cheap), price);

    // Each byte of data has its price as well.
    let data = with_bad_signature(node.send_with(&key(0), 27_799, vec![7; 100]));
    assert_eq!(refusal(&node, &data), price);
    let paid = with_bad_signature(node.send_with(&key(0), 27_800, vec![7; 100]));
    assert!(refusal(&node, &paid).contains(&bad_signature));

    // Of an account with pending blocks it may be one that replaces another, which the pool judges.
    node.pending(&key(0), 1, 21_000);
    assert!(refusal(&node, &too_cheap).contains(&bad_signature));
}

/// A block that is in the chain already costs one lookup, whatever a peer has done to its copy.
#[tokio::test]
async fn a_committed_block_is_not_checked_again() {
    let node = Node::at_three(1, small_momentums());
    let blocks = node.pending(&key(0), 1, 21_000);
    node.commit(&blocks);
    let confirmed = ChainError::AccountHeightAlreadyConfirmed.to_string();
    let changed = with_bad_signature(blocks[0].clone());
    assert_eq!(refusal(&node, &changed), confirmed);
}

/// Port of `TestMinUserBlockBasePlasmaIsStrictLowerBound`: no block is refused for a price that the
/// pool would accept.
#[tokio::test]
async fn the_smallest_base_plasma_is_never_above_the_real_one() {
    let node = Node::at_three(1, small_momentums());
    // Fuse(address): a selector and an address.
    let mut fuse = vec![0; 36];
    fuse[..4].copy_from_slice(&[0x5a, 0xc9, 0x42, 0xe8]);

    let send = |data| node.send_with(&key(0), 21_000, data);
    let mut receive = send(Vec::new());
    receive.block_type = BLOCK_TYPE_USER_RECEIVE;
    receive.token_standard = ZERO_TOKEN_STANDARD;
    receive.amount = WireInt::default();
    let mut embedded = send(fuse);
    embedded.to_address = PLASMA_CONTRACT;

    let cases = [
        (receive, 21_000, 21_000),
        (send(Vec::new()), 21_000, 21_000),
        (send(vec![0; 100]), 27_800, 27_800),
        (send(vec![0; 16_384]), 1_135_112, 1_135_112),
        (embedded, 52_500, 54_676),
    ];
    for (block, smallest, real) in cases {
        let params = Arc::new(ProtocolParams::default());
        let canonical = canonical_base_plasma_with_params(&node.f.chain, &block, params).unwrap();
        assert_eq!(canonical, real);
        assert_eq!(zenon_pow::dp::min_base_plasma(&block), smallest);
    }
    // Too much data is for the verifier to refuse.
    let too_big = send(vec![0; 16_385]);
    assert_eq!(zenon_pow::dp::min_base_plasma(&too_big), 21_000);
}
