//! Length-prefixed `/znn/eth/1` stream framing (`[be_u32(code) || be_u32(len) || RLP]`)
//! (`p2p/libp2p/stream_rw.go`) over P2P-A Yamux substreams.
//!
//! Locking discipline (`OWNERSHIP.tsv` row 39):
//! - Separate `tokio::sync::Mutex` for reader (`rmu`) and writer (`wmu`) halves.
//! - Synchronous `zenon_common::sync::Mutex` `dmu` orders write-deadline updates (`wlimit`).
//! - **STRICT LOCK ORDER**: `wmu -> dmu` (`write_msg` reads `wlimit` while holding `wmu`).
//! - `limit_write_deadline` acquires ONLY `dmu` (never `wmu` or `rmu`) and broadcasts
//!   the tightened deadline via `watch::Sender` so an active stalled write holding `wmu`
//!   aborts by `wlimit` at the latest.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex};

use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex as SyncMutex;

use super::peer::DISC_WRITE_TIMEOUT;
use super::server::{FRAME_READ_TIMEOUT, FRAME_WRITE_TIMEOUT};
use crate::legacy::DISC_MSG;
use crate::message::{BoxFuture, Msg, MsgReadWriter, MsgReader, MsgWriter};
use crate::modern::multiaddr::Multiaddr;
use crate::modern::multistream::LazyStream;
use crate::modern::noise::ModernPeerId;
use crate::modern::yamux::YamuxStream;
use crate::modern::ModernPeerSession;
use crate::peer_error::{encode_disc_reason, DiscReason, P2pError};

/// Maximum payload size accepted in a single `/znn/eth/1` frame (10 MiB).
pub const MAX_MESSAGE_SIZE: u32 = 10 * 1024 * 1024;

/// Maximum buffer allocated before payload bytes arrive; doubles up to declared size.
pub const INITIAL_PAYLOAD_BUFFER: usize = 64 * 1024;

/// Scratch buffer for payload bytes that are read only to be dropped.
const DISCARD_BUFFER: usize = 8 * 1024;

/// Stream metadata carried alongside a `/znn/eth/1` connection.
#[derive(Clone, Debug, Default)]
pub struct StreamMeta {
    pub remote_peer: Option<ModernPeerId>,
    pub remote_addr: Option<Multiaddr>,
    pub local_addr: Option<Multiaddr>,
    /// The connection the stream runs on (`stream.Conn()`).
    pub conn: Option<Arc<ModernPeerSession>>,
}

pub type BoxReader = Box<dyn AsyncRead + Unpin + Send + 'static>;
pub type BoxWriter = Box<dyn AsyncWrite + Unpin + Send + 'static>;

/// Byte stream carrying one `/znn/eth/1` substream.
///
/// [`EthStreamIo::reset_stream`] aborts the substream on the wire (`stream.Reset()`, a Yamux
/// `RST`); in-memory pipes keep the default no-op and are simply dropped.
pub trait EthStreamIo: AsyncRead + AsyncWrite + Unpin + Send + 'static {
    /// Aborts the substream (called right before the driver drops it on reset).
    fn reset_stream(&mut self) {}
}

impl EthStreamIo for YamuxStream {
    fn reset_stream(&mut self) {
        self.reset();
    }
}

impl EthStreamIo for LazyStream<YamuxStream> {
    fn reset_stream(&mut self) {
        self.get_ref().reset();
    }
}

impl EthStreamIo for tokio::io::DuplexStream {}

impl EthStreamIo for tokio::net::TcpStream {}

struct SplitIo {
    reader: BoxReader,
    writer: BoxWriter,
}

impl AsyncRead for SplitIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.reader).poll_read(cx, buf)
    }
}

impl AsyncWrite for SplitIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.writer).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.writer).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.writer).poll_shutdown(cx)
    }
}

impl EthStreamIo for SplitIo {}

/// `poll_read` into a plain slice, returning the number of bytes read (`0` = EOF).
fn poll_read_slice<S: AsyncRead + Unpin>(
    s: &mut S,
    cx: &mut Context<'_>,
    buf: &mut [u8],
) -> Poll<io::Result<usize>> {
    let mut rb = ReadBuf::new(buf);
    match Pin::new(s).poll_read(cx, &mut rb) {
        Poll::Ready(Ok(())) => Poll::Ready(Ok(rb.filled().len())),
        Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
        Poll::Pending => Poll::Pending,
    }
}

/// One step of reading a frame. Header and payload are separate requests, so the caller decides
/// what to do with a payload before any of it is allocated or read.
enum ReadKind {
    /// The 8-byte header, refusing a payload longer than `max_size`.
    Header { max_size: u32 },
    /// Exactly `size` payload bytes.
    Payload { size: usize },
    /// `size` payload bytes, dropped as they arrive.
    Discard { size: usize },
}

enum ReadData {
    Header { code: u64, size: u32 },
    Payload(Vec<u8>),
    Discarded,
}

type ReadReply = oneshot::Sender<Result<ReadData, P2pError>>;

struct ReadReq {
    kind: ReadKind,
    reply: ReadReply,
}

struct WriteReq {
    frame: Vec<u8>,
    reply: oneshot::Sender<Result<(), P2pError>>,
}

struct CloseReq {
    reply: oneshot::Sender<()>,
}

enum ReadPhase {
    Header {
        max_size: u32,
        buf: [u8; 8],
        pos: usize,
    },
    Payload {
        size: usize,
        buf: Vec<u8>,
        pos: usize,
    },
    Discard {
        left: usize,
        scratch: Vec<u8>,
    },
}

impl From<ReadKind> for ReadPhase {
    fn from(kind: ReadKind) -> Self {
        match kind {
            ReadKind::Header { max_size } => Self::Header {
                max_size,
                buf: [0u8; 8],
                pos: 0,
            },
            ReadKind::Payload { size } => Self::Payload {
                size,
                buf: vec![0u8; size.min(INITIAL_PAYLOAD_BUFFER)],
                pos: 0,
            },
            ReadKind::Discard { size } => Self::Discard {
                left: size,
                scratch: vec![0u8; size.min(DISCARD_BUFFER)],
            },
        }
    }
}

struct ActiveRead {
    phase: ReadPhase,
    reply: ReadReply,
}

/// The error for a stream that ended after `pos` bytes of the current header or payload.
fn eof_error(pos: usize) -> P2pError {
    if pos == 0 {
        P2pError::Other("EOF".into())
    } else {
        P2pError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "unexpected EOF",
        ))
    }
}

struct ActiveWrite {
    frame: Vec<u8>,
    pos: usize,
    flushing: bool,
    reply: oneshot::Sender<Result<(), P2pError>>,
}

/// Single-task full-duplex driver owning the underlying substream without `split()`, so read
/// and write progress share one task waker.
struct StreamDriver<S> {
    stream: Option<S>,
    read_rx: mpsc::Receiver<ReadReq>,
    write_rx: mpsc::Receiver<WriteReq>,
    close_rx: mpsc::Receiver<CloseReq>,
    read_rx_closed: bool,
    write_rx_closed: bool,
    active_read: Option<ActiveRead>,
    active_write: Option<ActiveWrite>,
    closing: Option<oneshot::Sender<()>>,
    reset_token: CancellationToken,
    reset_fut: Pin<Box<dyn Future<Output = ()> + Send>>,
    done_tx: watch::Sender<bool>,
}

impl<S: EthStreamIo> StreamDriver<S> {
    fn new(
        stream: S,
        read_rx: mpsc::Receiver<ReadReq>,
        write_rx: mpsc::Receiver<WriteReq>,
        close_rx: mpsc::Receiver<CloseReq>,
        reset_token: CancellationToken,
        done_tx: watch::Sender<bool>,
    ) -> Self {
        let rt = reset_token.clone();
        let reset_fut = Box::pin(async move {
            rt.cancelled().await;
        });
        Self {
            stream: Some(stream),
            read_rx,
            write_rx,
            close_rx,
            read_rx_closed: false,
            write_rx_closed: false,
            active_read: None,
            active_write: None,
            closing: None,
            reset_token,
            reset_fut,
            done_tx,
        }
    }

    fn finish_with_reset(&mut self) {
        if let Some(mut s) = self.stream.take() {
            s.reset_stream();
        }
        if let Some(ar) = self.active_read.take() {
            let _ = ar.reply.send(Err(P2pError::Io(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "stream reset",
            ))));
        }
        if let Some(aw) = self.active_write.take() {
            let _ = aw.reply.send(Err(P2pError::Io(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "stream reset",
            ))));
        }
        if let Some(reply) = self.closing.take() {
            let _ = reply.send(());
        }
        let _ = self.done_tx.send(true);
    }
}

impl<S: EthStreamIo> Future for StreamDriver<S> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();

        if this.reset_token.is_cancelled() || this.reset_fut.as_mut().poll(cx).is_ready() {
            this.finish_with_reset();
            return Poll::Ready(());
        }

        // Check graceful close requests.
        if this.closing.is_none() {
            if let Poll::Ready(Some(req)) = this.close_rx.poll_recv(cx) {
                this.closing = Some(req.reply);
                if let Some(aw) = this.active_write.take() {
                    let _ = aw.reply.send(Err(P2pError::Io(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "stream closed",
                    ))));
                }
            }
        }

        if this.closing.is_some() {
            if let Some(ref mut s) = this.stream {
                match Pin::new(s).poll_shutdown(cx) {
                    Poll::Ready(_) => {
                        this.stream = None;
                        if let Some(reply) = this.closing.take() {
                            let _ = reply.send(());
                        }
                        if let Some(ar) = this.active_read.take() {
                            let _ = ar.reply.send(Err(P2pError::Io(io::Error::new(
                                io::ErrorKind::ConnectionReset,
                                "stream closed",
                            ))));
                        }
                        let _ = this.done_tx.send(true);
                        return Poll::Ready(());
                    }
                    Poll::Pending => return Poll::Pending,
                }
            } else {
                if let Some(reply) = this.closing.take() {
                    let _ = reply.send(());
                }
                let _ = this.done_tx.send(true);
                return Poll::Ready(());
            }
        }

        loop {
            let mut made_progress = false;

            if this.active_write.is_none() && !this.write_rx_closed {
                match this.write_rx.poll_recv(cx) {
                    Poll::Ready(Some(req)) => {
                        this.active_write = Some(ActiveWrite {
                            frame: req.frame,
                            pos: 0,
                            flushing: false,
                            reply: req.reply,
                        });
                        made_progress = true;
                    }
                    Poll::Ready(None) => this.write_rx_closed = true,
                    Poll::Pending => {}
                }
            }

            if this.active_read.is_none() && !this.read_rx_closed {
                match this.read_rx.poll_recv(cx) {
                    Poll::Ready(Some(req)) => {
                        this.active_read = Some(ActiveRead {
                            phase: req.kind.into(),
                            reply: req.reply,
                        });
                        made_progress = true;
                    }
                    Poll::Ready(None) => this.read_rx_closed = true,
                    Poll::Pending => {}
                }
            }

            // Drive active write (write_all + flush) in this task context.
            if let (Some(ref mut s), Some(ref mut aw)) = (&mut this.stream, &mut this.active_write)
            {
                let mut done: Option<Result<(), P2pError>> = None;
                loop {
                    if !aw.flushing {
                        if aw.pos >= aw.frame.len() {
                            aw.flushing = true;
                            continue;
                        }
                        match Pin::new(&mut *s).poll_write(cx, &aw.frame[aw.pos..]) {
                            Poll::Ready(Ok(0)) => {
                                done = Some(Err(P2pError::Io(io::Error::new(
                                    io::ErrorKind::WriteZero,
                                    "failed to write whole buffer",
                                ))));
                                break;
                            }
                            Poll::Ready(Ok(n)) => {
                                aw.pos += n;
                                made_progress = true;
                            }
                            Poll::Ready(Err(e)) => {
                                done = Some(Err(P2pError::Io(e)));
                                break;
                            }
                            Poll::Pending => break,
                        }
                    } else {
                        match Pin::new(&mut *s).poll_flush(cx) {
                            Poll::Ready(Ok(())) => {
                                done = Some(Ok(()));
                                break;
                            }
                            Poll::Ready(Err(e)) => {
                                done = Some(Err(P2pError::Io(e)));
                                break;
                            }
                            Poll::Pending => break,
                        }
                    }
                }
                if let Some(res) = done {
                    let aw = this.active_write.take().expect("active_write");
                    let _ = aw.reply.send(res);
                    made_progress = true;
                }
            }

            // Drive the active read (header, or progressively allocated payload) in the SAME task
            // context.
            if let (Some(ref mut s), Some(ref mut ar)) = (&mut this.stream, &mut this.active_read) {
                let done: Option<Result<ReadData, P2pError>> = loop {
                    let (buf, pos) = match &mut ar.phase {
                        ReadPhase::Header { max_size, buf, pos } => {
                            if *pos == buf.len() {
                                let code = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
                                let size = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
                                break Some(if size > *max_size {
                                    Err(P2pError::other(format!(
                                        "message too large: {size} bytes (max {max_size})"
                                    )))
                                } else {
                                    Ok(ReadData::Header {
                                        code: u64::from(code),
                                        size,
                                    })
                                });
                            }
                            (&mut buf[..], pos)
                        }
                        ReadPhase::Payload { size, buf, pos } => {
                            if *pos == *size {
                                break Some(Ok(ReadData::Payload(std::mem::take(buf))));
                            }
                            if *pos == buf.len() {
                                buf.resize((buf.len() * 2).min(*size), 0);
                            }
                            (&mut buf[..], pos)
                        }
                        ReadPhase::Discard { left, scratch } => {
                            if *left == 0 {
                                break Some(Ok(ReadData::Discarded));
                            }
                            let want = scratch.len().min(*left);
                            match poll_read_slice(&mut *s, cx, &mut scratch[..want]) {
                                Poll::Ready(Ok(0)) => break Some(Err(eof_error(0))),
                                Poll::Ready(Ok(n)) => *left -= n,
                                Poll::Ready(Err(e)) => break Some(Err(P2pError::Io(e))),
                                Poll::Pending => break None,
                            }
                            made_progress = true;
                            continue;
                        }
                    };
                    match poll_read_slice(&mut *s, cx, &mut buf[*pos..]) {
                        Poll::Ready(Ok(0)) => break Some(Err(eof_error(*pos))),
                        Poll::Ready(Ok(n)) => *pos += n,
                        Poll::Ready(Err(e)) => break Some(Err(P2pError::Io(e))),
                        Poll::Pending => break None,
                    }
                    made_progress = true;
                };
                if let Some(res) = done {
                    let ar = this.active_read.take().expect("active_read");
                    let _ = ar.reply.send(res);
                    made_progress = true;
                }
            }

            if this.read_rx_closed
                && this.write_rx_closed
                && this.active_read.is_none()
                && this.active_write.is_none()
            {
                this.stream = None;
                let _ = this.done_tx.send(true);
                return Poll::Ready(());
            }

            if !made_progress {
                return Poll::Pending;
            }
        }
    }
}

/// How [`StreamRw::end_with_disc`] ends the stream after its `Disc` frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamEnd {
    /// Half-close (`stream.Close()`), used to refuse a stream.
    Fin,
    /// Abort both directions (`stream.Reset()`).
    Reset,
}

struct DeadlineState {
    wlimit: Option<Instant>,
    tx: watch::Sender<Option<Instant>>,
}

/// Framed `/znn/eth/1` message stream (`OWNERSHIP.tsv` row 39, `libp2p.StreamRW`).
pub struct StreamRw {
    rmu: AsyncMutex<()>,
    wmu: AsyncMutex<()>,
    read_tx: mpsc::Sender<ReadReq>,
    write_tx: mpsc::Sender<WriteReq>,
    close_tx: mpsc::Sender<CloseReq>,
    done_rx: watch::Receiver<bool>,
    dmu: SyncMutex<DeadlineState>,
    reset_token: CancellationToken,
    meta: StreamMeta,
}

impl StreamRw {
    /// Creates a [`StreamRw`] from any [`EthStreamIo`] substream (a P2P-A [`YamuxStream`] in
    /// production), driven in a single task so read & write share one waker.
    pub fn new<S>(stream: S, meta: StreamMeta) -> Arc<Self>
    where
        S: EthStreamIo,
    {
        let (read_tx, read_rx) = mpsc::channel(4);
        let (write_tx, write_rx) = mpsc::channel(4);
        let (close_tx, close_rx) = mpsc::channel(2);
        let (done_tx, done_rx) = watch::channel(false);
        let (dl_tx, _dl_rx) = watch::channel(None);
        let reset_token = CancellationToken::new();

        let driver = StreamDriver::new(
            stream,
            read_rx,
            write_rx,
            close_rx,
            reset_token.clone(),
            done_tx,
        );
        tokio::spawn(driver);

        Arc::new(Self {
            rmu: AsyncMutex::new(()),
            wmu: AsyncMutex::new(()),
            read_tx,
            write_tx,
            close_tx,
            done_rx,
            dmu: SyncMutex::new(DeadlineState {
                wlimit: None,
                tx: dl_tx,
            }),
            reset_token,
            meta,
        })
    }

    /// Creates a [`StreamRw`] from already-split reader and writer halves.
    pub fn from_parts(reader: BoxReader, writer: BoxWriter, meta: StreamMeta) -> Arc<Self> {
        Self::new(SplitIo { reader, writer }, meta)
    }

    pub fn meta(&self) -> &StreamMeta {
        &self.meta
    }

    /// Reads one message with explicit maximum payload size and read timeout
    /// (`ReadStreamFrame`).
    pub async fn read_msg_limited_timeout(
        &self,
        max_size: u32,
        timeout: Duration,
    ) -> Result<Msg, P2pError> {
        let deadline = Instant::now() + timeout;
        let (code, size) = self.read_frame_header(max_size, deadline).await?;
        let payload = self.read_frame_payload(size, deadline).await?;
        Ok(Msg::from_bytes(code, payload))
    }

    /// Reads the next frame's `(code, payload size)`, refusing a payload over `max_size`
    /// (`readStreamFrameHeader`). Read or discard exactly that payload before the next header.
    pub(crate) async fn read_frame_header(
        &self,
        max_size: u32,
        deadline: Instant,
    ) -> Result<(u64, u32), P2pError> {
        match self.read(ReadKind::Header { max_size }, deadline).await? {
            ReadData::Header { code, size } => Ok((code, size)),
            _ => Err(P2pError::other("unexpected read result")),
        }
    }

    /// Reads the payload announced by [`Self::read_frame_header`] (`readStreamFramePayload`).
    pub(crate) async fn read_frame_payload(
        &self,
        size: u32,
        deadline: Instant,
    ) -> Result<Vec<u8>, P2pError> {
        let kind = ReadKind::Payload {
            size: size as usize,
        };
        match self.read(kind, deadline).await? {
            ReadData::Payload(payload) => Ok(payload),
            _ => Err(P2pError::other("unexpected read result")),
        }
    }

    /// Reads the announced payload through a small scratch buffer and drops it
    /// (`io.CopyN(io.Discard, ..)`).
    pub(crate) async fn discard_frame_payload(
        &self,
        size: u32,
        deadline: Instant,
    ) -> Result<(), P2pError> {
        let kind = ReadKind::Discard {
            size: size as usize,
        };
        self.read(kind, deadline).await.map(|_| ())
    }

    async fn read(&self, kind: ReadKind, deadline: Instant) -> Result<ReadData, P2pError> {
        let _rg = self.rmu.lock().await;
        let eof = || P2pError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"));
        if self.reset_token.is_cancelled() || *self.done_rx.borrow() {
            return Err(eof());
        }
        let (reply, reply_rx) = oneshot::channel();
        if self.read_tx.send(ReadReq { kind, reply }).await.is_err() {
            return Err(eof());
        }
        tokio::select! {
            biased;
            _ = self.reset_token.cancelled() => {
                Err(P2pError::Io(io::Error::new(io::ErrorKind::ConnectionReset, "stream reset")))
            }
            res = tokio::time::timeout_at(deadline.into(), reply_rx) => match res {
                Ok(Ok(inner)) => inner,
                Ok(Err(_)) => Err(eof()),
                Err(_) => Err(P2pError::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "stream read timeout",
                ))),
            }
        }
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

    /// Tells the remote `reason` and ends the stream (`writeStreamDisc` + `Close` / `Reset`).
    ///
    /// Best effort within [`DISC_WRITE_TIMEOUT`]. When another write holds `wmu` the frame is
    /// skipped and the stream is reset, so ending a session never waits for a stalled write.
    pub(crate) async fn end_with_disc(&self, reason: DiscReason, end: StreamEnd) {
        if let Ok(_wg) = self.wmu.try_lock() {
            let deadline = Instant::now() + DISC_WRITE_TIMEOUT;
            self.limit_write_deadline(deadline);
            let disc = Msg::from_bytes(DISC_MSG, encode_disc_reason(reason));
            let sent = self.write_locked(disc).await.is_ok();
            if sent && end == StreamEnd::Fin {
                return self.fin_locked(deadline).await;
            }
        }
        self.reset_and_drop().await;
    }

    /// Half-closes the stream and drops it, resetting it instead once `deadline` passes.
    async fn fin_locked(&self, deadline: Instant) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.close_tx.try_send(CloseReq { reply: reply_tx }).is_ok() {
            let _ = tokio::time::timeout_at(deadline.into(), reply_rx).await;
        }
        self.reset_and_drop().await;
    }

    /// Immediately resets the stream, unblocking any in-flight read/write (`stream.Reset()`)
    /// and causing the driver task to drop the underlying stream immediately.
    pub fn reset(&self) {
        self.reset_token.cancel();
        self.limit_write_deadline(Instant::now());
    }

    /// Closes the connection under the stream (`stream.Conn().Close()`), behind anything already
    /// queued on it.
    pub(crate) fn close_conn(&self) {
        if let Some(conn) = &self.meta.conn {
            conn.yamux().begin_close();
        }
    }

    /// Resets the stream and awaits release of the underlying stream so the wire stream
    /// is guaranteed dropped before returning (matching Go `c.stream.Reset()`).
    pub async fn reset_and_drop(&self) {
        self.reset();
        let mut rx = self.done_rx.clone();
        while !*rx.borrow() {
            if rx.changed().await.is_err() {
                break;
            }
        }
    }
}

impl Drop for StreamRw {
    fn drop(&mut self) {
        self.reset_token.cancel();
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
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            let _wg = self.wmu.lock().await;
            self.write_locked(msg).await
        })
    }
}

impl StreamRw {
    /// Writes one frame. The caller holds `wmu`.
    async fn write_locked(&self, mut msg: Msg) -> Result<(), P2pError> {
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

        if self.reset_token.is_cancelled() || *self.done_rx.borrow() {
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

        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(&(msg.code as u32).to_be_bytes());
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);

        let (reply_tx, mut reply_rx) = oneshot::channel();
        if self
            .write_tx
            .send(WriteReq {
                frame,
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            return Err(P2pError::Io(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "stream closed",
            )));
        }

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
                res = &mut reply_rx => {
                    break match res {
                        Ok(inner) => inner,
                        Err(_) => Err(P2pError::Io(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "stream closed",
                        ))),
                    };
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
    }
}

impl MsgReadWriter for StreamRw {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{RlpDecode, RlpEncode};

    struct MemBufReader {
        data: Arc<SyncMutex<Vec<u8>>>,
        pos: usize,
        max_chunk: usize,
    }

    impl AsyncRead for MemBufReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let g = self.data.lock();
            let rem = g.len() - self.pos;
            if rem == 0 {
                return Poll::Ready(Ok(()));
            }
            let n = rem.min(buf.remaining()).min(self.max_chunk);
            buf.put_slice(&g[self.pos..self.pos + n]);
            drop(g);
            self.pos += n;
            Poll::Ready(Ok(()))
        }
    }

    struct MemBufWriter(Arc<SyncMutex<Vec<u8>>>);

    impl AsyncWrite for MemBufWriter {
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

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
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
        items.rlp_encode(&mut rlp_payload);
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
            assert_eq!(got.read_all().as_slice(), payload.as_slice());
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
        let rw1 = StreamRw::new(c1, StreamMeta::default());
        let rw2 = StreamRw::new(c2, StreamMeta::default());
        let mut enc = Vec::new();
        99u64.rlp_encode(&mut enc);
        let (wres, rres) = tokio::join!(rw1.write_msg(Msg::from_bytes(7, enc)), rw2.read_msg());
        wres.unwrap();
        let mut got = rres.unwrap();
        assert_eq!(got.code, 7);
        assert_eq!(u64::rlp_decode(&mut got.read_all().as_slice()).unwrap(), 99);
    }

    /// Verifies `limit_write_deadline` immediately cuts short an active stalled write holding `wmu`.
    #[tokio::test]
    async fn limit_write_deadline_cuts_short_stalled_write() {
        struct StalledWriter;
        impl AsyncWrite for StalledWriter {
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
            fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }
        struct EmptyReader;
        impl AsyncRead for EmptyReader {
            fn poll_read(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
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

    /// Regression for F1 (lost wake-up when read & write halves ran on separate tasks): verifies
    /// back-to-back burst writes while a concurrent reader is active on the same `StreamRw` never
    /// stall or lose wake-ups.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn burst_write_while_reading_does_not_lose_wakeup() {
        // Small duplex buffer forces repeated Poll::Pending backpressure on both directions.
        let (a, b) = tokio::io::duplex(256);
        let rw_a = StreamRw::new(a, StreamMeta::default());
        let rw_b = StreamRw::new(b, StreamMeta::default());

        const COUNT: usize = 24;
        let payload = vec![0x5au8; 512];

        let ra = Arc::clone(&rw_a);
        let rb = Arc::clone(&rw_b);
        let wa = Arc::clone(&rw_a);
        let wb = Arc::clone(&rw_b);
        let p_a = payload.clone();
        let p_b = payload.clone();

        let fut = async move {
            let t_read_a = tokio::spawn(async move {
                for i in 0..COUNT {
                    let mut msg = ra.read_msg().await.expect("rw_a read_msg");
                    assert_eq!(msg.code, (100 + i) as u64);
                    assert_eq!(msg.read_all().len(), 512);
                }
            });
            let t_read_b = tokio::spawn(async move {
                for i in 0..COUNT {
                    let mut msg = rb.read_msg().await.expect("rw_b read_msg");
                    assert_eq!(msg.code, i as u64);
                    assert_eq!(msg.read_all().len(), 512);
                }
            });
            let t_write_a = tokio::spawn(async move {
                for i in 0..COUNT {
                    wa.write_msg(Msg::from_bytes(i as u64, p_a.clone()))
                        .await
                        .expect("rw_a write_msg");
                }
            });
            let t_write_b = tokio::spawn(async move {
                for i in 0..COUNT {
                    wb.write_msg(Msg::from_bytes((100 + i) as u64, p_b.clone()))
                        .await
                        .expect("rw_b write_msg");
                }
            });

            let (r1, r2, w1, w2) = tokio::join!(t_read_a, t_read_b, t_write_a, t_write_b);
            r1.unwrap();
            r2.unwrap();
            w1.unwrap();
            w2.unwrap();
        };

        tokio::time::timeout(Duration::from_secs(5), fut)
            .await
            .expect("concurrent burst write while reading stalled (lost wake-up)");
    }

    /// `StreamRw::reset` over a real P2P-A Yamux substream aborts it on the wire (`RST`): the
    /// remote reader sees `ConnectionReset`, never a clean EOF (`stream.Reset()` parity).
    #[tokio::test]
    async fn reset_over_yamux_sends_rst_not_fin() {
        use crate::modern::yamux::{YamuxRole, YamuxSession};
        use tokio::io::AsyncReadExt as _;

        let (a, b) = tokio::io::duplex(64 * 1024);
        let (ar, aw) = tokio::io::split(a);
        let (br, bw) = tokio::io::split(b);
        let client = YamuxSession::new(ar, aw, YamuxRole::Client);
        let server = YamuxSession::new(br, bw, YamuxRole::Server);
        let local = client.open_stream().await.unwrap();
        let rw = StreamRw::new(local, StreamMeta::default());
        rw.write_msg(Msg::from_bytes(3, b"x".as_slice()))
            .await
            .unwrap();
        let mut remote = server.accept_stream().await.expect("remote stream");
        let mut frame = [0u8; 9];
        remote.read_exact(&mut frame).await.unwrap();
        rw.reset_and_drop().await;
        let mut buf = [0u8; 8];
        let err = tokio::time::timeout(Duration::from_secs(2), remote.read(&mut buf))
            .await
            .expect("remote read must end")
            .expect_err("a reset must not look like a clean EOF");
        assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
        client.close().await;
        server.close().await;
    }
}
