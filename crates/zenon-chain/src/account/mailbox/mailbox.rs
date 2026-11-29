//! `AccountMailbox` implementation (`chain/account/mailbox/mailbox.go`).

use std::sync::Arc;

use zenon_common::bytes::{bytes_to_uint64, join_bytes, uint64_to_bytes};
use zenon_common::db::{Db, DbError};
use zenon_common::errors::deal_with_err;
use zenon_common::types::{deserialize_account_header, AccountHeader, Address, Hash};

use crate::error::{clone_db_error, ChainError};
use crate::store::AccountMailbox;

use super::keys::{
    BLOCK_WHICH_RECEIVES, PENDING_BLOCK_PREFIX, SEQUENCER_HEADER_BY_HEIGHT_PREFIX,
    SEQUENCER_NUM_INSERTED_KEY, UNRECEIVED_BLOCK_PREFIX,
};

pub(crate) fn parse_account_header(
    res: Result<Vec<u8>, DbError>,
) -> Result<Option<AccountHeader>, ChainError> {
    let data = match res {
        Ok(d) => d,
        Err(DbError::NotFound) => return Ok(None),
        Err(e) => return Err(ChainError::Db(e)),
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

/// Concrete [`AccountMailbox`] backed by a per-address mailbox subset [`Db`]
/// (`mailbox.mailbox`).
#[derive(Clone)]
pub struct Mailbox {
    address: Address,
    db: Arc<dyn Db>,
}

impl Mailbox {
    /// Creates a new [`Mailbox`] for `address` reading and writing through `db`.
    pub fn new(address: Address, db: Arc<dyn Db>) -> Self {
        Self { address, db }
    }
}

/// Convenience constructor returning a boxed/Arc trait object (`mailbox.NewAccountMailbox`).
pub fn new_account_mailbox(address: Address, db: Arc<dyn Db>) -> Arc<dyn AccountMailbox> {
    Arc::new(Mailbox::new(address, db))
}

impl AccountMailbox for Mailbox {
    fn address(&self) -> Address {
        self.address
    }

    fn snapshot(&self) -> Arc<dyn AccountMailbox> {
        new_account_mailbox(self.address, self.db.snapshot())
    }

    fn mark_as_unreceived(&self, hash: Hash) -> Result<(), ChainError> {
        let one = uint64_to_bytes(1);
        self.db.put(&get_unreceived_block_key(hash), &one)?;
        self.db.put(&get_pending_block_key(hash), &one)?;
        Ok(())
    }

    fn mark_as_received(&self, hash: Hash) -> Result<(), ChainError> {
        self.db.delete(&get_pending_block_key(hash))?;
        Ok(())
    }

    fn mark_block_that_receives(
        &self,
        hash: Hash,
        receive_header: AccountHeader,
    ) -> Result<(), ChainError> {
        let data = receive_header.serialize();
        self.db.put(&get_block_which_receives_key(hash), &data)?;
        Ok(())
    }

    fn get_block_which_receives(
        &self,
        from_hash: Hash,
    ) -> Result<Option<AccountHeader>, ChainError> {
        parse_account_header(self.db.get(&get_block_which_receives_key(from_hash)))
    }

    fn get_unreceived_account_block_hashes(
        &self,
        mut at_most: u64,
    ) -> Result<Vec<Hash>, ChainError> {
        let mut list = Vec::new();
        if at_most == 0 {
            return Ok(list);
        }
        self.for_each_unreceived_account_block_hash(&mut |hash| {
            list.push(hash);
            at_most -= 1;
            Ok(at_most > 0)
        })?;
        Ok(list)
    }

    fn for_each_unreceived_account_block_hash(
        &self,
        fn_cb: &mut dyn FnMut(Hash) -> Result<bool, ChainError>,
    ) -> Result<(), ChainError> {
        let mut iterator = self.db.new_iterator(get_pending_blocks_iterator());
        let res = loop {
            if !iterator.next() {
                if let Some(err) = iterator.error() {
                    break Err(ChainError::Db(clone_db_error(err)));
                }
                break Ok(());
            }
            if iterator.value().is_none() {
                continue;
            }
            let Some(key) = iterator.key() else {
                continue;
            };
            let hash_bytes = key
                .strip_prefix(get_pending_blocks_iterator())
                .unwrap_or(&[]);
            let hash = match Hash::from_bytes(hash_bytes) {
                Ok(h) => h,
                Err(e) => break Err(ChainError::Type(e)),
            };
            match fn_cb(hash) {
                Ok(true) => {}
                Ok(false) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        iterator.release();
        res
    }

    fn sequencer_size(&self) -> Result<u64, ChainError> {
        let data = match self.db.get(SEQUENCER_NUM_INSERTED_KEY) {
            Ok(d) => d,
            Err(DbError::NotFound) => return Ok(0),
            Err(e) => {
                return Err(ChainError::Other(format!(
                    "failed to read sequencer size for mailbox {}: {e}",
                    self.address
                )));
            }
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

    fn sequencer_push_back(&self, header: AccountHeader) {
        let total = deal_with_err(self.sequencer_size()) + 1;
        deal_with_err(
            self.db
                .put(SEQUENCER_NUM_INSERTED_KEY, &uint64_to_bytes(total)),
        );
        let data = header.serialize();
        deal_with_err(
            self.db
                .put(&get_sequencer_header_by_height_key(total), &data),
        );
    }

    fn sequencer_by_height(&self, height: u64) -> Result<Option<AccountHeader>, ChainError> {
        parse_account_header(self.db.get(&get_sequencer_header_by_height_key(height)))
    }
}

#[cfg(test)]
mod tests {
    use prost::Message;
    use zenon_common::db::{new_leveldb, new_mem_db};
    use zenon_common::types::{HashHeight, HashProto, PILLAR_CONTRACT};

    use super::*;

    #[test]
    fn get_unreceived_account_block_hashes_at_most() {
        let m = new_account_mailbox(PILLAR_CONTRACT, new_mem_db());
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

        let err = parse_account_header(Ok(data)).unwrap_err();
        assert!(
            err.to_string()
                .contains("failed to deserialize account-header"),
            "got: {err}"
        );
    }

    #[test]
    fn parse_account_header_not_found() {
        let header = parse_account_header(Err(DbError::NotFound)).unwrap();
        assert!(header.is_none());
    }

    #[test]
    fn get_block_which_receives_corrupted() {
        let mem = new_mem_db();
        let m = new_account_mailbox(PILLAR_CONTRACT, Arc::clone(&mem));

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

        assert!(m.get_block_which_receives(from_hash).is_err());
    }

    #[test]
    fn sequencer_by_height_corrupted() {
        let mem = new_mem_db();
        let m = new_account_mailbox(PILLAR_CONTRACT, Arc::clone(&mem));

        let valid = AccountHeader::new(Address::ZERO, HashHeight::new(Hash::ZERO, 42));
        let mut pb = valid.to_proto();
        pb.hash_height.as_mut().unwrap().hash = Some(HashProto {
            hash: vec![1, 2, 3, 4, 5],
        });
        mem.put(&get_sequencer_header_by_height_key(1), &pb.encode_to_vec())
            .unwrap();

        assert!(m.sequencer_by_height(1).is_err());
    }

    #[test]
    fn for_each_unreceived_account_block_hash() {
        let m = new_account_mailbox(PILLAR_CONTRACT, new_mem_db());
        let mut hashes = Vec::new();
        for i in 1u8..=5 {
            let h = Hash::new(&[i]);
            hashes.push(h);
            m.mark_as_unreceived(h).unwrap();
        }
        m.mark_as_received(hashes[2]).unwrap();

        let mut visited = Vec::new();
        m.for_each_unreceived_account_block_hash(&mut |h| {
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
        m.for_each_unreceived_account_block_hash(&mut |_| {
            calls += 1;
            Ok(calls < 2)
        })
        .unwrap();
        assert_eq!(calls, 2);

        let mut calls = 0usize;
        let err = m
            .for_each_unreceived_account_block_hash(&mut |_| {
                calls += 1;
                Err(ChainError::Other("stop".into()))
            })
            .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(err.to_string(), "stop");
    }

    #[test]
    fn sequencer_size_not_found() {
        let m = new_account_mailbox(PILLAR_CONTRACT, new_mem_db());
        assert_eq!(m.sequencer_size().unwrap(), 0);
    }

    #[test]
    fn sequencer_size_short_value() {
        let mem = new_mem_db();
        let m = new_account_mailbox(PILLAR_CONTRACT, Arc::clone(&mem));
        mem.put(SEQUENCER_NUM_INSERTED_KEY, &[1, 2, 3]).unwrap();
        let err = m.sequencer_size().unwrap_err();
        assert!(err.to_string().contains("too short"), "got: {err}");
    }

    #[test]
    fn sequencer_size_normal() {
        let mem = new_mem_db();
        let m = Mailbox::new(PILLAR_CONTRACT, mem);
        let mut addr = [0u8; 20];
        addr[0] = 1;
        let mut h = [0u8; 32];
        h[0] = 2;
        let header = AccountHeader::new(Address(addr), HashHeight::new(Hash(h), 1));
        m.sequencer_push_back(header);
        assert_eq!(m.sequencer_size().unwrap(), 1);
        assert_eq!(m.sequencer_by_height(1).unwrap(), Some(header));
    }

    #[test]
    fn sequencer_size_read_error() {
        let dir = tempfile::tempdir().unwrap();
        let (wrapper, raw) = new_leveldb(dir.path()).unwrap();
        raw.close().unwrap();
        let m = new_account_mailbox(PILLAR_CONTRACT, wrapper);
        let err = m.sequencer_size().unwrap_err();
        assert!(
            err.to_string().contains("failed to read sequencer size"),
            "got: {err}"
        );
    }
}
