//! P2P message framing primitives, in-memory `MsgPipe`, and deadline wrapper (`p2p/message.go`).

use std::fmt;
use std::future::Future;
use std::io::{self, Read};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::{mpsc, oneshot, Mutex};
use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::rlp::{self, RlpError};

use crate::peer_error::{DiscReason, P2pError, PeerError, PeerErrorCode};

/// Standard boxed `Send` future alias (replaces `futures::future::BoxFuture`).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Canonical RLP encoder trait backed by `zenon_common::rlp` (zero `alloy-rlp`).
pub trait RlpEncode {
    fn rlp_encode(&self, out: &mut Vec<u8>);

    fn rlp_to_vec(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.rlp_encode(&mut out);
        out
    }

    fn rlp_length(&self) -> usize {
        self.rlp_to_vec().len()
    }
}

/// Canonical RLP decoder trait backed by `zenon_common::rlp` (zero `alloy-rlp`).
pub trait RlpDecode: Sized {
    fn rlp_decode(src: &mut &[u8]) -> Result<Self, RlpError>;
}

impl RlpEncode for u64 {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_u64(*self, out);
    }
}

impl RlpDecode for u64 {
    fn rlp_decode(src: &mut &[u8]) -> Result<Self, RlpError> {
        rlp::decode_u64(src)
    }
}

impl RlpEncode for u32 {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_u64(u64::from(*self), out);
    }
}

impl RlpDecode for u32 {
    fn rlp_decode(src: &mut &[u8]) -> Result<Self, RlpError> {
        let v = rlp::decode_u64(src)?;
        Self::try_from(v).map_err(|_| RlpError::IntegerOverflow)
    }
}

impl RlpEncode for u16 {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_u64(u64::from(*self), out);
    }
}

impl RlpDecode for u16 {
    fn rlp_decode(src: &mut &[u8]) -> Result<Self, RlpError> {
        let v = rlp::decode_u64(src)?;
        Self::try_from(v).map_err(|_| RlpError::IntegerOverflow)
    }
}

impl RlpEncode for u8 {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_u64(u64::from(*self), out);
    }
}

impl RlpDecode for u8 {
    fn rlp_decode(src: &mut &[u8]) -> Result<Self, RlpError> {
        let v = rlp::decode_u64(src)?;
        Self::try_from(v).map_err(|_| RlpError::IntegerOverflow)
    }
}

impl RlpEncode for DiscReason {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_u64(self.0, out);
    }
}

impl RlpDecode for DiscReason {
    fn rlp_decode(src: &mut &[u8]) -> Result<Self, RlpError> {
        Ok(Self(rlp::decode_u64(src)?))
    }
}

impl RlpEncode for [u8] {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_bytes(self, out);
    }
}

impl<const N: usize> RlpEncode for [u8; N] {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_bytes(self, out);
    }
}

impl<const N: usize> RlpDecode for [u8; N] {
    fn rlp_decode(src: &mut &[u8]) -> Result<Self, RlpError> {
        rlp::decode_fixed_bytes::<N>(src)
    }
}

impl RlpEncode for Vec<u8> {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_bytes(self, out);
    }
}

impl RlpDecode for Vec<u8> {
    fn rlp_decode(src: &mut &[u8]) -> Result<Self, RlpError> {
        Ok(rlp::decode_bytes(src)?.to_vec())
    }
}

impl RlpEncode for str {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_bytes(self.as_bytes(), out);
    }
}

impl RlpEncode for String {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_bytes(self.as_bytes(), out);
    }
}

impl RlpDecode for String {
    fn rlp_decode(src: &mut &[u8]) -> Result<Self, RlpError> {
        let raw = rlp::decode_bytes(src)?;
        Ok(String::from_utf8_lossy(raw).into_owned())
    }
}

impl RlpEncode for Vec<String> {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        let mut body = Vec::new();
        for item in self {
            item.rlp_encode(&mut body);
        }
        rlp::encode_list_header(body.len(), out);
        out.extend_from_slice(&body);
    }
}

impl RlpDecode for Vec<String> {
    fn rlp_decode(src: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(src)?;
        let mut out = Vec::new();
        while !payload.is_empty() {
            out.push(String::rlp_decode(&mut payload)?);
        }
        Ok(out)
    }
}

impl<T: RlpEncode + ?Sized> RlpEncode for &T {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        (**self).rlp_encode(out);
    }
}

/// Message payload buffer carrying an optional consumption notification for [`MsgPipeRw`].
pub struct MsgPayload {
    data: Vec<u8>,
    pos: usize,
    consumed: Option<oneshot::Sender<()>>,
}

impl fmt::Debug for MsgPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MsgPayload")
            .field("len", &self.data.len())
            .field("pos", &self.pos)
            .finish()
    }
}

impl MsgPayload {
    pub fn from_bytes(data: impl Into<Vec<u8>>) -> Self {
        Self {
            data: data.into(),
            pos: 0,
            consumed: None,
        }
    }

    pub fn empty() -> Self {
        Self::from_bytes(Vec::new())
    }

    pub(crate) fn attach_consumed(&mut self, tx: oneshot::Sender<()>) {
        self.consumed = Some(tx);
    }

    pub fn remaining(&self) -> &[u8] {
        &self.data[self.pos..]
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    fn signal_consumed(&mut self) {
        if let Some(tx) = self.consumed.take() {
            let _ = tx.send(());
        }
    }

    /// Consumes all remaining bytes and notifies any waiting [`MsgPipeRw`] sender.
    pub fn read_all(&mut self) -> Vec<u8> {
        let out = if self.pos == 0 {
            std::mem::take(&mut self.data)
        } else {
            let rem = self.data[self.pos..].to_vec();
            self.data.clear();
            rem
        };
        self.pos = 0;
        self.signal_consumed();
        out
    }

    /// Discards all remaining payload bytes and notifies any waiting sender.
    pub fn discard(&mut self) {
        self.pos = self.data.len();
        self.signal_consumed();
    }
}

impl Read for MsgPayload {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let rem = &self.data[self.pos..];
        if rem.is_empty() {
            self.signal_consumed();
            return Ok(0);
        }
        let n = rem.len().min(buf.len());
        buf[..n].copy_from_slice(&rem[..n]);
        self.pos += n;
        if self.pos >= self.data.len() {
            self.signal_consumed();
        }
        Ok(n)
    }
}

/// Structure of a P2P message (`p2p.Msg`).
#[derive(Debug)]
pub struct Msg {
    pub code: u64,
    pub size: u32,
    pub payload: MsgPayload,
    pub received_at: SystemTime,
}

impl Msg {
    /// Creates a message whose declared `size` matches `payload.len()`.
    pub fn from_bytes(code: u64, payload: impl Into<Vec<u8>>) -> Self {
        let data: Vec<u8> = payload.into();
        let size = u32::try_from(data.len()).unwrap_or(u32::MAX);
        Self {
            code,
            size,
            payload: MsgPayload::from_bytes(data),
            received_at: SystemTime::now(),
        }
    }

    /// Creates a message with an explicit declared `size` (used to test mismatch/overflow guards).
    pub fn with_declared_size(code: u64, size: u32, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            code,
            size,
            payload: MsgPayload::from_bytes(payload),
            received_at: SystemTime::now(),
        }
    }

    /// Creates a message with an empty payload (`size = 0`).
    pub fn empty(code: u64) -> Self {
        Self::from_bytes(code, Vec::new())
    }

    /// Parses the RLP content of the message into `T`, matching Go `Msg.Decode`.
    ///
    /// Consumes the payload (notifying any waiting `MsgPipe` writer) and wraps RLP errors in
    /// [`PeerErrorCode::InvalidMsg`].
    pub fn decode<T: RlpDecode>(&mut self) -> Result<T, P2pError> {
        let bytes = self.payload.read_all();
        let mut slice = bytes.as_slice();
        match T::rlp_decode(&mut slice) {
            Ok(val) => Ok(val),
            Err(err) => Err(P2pError::Peer(PeerError::new(
                PeerErrorCode::InvalidMsg,
                format!("(code {:x}) (size {}) {}", self.code, self.size, err),
            ))),
        }
    }

    /// Discards any remaining payload data.
    pub fn discard(&mut self) -> Result<(), P2pError> {
        self.payload.discard();
        Ok(())
    }

    /// Reads and returns all remaining payload bytes.
    pub fn read_all(&mut self) -> Vec<u8> {
        self.payload.read_all()
    }
}

impl fmt::Display for Msg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "msg #{} ({} bytes)", self.code, self.size)
    }
}

/// Read half of a message transport (`p2p.MsgReader`).
pub trait MsgReader: Send + Sync {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>>;
}

/// Write half of a message transport (`p2p.MsgWriter`).
pub trait MsgWriter: Send + Sync {
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<(), P2pError>>;
}

/// Full-duplex message transport (`p2p.MsgReadWriter`).
///
/// Implementations ensure `read_msg` and `write_msg` can be called concurrently from
/// separate tasks.
pub trait MsgReadWriter: MsgReader + MsgWriter {
    /// Optional cancellation token cancelled when the underlying peer closes.
    ///
    /// Implemented by `ProtoRw` in both the `legacy` and `modern::backend` peers so protocol
    /// handlers can terminate non-connection waits when a peer disconnects.
    fn closed(&self) -> Option<CancellationToken> {
        None
    }
}

/// Encodes `data` as RLP and writes a message with `msgcode` (`p2p.Send`).
///
/// Encoding happens eagerly before the returned future suspends so callers do not hold
/// references to `data` across `.await`.
pub fn send<'a, W: MsgWriter + ?Sized, T: RlpEncode + ?Sized>(
    w: &'a W,
    msgcode: u64,
    data: &T,
) -> BoxFuture<'a, Result<(), P2pError>> {
    let buf = data.rlp_to_vec();
    Box::pin(async move {
        let size = u32::try_from(buf.len())
            .map_err(|_| P2pError::other("encoded message exceeds u32::MAX"))?;
        w.write_msg(Msg::with_declared_size(msgcode, size, buf))
            .await
    })
}

/// Writes pre-encoded RLP payload bytes with `msgcode`.
pub fn send_raw<'a, W: MsgWriter + ?Sized>(
    w: &'a W,
    msgcode: u64,
    payload: Vec<u8>,
) -> BoxFuture<'a, Result<(), P2pError>> {
    Box::pin(async move {
        let size = u32::try_from(payload.len())
            .map_err(|_| P2pError::other("encoded message exceeds u32::MAX"))?;
        w.write_msg(Msg::with_declared_size(msgcode, size, payload))
            .await
    })
}

/// Encodes an empty RLP list `[]` (`0xc0`) and writes it with `msgcode` (Go `SendItems(w, code)`).
pub async fn send_empty_list<W: MsgWriter + ?Sized>(w: &W, msgcode: u64) -> Result<(), P2pError> {
    w.write_msg(Msg::from_bytes(msgcode, vec![0xc0])).await
}

/// Encodes `elems` as an RLP list `[e1, e2, ...]` and writes a message with `msgcode` (`p2p.SendItems`).
///
/// Encoding happens eagerly before returning the future so `&[&dyn RlpEncode]` is never
/// held across an `.await` point (preserving `Send` for spawned Tokio tasks).
pub fn send_items<'a, W: MsgWriter + ?Sized>(
    w: &'a W,
    msgcode: u64,
    elems: &[&(dyn RlpEncode + Sync)],
) -> BoxFuture<'a, Result<(), P2pError>> {
    let mut body = Vec::new();
    for elem in elems {
        elem.rlp_encode(&mut body);
    }
    let mut buf = Vec::with_capacity(rlp::list_header_len(body.len()) + body.len());
    rlp::encode_list_header(body.len(), &mut buf);
    buf.extend_from_slice(&body);
    Box::pin(async move {
        let size = u32::try_from(buf.len())
            .map_err(|_| P2pError::other("encoded message exceeds u32::MAX"))?;
        w.write_msg(Msg::with_declared_size(msgcode, size, buf))
            .await
    })
}

/// Reads a message from `r` and verifies its code and optionally its RLP-encoded content (`p2p.ExpectMsg`).
pub async fn expect_msg<R: MsgReader + ?Sized, T: RlpEncode + ?Sized>(
    r: &R,
    code: u64,
    content: Option<&T>,
) -> Result<(), P2pError> {
    let mut msg = r.read_msg().await?;
    if msg.code != code {
        return Err(P2pError::other(format!(
            "message code mismatch: got {}, expected {}",
            msg.code, code
        )));
    }
    match content {
        None => msg.discard(),
        Some(expected) => {
            let expected_enc = expected.rlp_to_vec();
            if msg.size as usize != expected_enc.len() {
                return Err(P2pError::other(format!(
                    "message size mismatch: got {}, want {}",
                    msg.size,
                    expected_enc.len()
                )));
            }
            let actual = msg.read_all();
            if actual.as_slice() != expected_enc.as_slice() {
                return Err(P2pError::other(format!(
                    "message payload mismatch:\ngot:  {}\nwant: {}",
                    encode_hex(&actual),
                    encode_hex(&expected_enc)
                )));
            }
            Ok(())
        }
    }
}

/// Wraps a [`MsgReadWriter`] with independent read/write `tokio::sync::Mutex` locks and
/// per-operation read/write timeouts (`OWNERSHIP.tsv` row 30, `p2p.netWrapper`).
///
/// Separate `rmu` and `wmu` locks allow concurrent reads and writes without deadlock;
/// neither lock is ever acquired while holding the other.
pub struct NetWrapper<T> {
    rmu: Mutex<()>,
    wmu: Mutex<()>,
    rtimeout: Duration,
    wtimeout: Duration,
    wrapped: Arc<T>,
}

impl<T: MsgReadWriter + 'static> NetWrapper<T> {
    pub fn new(wrapped: Arc<T>, rtimeout: Duration, wtimeout: Duration) -> Self {
        Self {
            rmu: Mutex::new(()),
            wmu: Mutex::new(()),
            rtimeout,
            wtimeout,
            wrapped,
        }
    }
}

impl<T: MsgReadWriter + 'static> MsgReader for NetWrapper<T> {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async move {
            let _guard = self.rmu.lock().await;
            tokio::time::timeout(self.rtimeout, self.wrapped.read_msg())
                .await
                .map_err(|_| {
                    P2pError::Io(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "read timeout exceeded",
                    ))
                })?
        })
    }
}

impl<T: MsgReadWriter + 'static> MsgWriter for NetWrapper<T> {
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            let _guard = self.wmu.lock().await;
            tokio::time::timeout(self.wtimeout, self.wrapped.write_msg(msg))
                .await
                .map_err(|_| {
                    P2pError::Io(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "write timeout exceeded",
                    ))
                })?
        })
    }
}

impl<T: MsgReadWriter + 'static> MsgReadWriter for NetWrapper<T> {
    fn closed(&self) -> Option<CancellationToken> {
        self.wrapped.closed()
    }
}

struct PipeItem {
    msg: Msg,
    delivered: oneshot::Sender<()>,
}

/// Endpoint of a full-duplex in-memory [`MsgReadWriter`] pipe (`OWNERSHIP.tsv` row 31, `p2p.MsgPipeRW`).
pub struct MsgPipeRw {
    w: mpsc::Sender<PipeItem>,
    r: Mutex<mpsc::Receiver<PipeItem>>,
    closing: CancellationToken,
    closed: Arc<AtomicBool>,
}

/// Creates a full-duplex in-memory message pipe (`p2p.MsgPipe`).
pub fn msg_pipe() -> (Arc<MsgPipeRw>, Arc<MsgPipeRw>) {
    let (tx1, rx1) = mpsc::channel(1);
    let (tx2, rx2) = mpsc::channel(1);
    let closing = CancellationToken::new();
    let closed = Arc::new(AtomicBool::new(false));
    let rw1 = Arc::new(MsgPipeRw {
        w: tx1,
        r: Mutex::new(rx2),
        closing: closing.clone(),
        closed: Arc::clone(&closed),
    });
    let rw2 = Arc::new(MsgPipeRw {
        w: tx2,
        r: Mutex::new(rx1),
        closing,
        closed,
    });
    (rw1, rw2)
}

impl MsgPipeRw {
    /// Unblocks any pending reads and writes on both ends of the pipe. Idempotent.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.closing.cancel();
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

impl MsgWriter for MsgPipeRw {
    fn write_msg(&self, mut msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            if self.closed.load(Ordering::Acquire) {
                return Err(P2pError::PipeClosed);
            }
            let size = msg.size;
            let (consumed_tx, consumed_rx) = oneshot::channel();
            msg.payload.attach_consumed(consumed_tx);
            let (delivered_tx, delivered_rx) = oneshot::channel();

            let item = PipeItem {
                msg,
                delivered: delivered_tx,
            };

            let send_ok = tokio::select! {
                biased;
                _ = self.closing.cancelled() => false,
                res = self.w.send(item) => res.is_ok(),
            };
            if !send_ok {
                return Err(P2pError::PipeClosed);
            }

            // Wait for receiver to dequeue the message (matching Go's unbuffered channel send).
            let dequeued = tokio::select! {
                biased;
                _ = self.closing.cancelled() => false,
                res = delivered_rx => res.is_ok(),
            };
            if !dequeued {
                return Err(P2pError::PipeClosed);
            }

            if size > 0 {
                // Wait for payload read or discard (matching Go's eofSignal wait).
                tokio::select! {
                    _ = consumed_rx => {}
                    _ = self.closing.cancelled() => {}
                }
            }
            Ok(())
        })
    }
}

impl MsgReader for MsgPipeRw {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async move {
            if self.closed.load(Ordering::Acquire) {
                return Err(P2pError::PipeClosed);
            }
            let mut rx = self.r.lock().await;
            tokio::select! {
                biased;
                _ = self.closing.cancelled() => Err(P2pError::PipeClosed),
                maybe = rx.recv() => match maybe {
                    Some(item) => {
                        let _ = item.delivered.send(());
                        Ok(item.msg)
                    }
                    None => Err(P2pError::PipeClosed),
                }
            }
        })
    }
}

impl MsgReadWriter for MsgPipeRw {
    fn closed(&self) -> Option<CancellationToken> {
        Some(self.closing.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn msg_pipe_roundtrip_and_expect_msg() {
        let (a, b) = msg_pipe();
        let writer = tokio::spawn({
            let a = Arc::clone(&a);
            async move {
                send(&*a, 7, &"hello".to_string()).await.unwrap();
                send_items(&*a, 9, &[&42u64, &"zenon".to_string()])
                    .await
                    .unwrap();
            }
        });

        expect_msg(&*b, 7, Some(&"hello".to_string()))
            .await
            .unwrap();
        let mut msg2 = b.read_msg().await.unwrap();
        assert_eq!(msg2.code, 9);
        let raw = msg2.read_all();
        assert!(!raw.is_empty());

        writer.await.unwrap();
        a.close();
        a.close(); // idempotent
        assert!(matches!(b.read_msg().await, Err(P2pError::PipeClosed)));
        assert!(matches!(
            b.write_msg(Msg::empty(1)).await,
            Err(P2pError::PipeClosed)
        ));
    }

    #[tokio::test]
    async fn net_wrapper_enforces_independent_timeouts() {
        let (a, _b) = msg_pipe();
        let wrapped = NetWrapper::new(a, Duration::from_millis(30), Duration::from_millis(30));
        let err = wrapped.read_msg().await.unwrap_err();
        assert!(matches!(err, P2pError::Io(e) if e.kind() == io::ErrorKind::TimedOut));
    }
}
