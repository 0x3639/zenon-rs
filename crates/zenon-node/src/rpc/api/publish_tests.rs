//! `ledger.publishRawTransaction` against go-zenon-v1 `internal/rpc/api_ledger.go`.

use std::sync::Arc;

use zenon_common::math::WireInt;
use zenon_common::types::ZNN_TOKEN_STANDARD;
use zenon_genesis::mock as g;
use zenon_nom::{AccountBlock as NomAccountBlock, BLOCK_TYPE_USER_SEND};
use zenon_vm::SignFunc;

use crate::rpc::api::ledger::LedgerApi;
use crate::rpc::api::ledger_types::AccountBlock;
use crate::zenon::mock::{new_mock_zenon, MockEvent, MockZenonImpl};
use crate::zenon::Zenon;

/// A signed ZNN send that extends `from`'s chain, as a wallet would submit it.
fn signed_send(z: &MockZenonImpl, from: &g::MockKeyPair, amount: u64) -> NomAccountBlock {
    let mut template = NomAccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: from.address,
        to_address: g::USER2.address,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from_u64(amount),
        ..Default::default()
    };
    let from = from.clone();
    let sign: Box<SignFunc> =
        Box::new(move |data| Ok((from.sign(data).to_vec(), from.address, from.public.to_vec())));
    z.supervisor()
        .generate_from_template(&mut template, Some(&*sign))
        .unwrap()
        .block
}

fn publish(z: &Arc<MockZenonImpl>, block: &NomAccountBlock) -> Result<(), String> {
    let block = AccountBlock {
        block: block.copy(),
        ..Default::default()
    };
    LedgerApi::new(Arc::clone(z) as Arc<dyn Zenon>)
        .publish_raw_transaction(Some(block))
        .map_err(|err| format!("{} {err}", err.code()))
}

fn inserted(z: &MockZenonImpl) -> usize {
    z.events()
        .iter()
        .filter(|event| matches!(event, MockEvent::AccountBlockInserted { .. }))
        .count()
}

/// A client that submits a block again is told that all is well.
#[test]
fn block_already_in_the_pool_is_accepted_without_inserting_it_again() {
    let z = new_mock_zenon();
    let block = signed_send(&z, &g::USER1, 100);
    publish(&z, &block).unwrap();
    assert_eq!(inserted(&z), 1);
    publish(&z, &block).unwrap();
    assert_eq!(inserted(&z), 1);
    let pending = z
        .chain()
        .get_uncommitted_account_blocks_by_address(block.address);
    assert_eq!(pending.len(), 1);
}
