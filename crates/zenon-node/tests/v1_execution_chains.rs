//! Imports chains that go-zenon-v1 produced and compares the execution of the embedded contracts.
//!
//! `testdata/execution_chains/<name>.chain` holds, in order, every momentum the Go node made (wire
//! bytes) and the user blocks it refused in between; `<name>.json` holds the genesis, the protocol
//! parameters and the SHA3-256 of the Go node's final state. `tools/go-oracle/execdiff/vectors.sh`
//! writes both. The import recomputes every contract receive with its descendants and every
//! `ChangesHash`, so a chain that imports was executed with the same results as in Go.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use zenon_chain::{ChainError, PriceGrace};
use zenon_common::crypto::{sha3_256, Sha3Stream};
use zenon_common::encoding::hex::encode_hex;
use zenon_common::types::is_embedded_address;
use zenon_nom::{
    decode_account_block, decode_detailed_momentum, encode_account_block, encode_detailed_momentum,
    AccountBlock, AccountBlockTransaction, DetailedMomentum, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_vm::verifier::VerifierError;
use zenon_wallet::KeyPair;

#[path = "v1_execution/chain_cache.rs"]
mod chain_cache;
#[path = "v1_execution/old_points.rs"]
mod old_points;
#[path = "v1_execution/rollback.rs"]
mod rollback;
mod v1_execution;
use v1_execution::{Failure, Node};

const MOMENTUM: u8 = 1;
const REFUSED_BLOCK: u8 = 2;

struct Chain {
    header: Value,
    records: Vec<(u8, Vec<u8>)>,
}

impl Chain {
    fn load(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/execution_chains");
        let header = std::fs::read(dir.join(format!("{name}.json"))).expect("vector header");
        let bytes = std::fs::read(dir.join(format!("{name}.chain"))).expect("vector chain");
        let mut records = Vec::new();
        let mut rest = bytes.as_slice();
        while let Some((head, tail)) = rest.split_first_chunk::<5>() {
            let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
            let (record, tail) = tail.split_at(len);
            records.push((head[0], record.to_vec()));
            rest = tail;
        }
        assert!(rest.is_empty(), "{name}.chain ends inside a record");
        Self {
            header: serde_json::from_slice(&header).expect("header JSON"),
            records,
        }
    }

    fn count(&self, key: &str) -> u64 {
        self.header[key]
            .as_u64()
            .unwrap_or_else(|| panic!("{key} missing"))
    }

    /// The momentums of the chain, without the refused blocks between them.
    fn momentums(&self) -> impl Iterator<Item = (&[u8], DetailedMomentum)> {
        let records = self.records.iter().filter(|(kind, _)| *kind == MOMENTUM);
        records.map(|(_, wire)| (wire.as_slice(), read_momentum(wire).expect("momentum")))
    }

    fn start(&self) -> Node {
        let genesis = self.header["genesis"].as_str().expect("genesis");
        Node::start(&self.header["params"], genesis).expect("node at genesis")
    }

    /// Replays the chain and compares it with what go-zenon-v1 recorded.
    fn check(&self) -> Result<(), String> {
        let node = self.start();
        let (mut momentums, mut refused, mut accepted, mut reverted) = (0, 0, 0, 0);
        for (kind, wire) in &self.records {
            if *kind == REFUSED_BLOCK {
                // The verdict has to be one on a block, not on bytes that are none.
                read_block(wire)
                    .ok_or_else(|| format!("record of no readable block: {}", encode_hex(wire)))?;
                match node.submit(wire, PriceGrace::Strict) {
                    Err(Failure::Refused(_)) => {}
                    Err(Failure::Broken(e)) => return Err(e),
                    Ok(()) => {
                        return Err(format!(
                            "a user block that Go refused after momentum {} was accepted: {}",
                            momentums + 1,
                            encode_hex(wire)
                        ))
                    }
                }
                refused += 1;
                continue;
            }
            assert_eq!(*kind, MOMENTUM, "record kind");
            let detailed = read_momentum(wire).ok_or("record of no readable momentum")?;
            node.import(wire, slot(&detailed))
                .map_err(|e| format!("momentum {}: {e}", momentums + 2))?;
            momentums += 1;
            for block in &detailed.account_blocks {
                if block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE {
                    match block.data.as_slice() {
                        [0, 0, 0, 0, 0, 0, 0, 1] => accepted += 1,
                        [0, 0, 0, 0, 0, 0, 0, 2] => reverted += 1,
                        other => return Err(format!("receive result {other:?}")),
                    }
                }
            }
        }
        let (entries, digest) = state(&node);
        let found = [
            ("momentums", momentums),
            ("refused_blocks", refused),
            ("receives_accepted", accepted),
            ("receives_reverted", reverted),
            ("state_entries", entries),
        ];
        for (key, value) in found {
            if self.count(key) != value {
                return Err(format!("{key}: {value}, recorded {}", self.count(key)));
            }
        }
        if self.header["state_sha3_256"] != digest {
            return Err(format!("the final state differs: SHA3-256 {digest}"));
        }
        Ok(())
    }
}

/// The momentum in `wire`, or `None` if these are not exactly the bytes of one.
fn read_momentum(wire: &[u8]) -> Option<DetailedMomentum> {
    let detailed = decode_detailed_momentum(wire).ok()?;
    (encode_detailed_momentum(&detailed).ok()? == wire).then_some(detailed)
}

/// The user block in `wire`, or `None` if these are not exactly the bytes of one.
fn read_block(wire: &[u8]) -> Option<AccountBlock> {
    let block = decode_account_block(wire).ok()?;
    (encode_account_block(&block).ok()? == wire).then_some(block)
}

/// The slot of a recorded momentum: the time at which the Go node made it.
fn slot(detailed: &DetailedMomentum) -> i64 {
    i64::try_from(detailed.momentum.timestamp_unix).expect("Unix time")
}

fn state(node: &Node) -> (u64, String) {
    let mut hash = Sha3Stream::new();
    let entries = node
        .dump(|line| hash.update(line.as_bytes()))
        .expect("state dump");
    (entries, encode_hex(&hash.finalize()))
}

fn import_and_compare(name: &str) {
    let chain = Chain::load(name);
    if let Err(e) = chain.check() {
        panic!("{name} ({}): {e}", chain.header["command"]);
    }
}

#[test]
fn boundary_chain_without_dynamic_plasma_matches_go() {
    import_and_compare("boundary_without_dp");
}

#[test]
fn boundary_chain_with_all_sporks_matches_go() {
    import_and_compare("boundary_all_sporks");
}

#[test]
fn random_chain_without_dynamic_plasma_matches_go() {
    import_and_compare("random_without_dp");
}

#[test]
fn random_chain_with_all_sporks_matches_go() {
    import_and_compare("random_all_sporks");
}

/// In this chain contract receives and their sends hold bytes that no block hash covers: plasma, a key and
/// a signature, a `ChangesHash`, and sends that are not what their hash says. Such a momentum is valid
/// below the height of the contract receive rules, and its `ChangesHash` covers these bytes.
const FOREIGN: &str = "foreign_contract_blocks";

#[test]
fn chain_with_foreign_contract_blocks_matches_go() {
    import_and_compare(FOREIGN);
}

fn contract_receives(detailed: &DetailedMomentum) -> impl Iterator<Item = &AccountBlock> {
    let blocks = detailed.account_blocks.iter();
    blocks.filter(|b| b.block_type == BLOCK_TYPE_CONTRACT_RECEIVE)
}

/// The blocks of `detailed`, already imported, at whose height the store has another one now.
fn blocks_without_a_place(node: &Node, detailed: &DetailedMomentum) -> usize {
    let store = node.chain.get_frontier_momentum_store().expect("a store");
    let stored = |header| store.get_account_block(header).expect("read a block");
    let headers = detailed.account_blocks.iter().map(AccountBlock::header);
    headers.filter(|header| stored(*header).is_none()).count()
}

/// What `node` itself makes of the block that `foreign` receives, unless `foreign` acknowledges an older
/// momentum. It has to be in the pool before the next one of the same contract is made.
fn own_receive(node: &Node, foreign: &AccountBlock) -> Option<AccountBlockTransaction> {
    let store = node.chain.get_frontier_momentum_store().expect("a store");
    let send = store.get_account_block_by_hash(foreign.from_block_hash);
    let send = send.expect("read the send");
    let send = send.expect("the send is in an earlier momentum");
    let own = node.supervisor.generate_auto_receive(&send);
    let own = own.expect("a receive").transaction;
    (own.block.hash == foreign.hash).then_some(own)
}

fn add_to_pool(node: &Node, own: AccountBlockTransaction) {
    let insert = node.chain.acquire_insert("the own receive");
    let strict = PriceGrace::Strict;
    let added = node
        .chain
        .add_account_block_transaction_with_grace(&insert, own, strict);
    insert.unlock();
    added.expect("the pool takes the own receive");
}

/// The chain has a send with another value than the contract gave it for every field that go-zenon-v1
/// leaves open. These are all but the version, the chain identifier and the acknowledged momentum, which
/// it checks, and the hash, which the hash of the receive covers. A new chain without them would not notice
/// much.
#[test]
fn the_foreign_chain_has_every_kind_of_send() {
    let chain = Chain::load(FOREIGN);
    let node = chain.start();
    let mut found = BTreeMap::new();
    let mut count =
        |what: &'static str, is: bool| *found.entry(what).or_insert(0) += usize::from(is);
    let mut without_a_place = 0;
    for (wire, detailed) in chain.momentums() {
        for receive in contract_receives(&detailed) {
            let own_receive = own_receive(&node, receive);
            let own_receive = own_receive.expect("a node makes the receives of this chain itself");
            let own_sends = &own_receive.block.descendant_blocks;
            assert_eq!(receive.descendant_blocks.len(), own_sends.len());
            let sends = receive.descendant_blocks.iter().zip(own_sends.iter());
            for (n, (send, own)) in sends.enumerate() {
                assert_eq!((send.version, send.hash), (own.version, own.hash));
                assert_eq!(send.chain_identifier, own.chain_identifier);
                assert_eq!(send.momentum_acknowledged, own.momentum_acknowledged);

                count("a type", send.block_type != own.block_type);
                count("another block before it", {
                    send.previous_hash != own.previous_hash
                });
                count("a height before its own", send.height < own.height);
                count("a height after the receive", send.height > receive.height);
                count("the height of the receive", send.height == receive.height);
                count("the greatest height", send.height == u64::MAX);
                count("a sender", send.address != own.address);
                count("a recipient", send.to_address != own.to_address);
                count("an amount", send.amount != own.amount);
                count("a token", send.token_standard != own.token_standard);
                count("a received block", {
                    send.from_block_hash != own.from_block_hash
                });
                count("sends of its own", !send.descendant_blocks.is_empty());
                count("data", send.data != own.data);
                count("fused plasma", send.fused_plasma != own.fused_plasma);
                count("a difficulty", send.difficulty != own.difficulty);
                count("a nonce", send.nonce != own.nonce);
                count("base plasma", send.base_plasma != own.base_plasma);
                count("total plasma", send.total_plasma != own.total_plasma);
                count("a changes hash", send.changes_hash != own.changes_hash);
                count("a key", !send.public_key.is_empty());
                count("a key that is too long", send.public_key.len() > 32);
                count("a signature", !send.signature.is_empty());
                count("a signature that is too long", send.signature.len() > 64);

                let of_a_user = !is_embedded_address(send.address);
                let kind = send.block_type;
                count("no recipient", {
                    send.to_address.is_zero() && !own.to_address.is_zero()
                });
                count("a user sends", of_a_user && kind == BLOCK_TYPE_USER_SEND);
                count("a user has worked", of_a_user && send.difficulty != 0);
                count("a user receives", {
                    of_a_user && kind == BLOCK_TYPE_USER_RECEIVE
                });
                let received = kind == BLOCK_TYPE_CONTRACT_RECEIVE;
                let here = send.address == receive.address;
                count("the contract receives, too", received && here);
                count("another contract receives", {
                    received && !here && !of_a_user
                });
                let first = n == 0 && own_sends.len() > 1;
                count("a sender for the first of several", first && !here);
            }
            add_to_pool(&node, own_receive);
        }
        node.import(wire, slot(&detailed)).expect("a momentum");
        without_a_place += blocks_without_a_place(&node, &detailed);
    }
    let missing: Vec<_> = found.iter().filter(|(_, count)| **count == 0).collect();
    assert!(missing.is_empty(), "{missing:?} of {found:?}");
    assert!(without_a_place > 0);
}

/// A node that has made the same receives itself, as every pillar does, still stores those of the
/// momentum, byte for byte, and its pool lets its own ones go. The pool never takes the others.
#[test]
fn foreign_contract_blocks_replace_the_own_ones() {
    let chain = Chain::load(FOREIGN);
    let node = chain.start();
    let (mut other_plasma, mut other_sends) = (0, 0);
    for (wire, detailed) in chain.momentums() {
        for foreign in contract_receives(&detailed) {
            let Some(own) = own_receive(&node, foreign) else {
                continue;
            };
            assert_eq!((own.block.base_plasma, own.block.total_plasma), (0, 0));
            if *foreign != own.block {
                // So the pillar, which selects from the pool, can't put it into a momentum of its own.
                let block = encode_account_block(foreign).expect("wire bytes");
                let verdict = node.submit(&block, PriceGrace::Strict);
                assert!(matches!(verdict, Err(Failure::Refused(_))), "{verdict:?}");
            }
            other_plasma += u32::from(foreign.total_plasma != 0);
            other_sends += u32::from(foreign.descendant_blocks != own.block.descendant_blocks);
            add_to_pool(&node, own);
        }
        node.import(wire, slot(&detailed)).expect("a momentum");
        let store = node.chain.get_frontier_momentum_store().expect("a store");
        // Each block goes to the height it names in the account of its receive, over what is there.
        let mut expected = BTreeMap::new();
        for foreign in contract_receives(&detailed) {
            for block in foreign.descendant_blocks.iter().chain([foreign]) {
                expected.insert((foreign.address, block.height), block);
            }
            let pool = node.chain.account_pool();
            let waiting = pool.get_uncommitted_account_blocks_by_address(foreign.address);
            assert!(waiting.is_empty(), "{waiting:?}");
        }
        for ((address, height), block) in expected {
            let stored = store.account_store(address).by_height(height);
            let stored = stored.expect("read a block").expect("a block");
            assert_eq!(
                encode_account_block(&stored).expect("wire bytes"),
                encode_account_block(block).expect("wire bytes"),
                "{address} at height {height}"
            );
        }
    }
    assert!(other_plasma >= 20, "only {other_plasma} receives");
    assert!(other_sends >= 10, "sends of only {other_sends} receives");
    assert_eq!(chain.header["state_sha3_256"], state(&node).1);
}

/// Plasma in a contract receive changes the `ChangesHash` of a momentum below the height of the rules, and
/// from this height on the receive itself is refused. The pool never takes such a receive.
#[test]
fn plasma_in_a_contract_receive_counts_below_the_rules_and_is_refused_above() {
    let chain = Chain::load(FOREIGN);
    let node = chain.start();
    let rules = node.params.contract_receive_rules_enforcement_height;
    let mut checked = Vec::new();
    for (wire, detailed) in chain.momentums() {
        let height = detailed.momentum.height;
        let foreign = contract_receives(&detailed).next();
        if let Some(foreign) = foreign {
            let mut changed = detailed.clone();
            let mut blocks = changed.account_blocks.iter_mut();
            let receive = blocks.find(|b| b.hash == foreign.hash).expect("a receive");
            receive.total_plasma ^= 21_000;
            let (block, has_plasma) = (encode_account_block(receive), receive.total_plasma != 0);
            let momentum = encode_detailed_momentum(&changed).expect("wire bytes");
            let refusal = |verdict| match verdict {
                Err(Failure::Refused(reason)) => reason,
                other => panic!("momentum {height}: {other:?}"),
            };
            let reason = refusal(node.import(&momentum, slot(&detailed)));
            let expected = if height < rules {
                "momentum changes-hash is different"
            } else {
                "account-block base/total plasma must be zero"
            };
            assert!(reason.contains(expected), "momentum {height}: {reason}");
            if has_plasma {
                let block = block.expect("wire bytes");
                let reason = refusal(node.submit(&block, PriceGrace::Strict));
                assert!(reason.contains("plasma must be zero"), "{reason}");
            }
            checked.push(height);
        }
        node.import(wire, slot(&detailed)).expect("a momentum");
    }
    for height in [rules - 1, rules] {
        assert!(checked.contains(&height), "no receive in momentum {height}");
    }
}

/// A dropped node frees its store, whose thread writes to its folder, and then removes the folder.
#[test]
fn a_dropped_node_leaves_nothing_behind() {
    let chain = Chain::load("boundary_all_sporks");
    let node = chain.start();
    let (wire, first) = chain.momentums().next().expect("a momentum");
    node.import(wire, slot(&first)).expect("the first momentum");
    let dir = node.dir.path().to_owned();
    assert!(dir.exists());
    let store_owner = Arc::downgrade(&node.chain.momentum_pool());
    drop(node);
    assert_eq!(store_owner.strong_count(), 0, "the store is still in use");
    assert!(!dir.exists(), "{} is still there", dir.display());
}

/// The first momentum and a user block, given to a node at genesis after `fail`, are not refused: they
/// say nothing about why the node does not take them.
fn check_refuses_nothing_after(fail: impl FnOnce(&Node)) {
    let chain = Chain::load("boundary_all_sporks");
    let node = chain.start();
    let user_send = chain.momentums().find_map(|(_, detailed)| {
        let mut blocks = detailed.account_blocks.into_iter();
        blocks.find(|b| b.block_type == BLOCK_TYPE_USER_SEND)
    });
    let block = encode_account_block(&user_send.expect("a user send")).expect("wire bytes");
    let (wire, first) = chain.momentums().next().expect("a momentum");
    fail(&node);
    let verdicts = [
        node.import(wire, slot(&first)),
        node.submit(&block, PriceGrace::Strict),
    ];
    for verdict in verdicts {
        assert!(matches!(verdict, Err(Failure::Broken(_))), "{verdict:?}");
    }
}

/// A node whose store has ended accepts nothing any more, but that is no verdict on a momentum or block.
#[test]
fn a_node_without_a_store_refuses_nothing() {
    check_refuses_nothing_after(|node| {
        node.chain.momentum_pool().stop().expect("stop the store");
    });
}

/// The same holds for a node whose chain has halted, although its store still works.
#[test]
fn a_node_with_a_halted_chain_refuses_nothing() {
    check_refuses_nothing_after(|node| {
        let insert = node.chain.acquire_insert("halt");
        node.chain
            .halt(&insert, &ChainError::Other("a rollback failed".into()));
    });
}

/// An error in the node itself is no verdict either, whatever the verifier was looking at.
#[test]
fn an_internal_error_of_the_verifier_is_no_refusal() {
    let node = Chain::load("boundary_all_sporks").start();
    let is_refusal = |error| matches!(node.refusal(error), Failure::Refused(_));
    assert!(is_refusal(VerifierError::MProducerInvalid));
    assert!(!is_refusal(VerifierError::InternalSentinel));
    assert!(!is_refusal(VerifierError::descendant_verify(
        VerifierError::internal("no such momentum")
    )));
}

/// The same holds for a node that cannot read its history any more, although it can still write.
#[test]
fn a_node_with_a_damaged_history_refuses_nothing() {
    let chain = Chain::load("boundary_all_sporks");
    let node = chain.start();
    let mut momentums = chain.momentums();
    for (wire, detailed) in momentums.by_ref().take(100) {
        node.import(wire, slot(&detailed)).expect("a momentum");
    }
    // The node reads a momentum from memory until it is written, and from its cache afterwards.
    node.chain.drain_storage().expect("write the history");
    let cache = node.chain.hot_cache();
    cache.clear_at_tx(cache.shard_tx_id(0));
    let segment = node.dir.path().join("history/seg_000000.dat");
    let length = std::fs::metadata(&segment).expect("the history").len();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(&segment)
        .expect("open the history");
    std::io::copy(&mut std::io::repeat(0).take(length), &mut file).expect("overwrite the history");
    drop(file);
    let (wire, next) = momentums.next().expect("one more momentum");
    let verdict = node.import(wire, slot(&next));
    assert!(matches!(verdict, Err(Failure::Broken(_))), "{verdict:?}");
}

/// No pillar is elected between two slots. go-zenon-v1 refuses this momentum with the same words.
#[test]
fn a_momentum_without_a_producer_is_refused() {
    let chain = Chain::load("boundary_all_sporks");
    let node = chain.start();
    let (_, mut first) = chain.momentums().next().expect("a momentum");
    first.momentum.timestamp_unix += 3;
    reseal(&mut first);
    let wire = encode_detailed_momentum(&first).expect("wire bytes");
    match node.import(&wire, slot(&first)) {
        Err(Failure::Refused(reason)) => assert!(
            reason.ends_with("rejected: momentum producer is invalid"),
            "{reason}"
        ),
        other => panic!("{other:?}"),
    }
}

/// Signs a changed momentum again, so that only its content can be the reason to refuse it.
fn reseal(detailed: &mut DetailedMomentum) {
    let producer = (0..4)
        .map(|i| KeyPair::from_seed(sha3_256(format!("exec-diff:prod{i}").as_bytes())))
        .find(|key| key.public.as_slice() == detailed.momentum.public_key)
        .expect("a genesis pillar made this momentum");
    detailed.momentum.hash = detailed.momentum.compute_hash();
    detailed.momentum.signature = producer.sign(detailed.momentum.hash.as_bytes()).to_vec();
}

/// One changed byte is refused, whether it is any byte that leaves a readable momentum, one of a
/// contract receive's `ChangesHash` or one of the `ChangesHash` of a correctly signed momentum. The
/// unchanged chain still imports afterwards.
#[test]
fn a_changed_byte_in_a_chain_is_caught() {
    let chain = Chain::load("boundary_all_sporks");
    let node = chain.start();
    let mut changed_receives = 0;
    for (i, (wire, genuine)) in chain.momentums().enumerate() {
        let refusal = |what: &str, changed: &[u8]| match node.import(changed, slot(&genuine)) {
            Ok(()) => panic!("momentum {}: a change of {what} was not noticed", i + 2),
            Err(Failure::Refused(reason)) => reason,
            Err(Failure::Broken(e)) => panic!("momentum {}: {e}", i + 2),
        };
        if i % 25 == 24 {
            for part in 1..8 {
                let (position, changed) = (wire.len() * part / 8..)
                    .map(|position| {
                        let mut changed = wire.to_vec();
                        changed[position] ^= 1;
                        (position, changed)
                    })
                    .find(|(_, changed)| read_momentum(changed).is_some())
                    .expect("a byte that can change");
                refusal(&format!("byte {position}"), &changed);
            }

            let mut changed = genuine.clone();
            changed.momentum.changes_hash.0[31] ^= 1;
            reseal(&mut changed);
            let changed = encode_detailed_momentum(&changed).expect("wire bytes");
            let reason = refusal("the momentum's ChangesHash", &changed);
            assert!(
                reason.contains("momentum changes-hash is different"),
                "{reason}"
            );

            let mut changed = genuine.clone();
            let mut blocks = changed.account_blocks.iter_mut();
            if let Some(block) = blocks.find(|b| b.block_type == BLOCK_TYPE_CONTRACT_RECEIVE) {
                block.changes_hash.0[31] ^= 1;
                let changed = encode_detailed_momentum(&changed).expect("wire bytes");
                let reason = refusal("a receive's ChangesHash", &changed);
                assert!(
                    reason.contains("block has different changes-hash"),
                    "{reason}"
                );
                changed_receives += 1;
            }
        }
        node.import(wire, slot(&genuine))
            .unwrap_or_else(|e| panic!("momentum {}: {e}", i + 2));
    }
    assert!(
        changed_receives >= 5,
        "only {changed_receives} receives changed"
    );
    assert_eq!(chain.header["state_sha3_256"], state(&node).1);
}

/// A user block that Go accepted, recorded as refused, is reported; so are a refused record that is no
/// block at all and another final state.
#[test]
fn a_wrong_verdict_or_state_is_caught() {
    let mut chain = Chain::load("boundary_all_sporks");
    let (at, block) = chain
        .records
        .iter()
        .enumerate()
        .filter(|(_, (kind, _))| *kind == MOMENTUM)
        .find_map(|(i, (_, wire))| {
            let detailed = read_momentum(wire).expect("momentum");
            let mut blocks = detailed.account_blocks.into_iter();
            blocks
                .find(|b| b.block_type == BLOCK_TYPE_USER_SEND)
                .map(|b| (i, b))
        })
        .expect("a user send");
    let wire = encode_account_block(&block).expect("wire bytes");
    chain.records.insert(at, (REFUSED_BLOCK, wire));
    let error = chain.check().expect_err("the block is valid");
    assert!(error.contains("was accepted"), "{error}");

    chain.records[at].1 = vec![1, 2, 3];
    let error = chain.check().expect_err("this is no block");
    assert!(error.contains("no readable block"), "{error}");

    chain.records.remove(at);
    chain.header["state_sha3_256"] = "00".repeat(32).into();
    let error = chain
        .check()
        .expect_err("the recorded state is another one");
    assert!(error.contains("the final state differs"), "{error}");
}
