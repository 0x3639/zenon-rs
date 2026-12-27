//! Port of go-zenon-v1 `internal/protocol/blocks_reply_genesis_test.go`: what a `GetBlocksMsg`
//! reads and what its reply carries. `TestBuildBlocksResponseMainnetGenesis`, which needs the real
//! genesis, is in `zenon-node`'s `protocol_mock_tests`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use zenon_chain::momentum::{get_account_store_prefix, MomentumStore};
use zenon_common::rlp::decode_list_payload;
use zenon_common::storage::{KvError, KvIter, KvRead, KvWrite, MemKv};
use zenon_common::types::Hash;
use zenon_genesis::mock::{USER1, USER2, USER3};
use zenon_nom::{
    encode_detailed_momentum, encode_detailed_momentums, new_momentum_content, AccountBlock,
    DetailedMomentum, Momentum, BLOCK_TYPE_GENESIS_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_store::{entry_by_height_key, height_by_hash_key};

use crate::blocks_reply::{build_blocks_reply, read_served_momentum, BlocksReply};
use crate::error::Error;
use crate::protocol::{PROTOCOL_MAX_MSG_SIZE, SOFT_RESPONSE_LIMIT};
use crate::tests::hash_of;

/// A store that records its point reads and can answer some of them with other bytes, or none.
#[derive(Default)]
struct WatchedKv {
    inner: MemKv,
    faults: HashMap<Vec<u8>, Option<Vec<u8>>>,
    reads: RefCell<Vec<Vec<u8>>>,
}

impl KvRead for WatchedKv {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        self.reads.borrow_mut().push(key.to_vec());
        match self.faults.get(key) {
            Some(value) => Ok(value.clone()),
            None => self.inner.get(key),
        }
    }

    fn iter_prefix<'a>(&'a self, _prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        panic!("a reply needs no iterator")
    }
}

/// A chain of momentums written straight into a store.
struct Fixture {
    store: MomentumStore<WatchedKv>,
    /// By height, genesis first, each with all its account-blocks.
    chain: Vec<DetailedMomentum>,
}

impl Fixture {
    /// A genesis that confirms 12 blocks, and one momentum per entry of `blocks` with so many.
    fn new(blocks: &[usize]) -> Self {
        let mut f = Self {
            store: MomentumStore::new(None, WatchedKv::default()),
            chain: Vec::new(),
        };
        for &n in [12].iter().chain(blocks) {
            f.commit(n, 0);
        }
        f
    }

    /// Commits a momentum that confirms `blocks` account-blocks and carries `data` bytes.
    fn commit(&mut self, blocks: usize, data: usize) -> &DetailedMomentum {
        let height = self.chain.len() as u64 + 1;
        let blocks: Vec<AccountBlock> = (0..blocks as u64)
            .map(|i| {
                let mut b = AccountBlock {
                    version: 1,
                    chain_identifier: 1,
                    block_type: if height == 1 {
                        BLOCK_TYPE_GENESIS_RECEIVE
                    } else {
                        BLOCK_TYPE_USER_SEND
                    },
                    address: [USER1.address, USER2.address, USER3.address][i as usize % 3],
                    height: height * 100 + i,
                    ..Default::default()
                };
                b.hash = b.compute_hash();
                b
            })
            .collect();
        let content = new_momentum_content(&blocks);
        let by_hash: HashMap<Hash, AccountBlock> =
            blocks.into_iter().map(|b| (b.hash, b)).collect();
        let account_blocks: Vec<AccountBlock> = content
            .iter()
            .map(|header| by_hash[&header.hash_height.hash].clone())
            .collect();
        let mut momentum = Momentum {
            version: 1,
            chain_identifier: 1,
            height,
            previous_hash: self.chain.last().map_or(Hash::ZERO, |d| d.momentum.hash),
            data: vec![7; data],
            content,
            ..Default::default()
        };
        momentum.hash = momentum.compute_hash();

        let kv = &mut self.store.kv_mut().inner;
        for block in &account_blocks {
            kv.put(&entry_key(block), &block.serialize().unwrap())
                .unwrap();
        }
        kv.put(&height_by_hash_key(momentum.hash), &height.to_be_bytes())
            .unwrap();
        kv.put(&entry_by_height_key(height), &momentum.serialize().unwrap())
            .unwrap();
        self.chain
            .push(DetailedMomentum::new(momentum, account_blocks));
        self.chain.last().unwrap()
    }

    /// Commits a momentum with one account-block whose encoding is `len` bytes long.
    fn commit_with_wire_len(&mut self, len: usize) -> Hash {
        let kv = self.store.kv().inner.clone();
        let probe = encode_detailed_momentum(self.commit(1, len - 1024))
            .unwrap()
            .len();
        self.chain.pop();
        self.store.kv_mut().inner = kv;
        let data = len - 1024 + len - probe;
        let detailed = self.commit(1, data);
        assert_eq!(encode_detailed_momentum(detailed).unwrap().len(), len);
        detailed.momentum.hash
    }

    fn hash(&self, height: u64) -> Hash {
        self.chain[height as usize - 1].momentum.hash
    }

    /// The momentum at `height` the way a `BlocksMsg` carries it.
    fn on_wire(&self, height: u64) -> DetailedMomentum {
        let mut detailed = self.chain[height as usize - 1].clone();
        if height == 1 {
            detailed.momentum.content = Default::default();
            detailed.account_blocks.clear();
        }
        detailed
    }

    fn reply_to(&self, hashes: &[Hash]) -> Result<BlocksReply, Error> {
        self.store.kv().reads.borrow_mut().clear();
        let get_block = |hash| Ok(read_served_momentum(&self.store, hash)?.map(Arc::new));
        build_blocks_reply(hashes, get_block)
    }

    fn account_reads(&self) -> usize {
        let prefix = get_account_store_prefix(USER1.address)[0];
        let reads = self.store.kv().reads.borrow();
        reads.iter().filter(|key| key[0] == prefix).count()
    }

    fn looked_up(&self, hash: Hash) -> usize {
        let key = height_by_hash_key(hash);
        let reads = self.store.kv().reads.borrow();
        reads.iter().filter(|read| **read == key).count()
    }
}

fn entry_key(block: &AccountBlock) -> Vec<u8> {
    let mut key = get_account_store_prefix(block.address);
    key.extend_from_slice(&entry_by_height_key(block.height));
    key
}

/// Port of `TestBuildBlocksResponseMatchesPreFixPathAcrossRequestShapes` and
/// `TestBuildBlocksResponseNonGenesisLoadsAllAccountBlocks`.
#[test]
fn blocks_reply_carries_what_was_asked_and_ends_with_genesis() {
    let f = Fixture::new(&[5, 5, 5]);
    let (g, h2, h3, h4) = (f.hash(1), f.hash(2), f.hash(3), f.hash(4));
    let unknown = hash_of(0xde);
    // The hashes asked for, the heights sent, how many are looked up and how many of those miss.
    type Case<'a> = (&'a str, &'a [Hash], &'a [u64], usize, usize);
    let cases: [Case; 9] = [
        ("genesis", &[g], &[1], 1, 0),
        ("genesis twice", &[g, g], &[1], 1, 0),
        ("genesis first ends the reply", &[g, h2, h3], &[1], 1, 0),
        ("genesis in the middle", &[h3, g, h4], &[3, 1], 2, 0),
        ("unknown, then genesis", &[unknown, g], &[1], 2, 1),
        (
            "duplicates and unknown",
            &[h4, h3, unknown, h3, unknown, h2, g],
            &[4, 3, 2, 1],
            5,
            1,
        ),
        ("without genesis", &[h2, h3, h4], &[2, 3, 4], 3, 0),
        ("only unknown", &[unknown], &[], 1, 1),
        ("empty", &[], &[], 0, 0),
    ];
    for (name, hashes, want, lookups, misses) in cases {
        let reply = f.reply_to(hashes).expect(name);
        let want: Vec<DetailedMomentum> = want.iter().map(|&h| f.on_wire(h)).collect();
        assert_eq!(
            reply.payload,
            encode_detailed_momentums(&want).unwrap(),
            "{name}"
        );
        assert_eq!(
            (reply.momentums, reply.lookups, reply.misses),
            (want.len(), lookups, misses),
            "{name}"
        );
        let blocks: usize = want.iter().map(|d| d.account_blocks.len()).sum();
        assert_eq!(f.account_reads(), blocks, "{name}: account-blocks read");
    }
}

/// Port of `TestBuildBlocksResponseSoftLimitBoundaryBeforeGenesis`: a reply of exactly the limit
/// goes on, one byte more ends it.
#[test]
fn blocks_reply_soft_limit_is_strict() {
    assert_eq!(SOFT_RESPONSE_LIMIT, 2_097_152);
    let mut f = Fixture::new(&[]);
    let at_limit = f.commit_with_wire_len(SOFT_RESPONSE_LIMIT);
    let over_limit = f.commit_with_wire_len(SOFT_RESPONSE_LIMIT + 1);
    let genesis = f.hash(1);
    for (first, want, lookups) in [(at_limit, &[2, 1][..], 1), (over_limit, &[3][..], 0)] {
        let reply = f.reply_to(&[first, genesis]).unwrap();
        let want: Vec<DetailedMomentum> = want.iter().map(|&h| f.on_wire(h)).collect();
        assert_eq!(reply.payload, encode_detailed_momentums(&want).unwrap());
        assert_eq!(reply.momentums, want.len());
        assert_eq!(f.looked_up(genesis), lookups);
        assert_eq!(f.account_reads(), 1);
    }
}

/// A momentum that does not fit a message with what is there already ends the reply before it.
#[test]
fn blocks_reply_never_outgrows_a_message() {
    let mut f = Fixture::new(&[1]);
    let small = f.hash(2);
    let small_len = encode_detailed_momentum(&f.on_wire(2)).unwrap().len();
    let fits = f.commit_with_wire_len(PROTOCOL_MAX_MSG_SIZE - 16 - small_len);
    let too_big = f.commit_with_wire_len(PROTOCOL_MAX_MSG_SIZE - 16 - small_len + 1);

    let reply = f.reply_to(&[small, fits, small]).unwrap();
    assert_eq!(reply.momentums, 2);
    let mut payload = &reply.payload[..];
    let body = decode_list_payload(&mut payload).unwrap();
    assert_eq!(body.len(), PROTOCOL_MAX_MSG_SIZE - 16);
    assert!(reply.payload.len() <= PROTOCOL_MAX_MSG_SIZE);

    let reply = f.reply_to(&[small, too_big, f.hash(1)]).unwrap();
    assert_eq!(
        reply.payload,
        encode_detailed_momentums(&[f.on_wire(2)]).unwrap()
    );
    assert_eq!(reply.lookups, 2, "the reply ends there");
}

/// Port of `TestBuildBlocksResponseGenesisStoreFaults`. An account-block that cannot be read fails
/// the request unless it belongs to genesis, which goes out without its blocks.
#[test]
fn blocks_reply_store_faults() {
    let garbage = || Some(vec![0xff, 0x00, 0xff]);
    let mut f = Fixture::new(&[5]);
    let (genesis, second) = (f.hash(1), f.hash(2));
    let genesis_block = entry_key(&f.chain[0].account_blocks[6]);
    let second_block = entry_key(&f.chain[1].account_blocks[0]);
    let mut other = f.chain[1].account_blocks[0].clone();
    other.hash = hash_of(9);
    let other_block = Some(other.serialize().unwrap());
    let genesis_only = encode_detailed_momentums(&[f.on_wire(1)]).unwrap();
    let nothing = encode_detailed_momentums(&[]).unwrap();

    type Case<'a> = (
        &'a str,
        Vec<u8>,
        Option<Vec<u8>>,
        &'a [Hash],
        Option<&'a [u8]>,
    );
    let cases: [Case; 8] = [
        (
            "corrupt genesis block",
            genesis_block.clone(),
            garbage(),
            &[genesis],
            Some(&genesis_only),
        ),
        (
            "missing genesis block",
            genesis_block,
            None,
            &[genesis],
            Some(&genesis_only),
        ),
        (
            "corrupt genesis",
            entry_by_height_key(1).to_vec(),
            garbage(),
            &[genesis],
            None,
        ),
        (
            "corrupt index",
            height_by_hash_key(genesis).to_vec(),
            garbage(),
            &[genesis],
            None,
        ),
        (
            "missing index",
            height_by_hash_key(genesis).to_vec(),
            None,
            &[genesis],
            Some(&nothing),
        ),
        (
            "corrupt block",
            second_block.clone(),
            garbage(),
            &[second, genesis],
            None,
        ),
        (
            "missing block",
            second_block.clone(),
            None,
            &[second, genesis],
            None,
        ),
        (
            "another block",
            second_block,
            other_block,
            &[second, genesis],
            None,
        ),
    ];
    for (name, key, value, hashes, want) in cases {
        f.store.kv_mut().faults = HashMap::from([(key, value)]);
        match (f.reply_to(hashes), want) {
            (Ok(reply), Some(want)) => {
                assert_eq!(reply.payload, want, "{name}");
                assert_eq!(f.account_reads(), 0, "{name}");
            }
            (Err(_), None) => {}
            (got, _) => panic!("{name}: {got:?}"),
        }
    }
}

#[test]
fn served_momentum_is_the_stored_one_but_for_genesis() {
    let f = Fixture::new(&[3]);
    for height in [1, 2] {
        let served = read_served_momentum(&f.store, f.hash(height)).unwrap();
        assert_eq!(served, Some(f.on_wire(height)));
    }
}
