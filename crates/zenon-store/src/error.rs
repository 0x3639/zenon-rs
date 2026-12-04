//! Typed storage errors for the v2 `zenon-store` engine.

use std::io;

use zenon_common::define_error;
use zenon_common::types::Hash;

define_error! {
    /// Errors returned by `HeightLog`, `AtomicSnapFile`, `Patch` codecs, and `StateBackend`s.
    #[derive(Debug)]
    pub enum StoreError {
        NotFound => "not found",
        StaleSnapshot => "stale snapshot invalidated by concurrent reorg",
        #[from]
        Io(err: io::Error) => "store i/o failure: {err}",
        Corrupt(msg: String) => "store corruption: {msg}",
        Closed => "store closed",
        InvalidArgument(msg: String) => "invalid argument: {msg}",
        Finalized { requested: u64, finalized: u64 } =>
            "cannot rewind to height {requested}: finalized at {finalized}",
        UnknownActiveSpork(id: Hash) => "unknown active spork {id}",
    }
}

impl StoreError {
    /// `true` for unrecoverable disk/engine failures (`FatalStore` in the `DealWithErr` ledger).
    #[inline]
    pub fn is_fatal_io_or_corrupt(&self) -> bool {
        matches!(self, StoreError::Io(_) | StoreError::Corrupt(_))
    }

    pub(crate) fn corrupt(msg: impl Into<String>) -> Self {
        StoreError::Corrupt(msg.into())
    }
}

macro_rules! from_redb {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl From<$ty> for StoreError {
                fn from(e: $ty) -> Self {
                    match redb::Error::from(e) {
                        redb::Error::Io(io) => StoreError::Io(io),
                        other => StoreError::Corrupt(format!("redb: {other}")),
                    }
                }
            }
        )+
    };
}

from_redb!(
    redb::Error,
    redb::StorageError,
    redb::TableError,
    redb::DatabaseError,
    redb::TransactionError,
    redb::CommitError,
    redb::SetDurabilityError,
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fatal_classification_and_display() {
        assert!(StoreError::Io(io::Error::other("disk")).is_fatal_io_or_corrupt());
        assert!(StoreError::corrupt("crc").is_fatal_io_or_corrupt());
        for e in [
            StoreError::NotFound,
            StoreError::StaleSnapshot,
            StoreError::Closed,
            StoreError::InvalidArgument("x".into()),
            StoreError::Finalized {
                requested: 1,
                finalized: 9,
            },
            StoreError::UnknownActiveSpork(Hash::ZERO),
        ] {
            assert!(!e.is_fatal_io_or_corrupt(), "{e}");
        }
        assert_eq!(
            StoreError::Finalized {
                requested: 1,
                finalized: 9
            }
            .to_string(),
            "cannot rewind to height 1: finalized at 9"
        );
        let from_redb: StoreError = redb::StorageError::Io(io::Error::other("eio")).into();
        assert!(matches!(from_redb, StoreError::Io(_)));
    }
}
