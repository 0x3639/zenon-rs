//! Length-prefixed `/znn/eth/1` stream framing (`[be_u32(code) || be_u32(len) || RLP]`)
//! (`p2p/libp2p/stream_rw.go`).
//!
//! Locking discipline (`OWNERSHIP.tsv` row 39):
//! - Separate `tokio::sync::Mutex` for reader (`rmu`) and writer (`wmu`) halves.
//! - `parking_lot::Mutex` `dmu` orders write-deadline updates (`wlimit`).
//! - **STRICT LOCK ORDER**: `wmu -> dmu` (`write_msg` reads `wlimit` while holding `wmu`).
//! - `limit_write_deadline` acquires ONLY `dmu` (never `wmu` or `rmu`) and broadcasts
//!   the tightened deadline via `watch::Sender` so an active stalled write holding `wmu`
//!   aborts by `wlimit` at the latest.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::io::{
    AsyncRead as FutAsyncRead, AsyncReadExt, AsyncWrite as FutAsyncWrite, AsyncWriteExt,
};
use libp2p::{Multiaddr, PeerId};
use parking_lot::Mutex as SyncMutex;
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio_util::sync::CancellationToken;

use super::server::{FRAME_READ_TIMEOUT, FRAME_WRITE_TIMEOUT};
use crate::message::{Msg, MsgPayload, MsgReadWriter, MsgReader, MsgWriter};
use crate::peer_error::P2pError;

/// Maximum payload size accepted in a single `/znn/eth/1` frame (10 MiB).
pub const MAX_MESSAGE_SIZE: u32 = 10 * 1024 * 1024;

/// Maximum buffer allocated before payload bytes arrive; doubles up to declared size.
pub const INITIAL_PAYLOAD_BUFFER: usize = 64 * 1024;

/// Stream metadata carried alongside a `/znn/eth/1` connection.
#[derive(Clone, Debug, Default)]
pub struct StreamMeta {
    pub remote_peer: Option<PeerId>,
    pub remote_addr: Option<Multiaddr>,
    pub local_addr: Option<Multiaddr>,
}

type BoxReader = Box<dyn FutAsyncRead + Unpin + Send + 'static>;
type BoxWriter = Box<dyn FutAsyncWrite + Unpin + Send + 'static>;

struct DeadlineState {
    wlimit: Option<Instant>,
    tx: watch::Sender<Option<Instant>>,
}

/// Framed `/znn/eth/1` message stream (`OWNERSHIP.tsv` row 39, `libp2p.StreamRW`).
pub struct StreamRw {
    rmu: AsyncMutex<Option<BoxReader>>,
    wmu: AsyncMutex<Option<BoxWriter>>,
    dmu: SyncMutex<DeadlineState>,
    reset_token: CancellationToken,
    meta: StreamMeta,
}

impl StreamRw {
    /// Creates a [`StreamRw`] from any `futures::AsyncRead + futures::AsyncWrite + Unpin + Send`
    /// stream (including `libp2p::Stream`).
    pub fn new<S>(stream: S, meta: StreamMeta) -> Arc<Self>
    where
        S: FutAsyncRead + FutAsyncWrite + Unpin + Send + 'static,
    {
        let (r, w) = stream.split();
        Self::from_parts(Box::new(r), Box::new(w), meta)
    }

    /// Creates a [`StreamRw`] from already-split reader and writer halves.
    pub fn from_parts(reader: BoxReader, writer: BoxWriter, meta: StreamMeta) -> Arc<Self> {
        let (tx, _rx) = watch::channel(None);
        Arc::new(Self {
            rmu: AsyncMutex::new(Some(reader)),
            wmu: AsyncMutex::new(Some(writer)),
            dmu: SyncMutex::new(DeadlineState { wlimit: None, tx }),
            reset_token: CancellationToken::new(),
            meta,
        })
    }

    pub fn meta(&self) -> &StreamMeta {
        &self.meta
    }

    /// Reads one message with explicit maximum payload size and read timeout
    /// (`StreamRW.ReadMsgLimitedTimeout`).
    pub async fn read_msg_limited_timeout(
        &self,
        max_size: u32,
        timeout: Duration,
    ) -> Result<Msg, P2pError> {
        let mut rg = self.rmu.lock().await;
        if rg.is_none() {
            return Err(P2pError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF",
            )));
        }

        let res = {
            let reader = rg.as_mut().expect("checked Some above");
            let read_op = async {
                let mut header = [0u8; 8];
                read_exact_eof(&mut *reader, &mut header).await?;
                let code = u64::from(u32::from_be_bytes([
                    header[0], header[1], header[2], header[3],
                ]));
                let size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);

                if size > max_size {
                    return Err(P2pError::other(format!(
                        "message too large: {size} bytes (max {max_size})"
                    )));
                }

                let payload = read_payload_progressive(&mut *reader, size as usize).await?;
                Ok(Msg {
                    code,
                    size,
                    payload: MsgPayload::from_bytes(Bytes::from(payload)),
                    received_at: SystemTime::now(),
                })
            };

            tokio::select! {
                biased;
                _ = self.reset_token.cancelled() => {
                    Err(P2pError::Io(io::Error::new(io::ErrorKind::ConnectionReset, "stream reset")))
                }
                res = tokio::time::timeout(timeout, read_op) => {
                    match res {
                        Ok(inner) => inner,
                        Err(_) => Err(P2pError::Io(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "stream read timeout",
                        ))),
                    }
                }
            }
        };

        if self.reset_token.is_cancelled() {
            *rg = None;
        }
        res
    }

    /// Tightens the latest write deadline to `deadline`, immediately waking any stalled
    /// `write_msg` holding `wmu` (`StreamRW.limitWriteDeadline`).
    ///
    /// Acquires ONLY `dmu` (never `wmu` or `rmu`), preserving strict `wmu -> dmu` order.
    pub fn limit_write_deadline(&self, deadline: Instant) {
        let mut d = self.dmu.lock();
        let should_update = match d.wlimit {
            None => true,
            Some(prev) => deadline < prev,
        };
        if should_update {
            d.wlimit = Some(deadline);
            let _ = d.tx.send(Some(deadline));
        }
    }

    /// Gracefully closes the stream (`stream.Close()`): bounds `w.close()` by remaining
    /// `wlimit` / `DISC_WRITE_TIMEOUT`, always cancels `reset_token`, and drops both
    /// underlying stream halves so stalled streams never hang teardown.
    pub async fn close_graceful(&self) {
        let (writer, close_budget) = {
            let mut wg = self.wmu.lock().await;
            // Strict lock order: wmu -> dmu (dropped before any .await).
            let budget = {
                let d = self.dmu.lock();
                match d.wlimit {
                    Some(lim) => lim.saturating_duration_since(Instant::now()),
                    None => super::peer::DISC_WRITE_TIMEOUT,
                }
            };
            (wg.take(), budget)
        };
        if let Some(mut w) = writer {
            if !close_budget.is_zero() {
                let _ = tokio::time::timeout(close_budget, w.close()).await;
            }
            drop(w);
        }
        self.reset_token.cancel();
        let _ = self.rmu.lock().await.take();
    }

    /// Immediately resets the stream, unblocking any in-flight read/write (`stream.Reset()`)
    /// and dropping any uncontended underlying stream halves immediately.
    pub fn reset(&self) {
        self.reset_token.cancel();
        self.limit_write_deadline(Instant::now());
        if let Ok(mut wg) = self.wmu.try_lock() {
            wg.take();
        }
        if let Ok(mut rg) = self.rmu.try_lock() {
            rg.take();
        }
    }

    /// Resets the stream and awaits release of both underlying halves so the wire stream
    /// is guaranteed dropped before returning (matching Go `c.stream.Reset()`).
    pub async fn reset_and_drop(&self) {
        self.reset();
        let _ = self.wmu.lock().await.take();
        let _ = self.rmu.lock().await.take();
    }
}

impl MsgReader for StreamRw {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async move {
            self.read_msg_limited_timeout(MAX_MESSAGE_SIZE, FRAME_READ_TIMEOUT)
                .await
        })
    }
}

impl MsgWriter for StreamRw {
    fn write_msg(&self, mut msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            let mut wg = self.wmu.lock().await;

            // Validate payload BEFORE writing anything to the stream (matching Go stream_rw.go:143-152).
            let payload = msg.read_all();
            if payload.len() > MAX_MESSAGE_SIZE as usize {
                return Err(P2pError::other(format!(
                    "message too large: payload exceeds {MAX_MESSAGE_SIZE} bytes"
                )));
            }
            if msg.size as usize != payload.len() {
                return Err(P2pError::other(format!(
                    "declared message size {} does not match payload length {}",
                    msg.size,
                    payload.len()
                )));
            }

            if wg.is_none() {
                return Err(P2pError::Io(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "stream closed",
                )));
            }

            // Lock order: wmu -> dmu (brief read, dropped BEFORE .await!).
            let (mut effective_deadline, mut watch_rx) = {
                let d = self.dmu.lock();
                let default_dl = Instant::now() + FRAME_WRITE_TIMEOUT;
                let eff = match d.wlimit {
                    Some(lim) if lim < default_dl => lim,
                    _ => default_dl,
                };
                (eff, d.tx.subscribe())
            };

            let mut header = [0u8; 8];
            header[0..4].copy_from_slice(&(msg.code as u32).to_be_bytes());
            header[4..8].copy_from_slice(&(payload.len() as u32).to_be_bytes());

            let res = {
                let writer = wg.as_mut().expect("checked Some above");
                let write_fut = async {
                    writer.write_all(&header).await?;
                    if !payload.is_empty() {
                        writer.write_all(&payload).await?;
                    }
                    writer.flush().await?;
                    Ok::<(), io::Error>(())
                };
                tokio::pin!(write_fut);

                loop {
                    let rem = effective_deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break Err(P2pError::Io(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "write deadline exceeded",
                        )));
                    }
                    tokio::select! {
                        biased;
                        _ = self.reset_token.cancelled() => {
                            break Err(P2pError::Io(io::Error::new(
                                io::ErrorKind::ConnectionReset,
                                "stream reset",
                            )));
                        }
                        res = &mut write_fut => {
                            break res.map_err(P2pError::Io);
                        }
                        _ = tokio::time::sleep(rem) => {
                            break Err(P2pError::Io(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "write deadline exceeded",
                            )));
                        }
                        changed = watch_rx.changed() => {
                            if changed.is_ok() {
                                if let Some(new_lim) = *watch_rx.borrow() {
                                    if new_lim < effective_deadline {
                                        effective_deadline = new_lim;
                                    }
                                }
                            }
                        }
                    }
                }
            };

            if self.reset_token.is_cancelled() {
                *wg = None;
            }
            res
        })
    }
}

impl MsgReadWriter for StreamRw {}

async fn read_exact_eof<R: FutAsyncRead + Unpin + ?Sized>(
    r: &mut R,
    buf: &mut [u8],
) -> Result<(), P2pError> {
    let mut read = 0usize;
    while read < buf.len() {
        let n = r.read(&mut buf[read..]).await?;
        if n == 0 {
            if read == 0 {
                return Err(P2pError::Other("EOF".into()));
            }
            return Err(P2pError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF",
            )));
        }
        read += n;
    }
    Ok(())
}

/// Progressive payload reader (`readPayload` in `p2p/libp2p/stream_rw.go`).
///
/// Allocates at most `min(size, INITIAL_PAYLOAD_BUFFER)` initially and doubles as bytes arrive,
/// ending with an exact-sized `Vec<u8>`.
async fn read_payload_progressive<R: FutAsyncRead + Unpin + ?Sized>(
    r: &mut R,
    size: usize,
) -> Result<Vec<u8>, P2pError> {
    if size == 0 {
        return Ok(Vec::new());
    }
    let mut buf = vec![0u8; size.min(INITIAL_PAYLOAD_BUFFER)];
    let mut read = 0usize;
    loop {
        while read < buf.len() {
            let n = r.read(&mut buf[read..]).await?;
            if n == 0 {
                if read == 0 {
                    return Err(P2pError::Other("EOF".into()));
                }
                return Err(P2pError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF",
                )));
            }
            read += n;
        }
        if read == size {
            return Ok(buf);
        }
        let next_cap = (buf.len() * 2).min(size);
        let mut grown = vec![0u8; next_cap];
        grown[..read].copy_from_slice(&buf[..read]);
        buf = grown;
    }
}

/// Adapter converting a `tokio::io::{AsyncRead, AsyncWrite}` stream (like `DuplexStream` or
/// `TcpStream`) into `futures::io::{AsyncRead, AsyncWrite}` for tests and in-memory pipes.
pub struct TokioCompatStream<S>(pub S);

impl<S: tokio::io::AsyncRead + Unpin> FutAsyncRead for TokioCompatStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let mut rb = tokio::io::ReadBuf::new(buf);
        match Pin::new(&mut self.0).poll_read(cx, &mut rb) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(rb.filled().len())),
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> FutAsyncWrite for TokioCompatStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use alloy_rlp::{Decodable, Encodable};
    use parking_lot::Mutex as SyncMutex;

    use super::*;

    struct MemBufReader {
        data: Arc<SyncMutex<Vec<u8>>>,
        pos: usize,
        max_chunk: usize,
    }

    impl FutAsyncRead for MemBufReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            let g = self.data.lock();
            let rem = g.len() - self.pos;
            if rem == 0 {
                return Poll::Ready(Ok(0));
            }
            let n = rem.min(buf.len()).min(self.max_chunk);
            buf[..n].copy_from_slice(&g[self.pos..self.pos + n]);
            drop(g);
            self.pos += n;
            Poll::Ready(Ok(n))
        }
    }

    struct MemBufWriter(Arc<SyncMutex<Vec<u8>>>);

    impl FutAsyncWrite for MemBufWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.0.lock().extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    type SharedBuf = Arc<SyncMutex<Vec<u8>>>;

    fn mem_stream(read_bytes: Vec<u8>, max_chunk: usize) -> (Arc<StreamRw>, SharedBuf, SharedBuf) {
        let rbuf = Arc::new(SyncMutex::new(read_bytes));
        let wbuf = Arc::new(SyncMutex::new(Vec::new()));
        let rw = StreamRw::from_parts(
            Box::new(MemBufReader {
                data: Arc::clone(&rbuf),
                pos: 0,
                max_chunk,
            }),
            Box::new(MemBufWriter(Arc::clone(&wbuf))),
            StreamMeta::default(),
        );
        (rw, rbuf, wbuf)
    }

    /// Ports of `stream_rw_test.go`.
    #[tokio::test]
    async fn stream_rw_read_write_bounds_and_roundtrip() {
        // 1. ReadMsg & WriteMsg exact wire format
        let items: Vec<String> = vec!["hello".into(), "world".into()];
        let mut rlp_payload = Vec::new();
        items.encode(&mut rlp_payload);
        let mut raw = Vec::new();
        raw.extend_from_slice(&42u32.to_be_bytes());
        raw.extend_from_slice(&(rlp_payload.len() as u32).to_be_bytes());
        raw.extend_from_slice(&rlp_payload);

        let (rw, _, wbuf) = mem_stream(raw.clone(), usize::MAX);
        let mut msg = rw.read_msg().await.unwrap();
        assert_eq!(msg.code, 42);
        let dec: Vec<String> = msg.decode().unwrap();
        assert_eq!(dec, items);

        rw.write_msg(Msg::from_bytes(42, rlp_payload.clone()))
            .await
            .unwrap();
        assert_eq!(*wbuf.lock(), raw);

        // 2. Rejects size mismatch (larger or smaller) without writing any bytes
        let (rw2, _, wbuf2) = mem_stream(vec![], usize::MAX);
        assert!(rw2
            .write_msg(Msg::with_declared_size(1, 100, b"short".as_slice()))
            .await
            .is_err());
        assert!(wbuf2.lock().is_empty());
        assert!(rw2
            .write_msg(Msg::with_declared_size(
                1,
                2,
                b"longer than declared".as_slice()
            ))
            .await
            .is_err());
        assert!(wbuf2.lock().is_empty());

        // 3. Empty payload
        let mut empty_hdr = Vec::new();
        empty_hdr.extend_from_slice(&5u32.to_be_bytes());
        empty_hdr.extend_from_slice(&0u32.to_be_bytes());
        let (rw_empty, _, _) = mem_stream(empty_hdr, usize::MAX);
        let msg = rw_empty.read_msg().await.unwrap();
        assert_eq!(msg.code, 5);
        assert_eq!(msg.size, 0);

        // 4. Rejects 1 byte over max without reading payload
        let mut over = Vec::new();
        over.extend_from_slice(&1u32.to_be_bytes());
        over.extend_from_slice(&(MAX_MESSAGE_SIZE + 1).to_be_bytes());
        over.extend_from_slice(b"sentinel");
        let (rw_over, _, _) = mem_stream(over, usize::MAX);
        let err = rw_over.read_msg().await.unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "message too large: {} bytes (max {})",
                MAX_MESSAGE_SIZE + 1,
                MAX_MESSAGE_SIZE
            )
        );

        // 5. Progressive buffer boundaries with short reads (4093-byte chunks)
        for size in [
            0,
            1,
            INITIAL_PAYLOAD_BUFFER - 1,
            INITIAL_PAYLOAD_BUFFER,
            INITIAL_PAYLOAD_BUFFER + 1,
            2 * INITIAL_PAYLOAD_BUFFER + 7,
            3 * INITIAL_PAYLOAD_BUFFER + 7,
        ] {
            let payload: Vec<u8> = (0..size).map(|i| ((i * 31) & 0xff) as u8).collect();
            let mut frame = Vec::with_capacity(8 + size);
            frame.extend_from_slice(&7u32.to_be_bytes());
            frame.extend_from_slice(&(size as u32).to_be_bytes());
            frame.extend_from_slice(&payload);
            let (rw_s, _, _) = mem_stream(frame, 4093);
            let mut got = rw_s.read_msg().await.unwrap();
            assert_eq!(got.code, 7);
            assert_eq!(got.size as usize, size);
            assert_eq!(got.read_all().as_ref(), payload.as_slice());
        }

        // 6. Truncated payload past first buffer -> UnexpectedEof
        let mut trunc = Vec::new();
        trunc.extend_from_slice(&1u32.to_be_bytes());
        trunc.extend_from_slice(&((3 * INITIAL_PAYLOAD_BUFFER) as u32).to_be_bytes());
        trunc.resize(8 + 2 * INITIAL_PAYLOAD_BUFFER, 0);
        let (rw_tr, _, _) = mem_stream(trunc, usize::MAX);
        let err = rw_tr.read_msg().await.unwrap_err();
        assert!(matches!(
            err,
            P2pError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof
        ));

        // 7. Full-duplex roundtrip over Tokio duplex
        let (c1, c2) = tokio::io::duplex(4096);
        let rw1 = StreamRw::new(TokioCompatStream(c1), StreamMeta::default());
        let rw2 = StreamRw::new(TokioCompatStream(c2), StreamMeta::default());
        let mut enc = Vec::new();
        99u64.encode(&mut enc);
        let (wres, rres) = tokio::join!(rw1.write_msg(Msg::from_bytes(7, enc)), rw2.read_msg());
        wres.unwrap();
        let mut got = rres.unwrap();
        assert_eq!(got.code, 7);
        assert_eq!(u64::decode(&mut got.read_all().as_ref()).unwrap(), 99);
    }

    /// Verifies `limit_write_deadline` immediately cuts short an active stalled write holding `wmu`.
    #[tokio::test]
    async fn limit_write_deadline_cuts_short_stalled_write() {
        struct StalledWriter;
        impl FutAsyncWrite for StalledWriter {
            fn poll_write(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &[u8],
            ) -> Poll<io::Result<usize>> {
                Poll::Pending
            }
            fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Pending
            }
            fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }
        struct EmptyReader;
        impl FutAsyncRead for EmptyReader {
            fn poll_read(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &mut [u8],
            ) -> Poll<io::Result<usize>> {
                Poll::Pending
            }
        }

        let rw = StreamRw::from_parts(
            Box::new(EmptyReader),
            Box::new(StalledWriter),
            StreamMeta::default(),
        );
        let rw_w = Arc::clone(&rw);
        let h = tokio::spawn(
            async move { rw_w.write_msg(Msg::from_bytes(1, b"abc".as_slice())).await },
        );

        tokio::time::sleep(Duration::from_millis(30)).await;
        // Cut deadline from 20s down to 50ms WITHOUT needing `wmu`.
        rw.limit_write_deadline(Instant::now() + Duration::from_millis(50));

        let err = tokio::time::timeout(Duration::from_secs(2), h)
            .await
            .expect("stalled write was not cut short by limit_write_deadline")
            .unwrap()
            .unwrap_err();
        assert!(matches!(err, P2pError::Io(e) if e.kind() == io::ErrorKind::TimedOut));
    }
}
