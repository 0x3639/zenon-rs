//! The `Update` calls a pillar sends to the embedded contracts, as go-zenon-v1 sends them.

use zenon_abi::definition::{ABI_COMMON, UPDATE_METHOD_NAME};
use zenon_common::params::ProtocolParams;
use zenon_common::types::Hash;
use zenon_node::mock::{new_mock_zenon_with_params, MockEvent, MockZenon};
use zenon_node::zenon::Zenon;

/// go-zenon-v1's updater builds, hashes and signs the block itself
/// (`internal/pillar/updater.go`, `buildAndSubmitUpdate`) and `ApplyBlock` does not fill in the
/// changes hash of a user's block, so the block is stored and published without one.
#[test]
fn update_blocks_have_no_changes_hash() {
    let z = new_mock_zenon_with_params(ProtocolParams::alphanet().with_update_min_num_momentums(5));
    z.insert_momentums_to(6);

    let update = ABI_COMMON.pack_method(UPDATE_METHOD_NAME, &[]).unwrap();
    let store = z.chain().get_frontier_momentum_store().unwrap();
    let mut updates = 0;
    for event in z.events() {
        let MockEvent::AccountBlockInserted { header, data, .. } = event else {
            continue;
        };
        if data != update {
            continue;
        }
        let block = store
            .get_account_block_by_hash(header.hash_height.hash)
            .unwrap()
            .expect("the update is in momentum 6");
        assert_eq!(block.changes_hash, Hash::ZERO, "{}", block.to_address);
        updates += 1;
    }
    assert_eq!(updates, 4);
    z.stop_panic();
}
