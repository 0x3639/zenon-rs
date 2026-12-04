//! Per-account mailbox implementation (`chain/account/mailbox/mailbox.go`).

use zenon_common::bytes::{bytes_to_uint64, join_bytes, uint64_to_bytes};
use zenon_common::storage::{KvError, KvRead, KvWrite};
use zenon_common::types::{deserialize_account_header, AccountHeader, Address, Hash};

use crate::error::ChainError;

use super::keys::{
    BLOCK_WHICH_RECEIVES, PENDING_BLOCK_PREFIX, SEQUENCER_HEADER_BY_HEIGHT_PREFIX,
    SEQUENCER_NUM_INSERTED_KEY, UNRECEIVED_BLOCK_PREFIX,
};

pub(crate) fn parse_account_header(
    res: Result<Option<Vec<u8>>, KvError>,
) -> Result<Option<AccountHeader>, ChainError> {
    let Some(data) = res? else {
        return Ok(None);
    };
    deserialize_account_header(&data).map(Some).map_err(|e| {
        ChainError::Other(format!("failed to deserialize account-header; reason: {e}"))
    })
}

#[inline]
pub(crate) fn get_unreceived_block_key(hash: Hash) -> Vec<u8> {
    join_bytes(&[UNRECEIVED_BLOCK_PREFIX, hash.bytes()])
}

#[inline]
pub(crate) fn get_pending_block_key(hash: Hash) -> Vec<u8> {
    join_bytes(&[PENDING_BLOCK_PREFIX, hash.bytes()])
}

#[inline]
pub(crate) fn get_pending_blocks_iterator() -> &'static [u8] {
    PENDING_BLOCK_PREFIX
}

#[inline]
pub(crate) fn get_block_which_receives_key(hash: Hash) -> Vec<u8> {
    join_bytes(&[BLOCK_WHICH_RECEIVES, hash.bytes()])
}

#[inline]
pub(crate) fn get_sequencer_header_by_height_key(height: u64) -> Vec<u8> {
    join_bytes(&[SEQUENCER_HEADER_BY_HEIGHT_PREFIX, &uint64_to_bytes(height)])
}

/// Concrete per-account mailbox backed by any [`KvRead`]/[`KvWrite`] store
/// (`mailbox.mailbox`).
#[derive(Clone, Debug)]
pub struct Mailbox<S> {
    address: Address,
    kv: S,
}

impl<S> Mailbox<S> {
    /// Creates a new [`Mailbox`] for `address` backed by `kv`.
    #[inline]
    pub fn new(address: Address, kv: S) -> Self {
        Self { address, kv }
    }

    /// Returns the account address owning this mailbox.
    #[inline]
    pub fn address(&self) -> Address {
        self.address
    }

    /// Borrows the backing KV store.
    #[inline]
    pub fn kv(&self) -> &S {
        &self.kv
    }

    /// Mutably borrows the backing KV store.
    #[inline]
    pub fn kv_mut(&mut self) -> &mut S {
        &mut self.kv
    }

    /// Consumes this handle and returns the backing KV store.
    #[inline]
    pub fn into_inner(self) -> S {
        self.kv
    }
}

impl<S: KvRead> Mailbox<S> {
    /// Returns the receive-block header that received `from_hash`, or `Ok(None)` if unreceived.
    pub fn get_block_which_receives(
        &self,
        from_hash: Hash,
    ) -> Result<Option<AccountHeader>, ChainError> {
        parse_account_header(self.kv.get(&get_block_which_receives_key(from_hash)))
    }

    /// Returns up to `at_most` unreceived send-block hashes in lexicographic order.
    pub fn get_unreceived_account_block_hashes(
        &self,
        mut at_most: u64,
    ) -> Result<Vec<Hash>, ChainError> {
        let mut list = Vec::new();
        if at_most == 0 {
            return Ok(list);
        }
        self.for_each_unreceived_account_block_hash(|hash| {
            list.push(hash);
            at_most -= 1;
            Ok(at_most > 0)
        })?;
        Ok(list)
    }

    /// Iterates unreceived send-block hashes in lexicographic order until `fn_cb` returns
    /// `Ok(false)` or an error.
    pub fn for_each_unreceived_account_block_hash<F>(&self, mut fn_cb: F) -> Result<(), ChainError>
    where
        F: FnMut(Hash) -> Result<bool, ChainError>,
    {
        for item in self.kv.iter_prefix(get_pending_blocks_iterator())? {
            let (key, _value) = item?;
            let hash_bytes = key
                .strip_prefix(get_pending_blocks_iterator())
                .unwrap_or(&[]);
            let hash = Hash::from_bytes(hash_bytes)?;
            if !fn_cb(hash)? {
                break;
            }
        }
        Ok(())
    }

    /// Returns the total number of entries pushed to this mailbox's embedded sequencer (`0` if absent).
    pub fn sequencer_size(&self) -> Result<u64, ChainError> {
        let Some(data) = self.kv.get(SEQUENCER_NUM_INSERTED_KEY).map_err(|e| {
            ChainError::Other(format!(
                "failed to read sequencer size for mailbox {}: {e}",
                self.address
            ))
        })?
        else {
            return Ok(0);
        };
        if data.len() < 8 {
            return Err(ChainError::Other(format!(
                "sequencer size for mailbox {} is too short: got {} bytes, want 8",
                self.address,
                data.len()
            )));
        }
        Ok(bytes_to_uint64(&data))
    }

    /// Returns the 1-based sequencer entry at `height`, or `Ok(None)` if absent.
    pub fn sequencer_by_height(&self, height: u64) -> Result<Option<AccountHeader>, ChainError> {
        parse_account_header(self.kv.get(&get_sequencer_header_by_height_key(height)))
    }
}

impl<S: KvWrite> Mailbox<S> {
    /// Marks send block `hash` as unreceived and pending in this mailbox.
    pub fn mark_as_unreceived(&mut self, hash: Hash) -> Result<(), ChainError> {
        let one = uint64_to_bytes(1);
        self.kv.put(&get_unreceived_block_key(hash), &one)?;
        self.kv.put(&get_pending_block_key(hash), &one)?;
        Ok(())
    }

    /// Removes send block `hash` from the pending unreceived index.
    pub fn mark_as_received(&mut self, hash: Hash) -> Result<(), ChainError> {
        self.kv.delete(&get_pending_block_key(hash))?;
        Ok(())
    }

    /// Records `receive_header` as the block that received send block `hash`.
    pub fn mark_block_that_receives(
        &mut self,
        hash: Hash,
        receive_header: AccountHeader,
    ) -> Result<(), ChainError> {
        let data = receive_header.serialize();
        self.kv.put(&get_block_which_receives_key(hash), &data)?;
        Ok(())
    }

    /// Appends `header` to this embedded contract's FIFO receive sequencer.
    pub fn sequencer_push_back(&mut self, header: AccountHeader) -> Result<(), ChainError> {
        let total = self.sequencer_size()? + 1;
        self.kv
            .put(SEQUENCER_NUM_INSERTED_KEY, &uint64_to_bytes(total))?;
        let data = header.serialize();
        self.kv
            .put(&get_sequencer_header_by_height_key(total), &data)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use zenon_common::storage::{KvIter, MemKv};
    use zenon_common::types::{HashHeight, HashProto, PILLAR_CONTRACT};

    use super::*;

    struct ClosedKv;

    impl KvRead for ClosedKv {
        fn get(&self, _key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            Err(KvError::Closed)
        }

        fn iter_prefix<'a>(&'a self, _prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            Err(KvError::Closed)
        }
    }

    #[test]
    fn get_unreceived_account_block_hashes_at_most() {
        let mut m = Mailbox::new(PILLAR_CONTRACT, MemKv::new());
        for i in 1u8..=3 {
            m.mark_as_unreceived(Hash::new(&[i])).unwrap();
        }
        for (at_most, want) in [(0u64, 0usize), (1, 1), (2, 2), (10, 3)] {
            let hashes = m.get_unreceived_account_block_hashes(at_most).unwrap();
            assert_eq!(hashes.len(), want, "at_most={at_most}");
        }
    }

    #[test]
    fn parse_account_header_corrupted() {
        let valid = AccountHeader::new(
            Address([1, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            HashHeight::new(
                Hash([
                    4, 5, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                    0, 0, 0, 0, 0, 0,
                ]),
                42,
            ),
        );
        let mut pb = valid.to_proto();
        pb.hash_height.as_mut().unwrap().hash = Some(HashProto {
            hash: vec![1, 2, 3, 4, 5],
        });
        let data = pb.encode_to_vec();

        let err = parse_account_header(Ok(Some(data))).unwrap_err();
        assert!(
            err.to_string()
                .contains("failed to deserialize account-header"),
            "got: {err}"
        );
    }

    #[test]
    fn parse_account_header_not_found() {
        let header = parse_account_header(Ok(None)).unwrap();
        assert!(header.is_none());
    }

    #[test]
    fn get_block_which_receives_corrupted() {
        let mut mem = MemKv::new();
        let from_hash = Hash::new(&[1]);
        let valid = AccountHeader::new(Address::ZERO, HashHeight::new(Hash::ZERO, 42));
        let mut pb = valid.to_proto();
        pb.hash_height.as_mut().unwrap().hash = Some(HashProto {
            hash: vec![1, 2, 3, 4, 5],
        });
        mem.put(
            &get_block_which_receives_key(from_hash),
            &pb.encode_to_vec(),
        )
        .unwrap();

        let m = Mailbox::new(PILLAR_CONTRACT, &mem);
        assert!(m.get_block_which_receives(from_hash).is_err());
    }

    #[test]
    fn sequencer_by_height_corrupted() {
        let mut mem = MemKv::new();
        let valid = AccountHeader::new(Address::ZERO, HashHeight::new(Hash::ZERO, 42));
        let mut pb = valid.to_proto();
        pb.hash_height.as_mut().unwrap().hash = Some(HashProto {
            hash: vec![1, 2, 3, 4, 5],
        });
        mem.put(&get_sequencer_header_by_height_key(1), &pb.encode_to_vec())
            .unwrap();

        let m = Mailbox::new(PILLAR_CONTRACT, &mem);
        assert!(m.sequencer_by_height(1).is_err());
    }

    #[test]
    fn for_each_unreceived_account_block_hash() {
        let mut m = Mailbox::new(PILLAR_CONTRACT, MemKv::new());
        let mut hashes = Vec::new();
        for i in 1u8..=5 {
            let h = Hash::new(&[i]);
            hashes.push(h);
            m.mark_as_unreceived(h).unwrap();
        }
        m.mark_as_received(hashes[2]).unwrap();

        let mut visited = Vec::new();
        m.for_each_unreceived_account_block_hash(|h| {
            visited.push(h);
            Ok(true)
        })
        .unwrap();
        assert_eq!(visited.len(), 4);
        for i in 1..visited.len() {
            assert!(visited[i - 1].bytes() < visited[i].bytes());
            assert_ne!(visited[i], hashes[2]);
        }
        assert_ne!(visited[0], hashes[2]);

        let listed = m.get_unreceived_account_block_hashes(3).unwrap();
        assert_eq!(listed, visited[..3]);

        let mut calls = 0usize;
        m.for_each_unreceived_account_block_hash(|_| {
            calls += 1;
            Ok(calls < 2)
        })
        .unwrap();
        assert_eq!(calls, 2);

        let mut calls = 0usize;
        let err = m
            .for_each_unreceived_account_block_hash(|_| {
                calls += 1;
                Err(ChainError::Other("stop".into()))
            })
            .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(err.to_string(), "stop");
    }

    #[test]
    fn sequencer_size_not_found() {
        let m = Mailbox::new(PILLAR_CONTRACT, MemKv::new());
        assert_eq!(m.sequencer_size().unwrap(), 0);
    }

    #[test]
    fn sequencer_size_short_value() {
        let mut mem = MemKv::new();
        mem.put(SEQUENCER_NUM_INSERTED_KEY, &[1, 2, 3]).unwrap();
        let m = Mailbox::new(PILLAR_CONTRACT, &mem);
        let err = m.sequencer_size().unwrap_err();
        assert!(err.to_string().contains("too short"), "got: {err}");
    }

    #[test]
    fn sequencer_size_normal() {
        let mut m = Mailbox::new(PILLAR_CONTRACT, MemKv::new());
        let mut addr = [0u8; 20];
        addr[0] = 1;
        let mut h = [0u8; 32];
        h[0] = 2;
        let header = AccountHeader::new(Address(addr), HashHeight::new(Hash(h), 1));
        m.sequencer_push_back(header).unwrap();
        assert_eq!(m.sequencer_size().unwrap(), 1);
        assert_eq!(m.sequencer_by_height(1).unwrap(), Some(header));
    }

    #[test]
    fn sequencer_size_read_error() {
        let m = Mailbox::new(PILLAR_CONTRACT, ClosedKv);
        let err = m.sequencer_size().unwrap_err();
        assert!(
            err.to_string().contains("failed to read sequencer size"),
            "got: {err}"
        );
    }
}
