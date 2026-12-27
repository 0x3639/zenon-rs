//! What has been read from a connection ahead of its use.

use tokio::io::{AsyncRead, AsyncReadExt};

/// The most that one read takes from a connection.
pub(super) const READ_BYTES: usize = 16 << 10;

/// Bytes that have arrived and wait to be used, in one piece. Using them costs nothing, however
/// many follow, and a long run of them does not leave its memory behind.
#[derive(Default)]
pub(super) struct ReadAhead {
    bytes: Vec<u8>,
    /// How many of `bytes` have been used.
    used: usize,
}

impl From<Vec<u8>> for ReadAhead {
    fn from(bytes: Vec<u8>) -> Self {
        Self { bytes, used: 0 }
    }
}

impl ReadAhead {
    pub(super) fn unread(&self) -> &[u8] {
        &self.bytes[self.used..]
    }

    pub(super) fn into_unread(self) -> Vec<u8> {
        self.unread().to_vec()
    }

    /// The memory taken.
    pub(super) fn capacity(&self) -> usize {
        self.bytes.capacity()
    }

    /// Marks the first `n` unread bytes as used.
    pub(super) fn consume(&mut self, n: usize) {
        self.used += n;
        let left = self.unread().len();
        if self.capacity() > (4 * left).max(2 * READ_BYTES) {
            self.renew();
        } else if left == 0 {
            self.bytes.clear();
            self.used = 0;
        }
    }

    /// Adds what one read of at most `room` bytes gives. The result is 0 at the end of `io`.
    pub(super) async fn fill<I: AsyncRead + Unpin>(
        &mut self,
        io: &mut I,
        room: usize,
    ) -> std::io::Result<usize> {
        if self.capacity() - self.bytes.len() < room.min(READ_BYTES / 2) {
            self.renew();
        }
        io.take(room as u64).read_buf(&mut self.bytes).await
    }

    /// Moves what is unread to memory of its own, where as much again fits in. So it moves next
    /// when at least half as many bytes have been used or have arrived, however few at a time.
    fn renew(&mut self) {
        let unread = self.unread();
        let mut bytes = Vec::with_capacity(unread.len() + unread.len().max(READ_BYTES));
        bytes.extend_from_slice(unread);
        *self = Self::from(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many bytes `step` moves in memory: all that are unread if they are elsewhere afterwards.
    async fn moved<T>(ahead: &mut ReadAhead, step: impl AsyncFnOnce(&mut ReadAhead) -> T) -> usize {
        let place = |ahead: &ReadAhead| ahead.bytes.as_ptr() as usize;
        let (before, kept) = (place(ahead) + ahead.used, ahead.unread().len());
        step(ahead).await;
        let after = place(ahead) + ahead.used;
        let used = kept.saturating_sub(ahead.unread().len());
        if after == before + used {
            0
        } else {
            kept - used
        }
    }

    /// Whatever the steps are, no byte is lost, the memory follows what is unread, and the bytes
    /// moved are in proportion to those that arrived.
    #[tokio::test]
    async fn using_what_was_read_moves_little_and_frees_its_memory() {
        let data: Vec<u8> = (0..4_000_000u32).map(|i| (i % 251) as u8).collect();
        // Up to `hold` bytes are read ahead, and `step` used at a time until only `rest` are left.
        for (hold, step, rest) in [
            (1, 1, 0),
            (1, 6, 0),
            (300, 7, 0),
            (READ_BYTES, 6, 0),
            (READ_BYTES + 1, READ_BYTES, 0),
            (100_000, 6, 10_000),
            (1_100_000, 6, 100),
            (1_100_000, 1_100_000, 0),
            (1_100_000, 40_000, 500_000),
            // One more read does not fit into the memory taken.
            (1_030_000, 6, 1_029_999),
            (1_030_000, READ_BYTES, 1_029_999),
        ] {
            use_up(&data, usize::MAX, (hold, step, rest)).await;
        }
        // The client sends a few bytes at a time while others are unread.
        for sent in [1, 100, READ_BYTES / 2, READ_BYTES - 1] {
            let data = &data[..400_000.min(sent * 100_000)];
            for unread in [1, 12_000, READ_BYTES, READ_BYTES + 1, 30_000, 70_000] {
                for step in [1, 7, 9_000] {
                    use_up(data, sent, (unread, step, unread)).await;
                    use_up(data, sent, (unread, step, unread / 2)).await;
                }
            }
        }
    }

    /// Reads all of `data`, at most `sent` bytes at once.
    async fn use_up(data: &[u8], sent: usize, (hold, step, rest): (usize, usize, usize)) {
        let mut io = data;
        let mut ahead = ReadAhead::default();
        let (mut arrived, mut seen, mut total_moved) = (0, 0, 0);
        while seen < data.len() {
            while arrived < data.len() && ahead.unread().len() < hold {
                let mut io = (&mut io).take(sent as u64);
                let fill = async |ahead: &mut ReadAhead| {
                    let read = ahead.fill(&mut io, READ_BYTES).await.unwrap();
                    assert!((1..=READ_BYTES).contains(&read), "{read} bytes in one read");
                    arrived += read;
                };
                total_moved += moved(&mut ahead, fill).await;
            }
            let rest = if arrived < data.len() { rest } else { 0 };
            while !ahead.unread().is_empty() && ahead.unread().len() >= rest {
                let n = step.min(ahead.unread().len());
                assert_eq!(&ahead.unread()[..n], &data[seen..seen + n]);
                seen += n;
                let consume = async |ahead: &mut ReadAhead| ahead.consume(n);
                total_moved += moved(&mut ahead, consume).await;
                let (left, taken) = (ahead.unread().len(), ahead.capacity());
                assert!(
                    taken <= (4 * left).max(2 * READ_BYTES),
                    "{taken} for {left}"
                );
                assert!(
                    total_moved <= 3 * arrived,
                    "sent {sent}, hold {hold}, step {step}: {total_moved} moved of {arrived}"
                );
            }
            assert!(ahead.unread().len() == arrived - seen);
        }
    }

    #[tokio::test]
    async fn a_read_takes_no_more_than_asked() {
        let mut io = &b"abcdef"[..];
        let mut ahead = ReadAhead::from(b"xy".to_vec());
        ahead.consume(1);
        assert_eq!(ahead.fill(&mut io, 1).await.unwrap(), 1);
        assert_eq!(ahead.unread(), b"ya");
        assert_eq!(ahead.fill(&mut io, READ_BYTES).await.unwrap(), 5);
        assert_eq!(ahead.fill(&mut io, READ_BYTES).await.unwrap(), 0);
        ahead.consume(2);
        assert_eq!(ahead.into_unread(), b"bcdef");
    }
}
