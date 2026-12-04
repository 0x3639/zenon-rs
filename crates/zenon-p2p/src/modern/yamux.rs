//! Yamux v0 stream multiplexer (`/yamux/1.0.0`) with `256 KiB` initial window and deadlock-free
//! `WindowUpdate` flow control.
//!
//! Wire format (12-byte big-endian header):
//! - `version: u8` (`0`)
//! - `frame_type: u8` (`0=Data`, `1=WindowUpdate`, `2=Ping`, `3=GoAway`)
//! - `flags: u16` (`0x1=SYN`, `0x2=ACK`, `0x4=FIN`, `0x8=RST`)
//! - `stream_id: u32` (`0` for Ping/GoAway; odd for dialer/client; even for listener/server)
//! - `length: u32` (data len / window delta / ping opaque / go-away error code)
//!
//! Deadlock-freedom design:
//! - Independent `reader_task` and `writer_task` over split `(R, W)` halves.
//! - Separate high-priority control queue (`WindowUpdate`, `Ping`, `FIN`, `RST`, `GoAway`) so
//!   incoming `WindowUpdate` grants and `Ping(ACK)` replies NEVER stall behind outbound `Data`.
//! - Peer-keyed stream map uses explicit `std::collections::hash_map::RandomState` (C6).

#![forbid(unsafe_code)]

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::{mpsc, oneshot};
use zenon_common::sync::{lock_rank, Mutex};

/// Multistream protocol ID for Yamux v0 stream multiplexing.
pub const YAMUX_PROTOCOL_ID: &str = "/yamux/1.0.0";

const YAMUX_VERSION: u8 = 0;

const TYPE_DATA: u8 = 0x00;
const TYPE_WINDOW_UPDATE: u8 = 0x01;
const TYPE_PING: u8 = 0x02;
const TYPE_GO_AWAY: u8 = 0x03;

const FLAG_SYN: u16 = 0x0001;
const FLAG_ACK: u16 = 0x0002;
const FLAG_FIN: u16 = 0x0004;
const FLAG_RST: u16 = 0x0008;

/// Standard Yamux initial per-stream receive window (256 KiB).
pub const INITIAL_WINDOW_SIZE: u32 = 256 * 1024;

/// Replenish peer send window once at least 64 KiB has been consumed by application reads.
const WINDOW_UPDATE_THRESHOLD: u32 = 64 * 1024;

/// Maximum Data payload chunk per Yamux frame.
const MAX_DATA_CHUNK: usize = 16 * 1024;

/// Maximum concurrent active streams per Yamux session (256 per `ARCHITECTURE_UPGRADE_PLAN.md`).
const MAX_ACTIVE_STREAMS: usize = 256;

/// Bounded capacity for high-priority control frames (prevents ping-flood OOM).
const CTRL_QUEUE_CAP: usize = 256;

/// Bounded capacity for outbound data frames (prevents unbounded write buffering).
const DATA_QUEUE_CAP: usize = 256;

/// Bounded capacity for unaccepted inbound streams.
const INCOMING_QUEUE_CAP: usize = 256;

/// Role determining Yamux stream ID parity (odd for Client/Dialer, even for Server/Listener).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YamuxRole {
    Client,
    Server,
}

/// Error returned by Yamux session operations.
#[derive(Debug)]
pub enum YamuxError {
    Closed,
    GoAway(u32),
    TooManyStreams,
    Protocol(String),
    Io(io::Error),
}

impl fmt::Display for YamuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("yamux session closed"),
            Self::GoAway(code) => write!(f, "yamux remote sent GoAway({code})"),
            Self::TooManyStreams => f.write_str("yamux max concurrent streams exceeded"),
            Self::Protocol(msg) => write!(f, "yamux protocol error: {msg}"),
            Self::Io(e) => write!(f, "yamux io error: {e}"),
        }
    }
}

impl std::error::Error for YamuxError {}

impl From<io::Error> for YamuxError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

#[derive(Debug)]
struct YamuxFrame {
    frame_type: u8,
    flags: u16,
    stream_id: u32,
    length: u32,
    payload: Vec<u8>,
}

impl YamuxFrame {
    fn encode_header(&self) -> [u8; 12] {
        let mut h = [0u8; 12];
        h[0] = YAMUX_VERSION;
        h[1] = self.frame_type;
        h[2..4].copy_from_slice(&self.flags.to_be_bytes());
        h[4..8].copy_from_slice(&self.stream_id.to_be_bytes());
        h[8..12].copy_from_slice(&self.length.to_be_bytes());
        h
    }
}

struct StreamInner {
    recv_buf: VecDeque<u8>,
    recv_window_remaining: u32,
    recv_consumed: u32,
    remote_fin: bool,
    local_fin: bool,
    reset: bool,
    send_window: u32,
    read_waker: Option<Waker>,
    write_waker: Option<Waker>,
}

impl StreamInner {
    fn new() -> Self {
        Self {
            recv_buf: VecDeque::new(),
            recv_window_remaining: INITIAL_WINDOW_SIZE,
            recv_consumed: 0,
            remote_fin: false,
            local_fin: false,
            reset: false,
            send_window: INITIAL_WINDOW_SIZE,
            read_waker: None,
            write_waker: None,
        }
    }

    fn wake_all(&mut self) {
        if let Some(w) = self.read_waker.take() {
            w.wake();
        }
        if let Some(w) = self.write_waker.take() {
            w.wake();
        }
    }
}

struct SessionShared {
    streams: Mutex<HashMap<u32, Arc<Mutex<StreamInner>>, RandomState>>,
    pings: Mutex<HashMap<u32, oneshot::Sender<()>, RandomState>>,
    data_waiters: Mutex<Vec<Waker>>,
    ctrl_tx: mpsc::Sender<YamuxFrame>,
    data_tx: mpsc::Sender<YamuxFrame>,
    closed: AtomicBool,
    go_away_received: AtomicBool,
    next_stream_id: AtomicU32,
}

impl SessionShared {
    /// Non-blocking bounded enqueue onto the control queue. Returns `false` if full or closed
    /// (allowing `run_reader` to terminate ping-flood peers instead of buffering unboundedly).
    fn send_ctrl(&self, frame: YamuxFrame) -> bool {
        self.ctrl_tx.try_send(frame).is_ok()
    }

    fn try_send_data(
        &self,
        frame: YamuxFrame,
    ) -> Result<(), mpsc::error::TrySendError<YamuxFrame>> {
        self.data_tx.try_send(frame)
    }

    fn wake_data_waiters(&self) {
        let waiters: Vec<Waker> = std::mem::take(&mut *self.data_waiters.lock());
        for w in waiters {
            w.wake();
        }
    }

    fn mark_all_closed(&self) {
        self.closed.store(true, Ordering::Release);
        let stream_arcs: Vec<Arc<Mutex<StreamInner>>> = {
            let mut guard = self.streams.lock();
            guard.drain().map(|(_, v)| v).collect()
        };
        for s in stream_arcs {
            let mut inner = s.lock();
            inner.reset = true;
            inner.remote_fin = true;
            inner.wake_all();
        }
        self.pings.lock().clear();
        self.wake_data_waiters();
    }

    fn is_closed_inner(inner: &StreamInner) -> bool {
        inner.reset || (inner.local_fin && inner.remote_fin)
    }
}

/// Handle to an active Yamux v0 multiplexed session.
pub struct YamuxSession {
    shared: Arc<SessionShared>,
    incoming_rx: tokio::sync::Mutex<mpsc::Receiver<YamuxStream>>,
    reader_task: tokio::task::JoinHandle<()>,
    writer_task: tokio::task::JoinHandle<()>,
}

impl YamuxSession {
    /// Starts a Yamux v0 session over independent `(reader, writer)` halves.
    pub fn new<R, W>(reader: R, writer: W, role: YamuxRole) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (ctrl_tx, ctrl_rx) = mpsc::channel(CTRL_QUEUE_CAP);
        let (data_tx, data_rx) = mpsc::channel(DATA_QUEUE_CAP);
        let (incoming_tx, incoming_rx) = mpsc::channel(INCOMING_QUEUE_CAP);

        let first_id = match role {
            YamuxRole::Client => 1,
            YamuxRole::Server => 2,
        };

        let shared = Arc::new(SessionShared {
            streams: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L5),
            pings: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L5),
            data_waiters: Mutex::with_rank(Vec::new(), lock_rank::L6),
            ctrl_tx,
            data_tx,
            closed: AtomicBool::new(false),
            go_away_received: AtomicBool::new(false),
            next_stream_id: AtomicU32::new(first_id),
        });

        let writer_shared = Arc::clone(&shared);
        let writer_task = tokio::spawn(async move {
            run_writer(writer, ctrl_rx, data_rx, Arc::clone(&writer_shared)).await;
            writer_shared.mark_all_closed();
        });

        let reader_shared = Arc::clone(&shared);
        let reader_task = tokio::spawn(async move {
            run_reader(reader, reader_shared.clone(), incoming_tx, role).await;
            reader_shared.mark_all_closed();
        });

        Self {
            shared,
            incoming_rx: tokio::sync::Mutex::new(incoming_rx),
            reader_task,
            writer_task,
        }
    }

    /// Opens a new outbound Yamux stream, reserving bounded queue capacity BEFORE allocating a
    /// stream ID or inserting into `streams` so cancelling this future while parked NEVER leaks a
    /// stream-table slot and SYN is never dropped or misreported as `Closed` when `data_tx` is full.
    pub async fn open_stream(&self) -> Result<YamuxStream, YamuxError> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(YamuxError::Closed);
        }
        if self.shared.go_away_received.load(Ordering::Acquire) {
            return Err(YamuxError::GoAway(0));
        }

        // Reserve queue capacity BEFORE mutating `streams` (100% cancel-safe, zero slot leaks).
        let permit = self
            .shared
            .data_tx
            .reserve()
            .await
            .map_err(|_| YamuxError::Closed)?;

        if self.shared.closed.load(Ordering::Acquire) {
            return Err(YamuxError::Closed);
        }
        if self.shared.go_away_received.load(Ordering::Acquire) {
            return Err(YamuxError::GoAway(0));
        }

        let inner = Arc::new(Mutex::with_rank(StreamInner::new(), lock_rank::L6));
        let mut streams = self.shared.streams.lock();
        if streams.len() >= MAX_ACTIVE_STREAMS {
            return Err(YamuxError::TooManyStreams);
        }
        let id = self.shared.next_stream_id.fetch_add(2, Ordering::Relaxed);
        streams.insert(id, Arc::clone(&inner));
        drop(streams);

        permit.send(YamuxFrame {
            frame_type: TYPE_WINDOW_UPDATE,
            flags: FLAG_SYN,
            stream_id: id,
            length: 0,
            payload: Vec::new(),
        });

        Ok(YamuxStream {
            stream_id: id,
            shared: Arc::clone(&self.shared),
            inner,
        })
    }

    /// Accepts the next inbound peer-opened Yamux stream, returning `None` when the session closes.
    pub async fn accept_stream(&self) -> Option<YamuxStream> {
        self.incoming_rx.lock().await.recv().await
    }

    /// Sends a Yamux `Ping(SYN, opaque)` and waits for the matching `Ping(ACK, opaque)`.
    pub async fn ping(&self, opaque: u32) -> Result<Duration, YamuxError> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(YamuxError::Closed);
        }
        let (tx, rx) = oneshot::channel();
        self.shared.pings.lock().insert(opaque, tx);
        let started = Instant::now();
        if !self.shared.send_ctrl(YamuxFrame {
            frame_type: TYPE_PING,
            flags: FLAG_SYN,
            stream_id: 0,
            length: opaque,
            payload: Vec::new(),
        }) {
            self.shared.pings.lock().remove(&opaque);
            return Err(YamuxError::Closed);
        }
        rx.await.map_err(|_| YamuxError::Closed)?;
        Ok(started.elapsed())
    }

    /// Sends `GoAway(0)`, allows a brief flush window so `GoAway` reaches the wire, then
    /// terminates the session background tasks.
    pub async fn close(&self) {
        if !self.shared.closed.swap(true, Ordering::AcqRel) {
            let _ = self
                .shared
                .ctrl_tx
                .send_timeout(
                    YamuxFrame {
                        frame_type: TYPE_GO_AWAY,
                        flags: 0,
                        stream_id: 0,
                        length: 0,
                        payload: Vec::new(),
                    },
                    Duration::from_millis(25),
                )
                .await;
            // Give writer_task a brief slice to flush GoAway before aborting.
            let deadline = Instant::now() + Duration::from_millis(50);
            while !self.writer_task.is_finished() && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
        self.shared.mark_all_closed();
        self.reader_task.abort();
        self.writer_task.abort();
    }
}

impl Drop for YamuxSession {
    fn drop(&mut self) {
        self.shared.mark_all_closed();
        self.reader_task.abort();
        self.writer_task.abort();
    }
}

async fn run_writer<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut ctrl_rx: mpsc::Receiver<YamuxFrame>,
    mut data_rx: mpsc::Receiver<YamuxFrame>,
    shared: Arc<SessionShared>,
) {
    loop {
        // Biased select: always prioritize control frames (`WindowUpdate`, `Ping`, `RST`, `FIN`,
        // `GoAway`) so receive-window grants are NEVER starved behind outbound bulk data.
        let (frame, from_data) = tokio::select! {
            biased;
            ctrl = ctrl_rx.recv() => match ctrl {
                Some(f) => (f, false),
                None => break,
            },
            data = data_rx.recv() => match data {
                Some(f) => (f, true),
                None => break,
            },
        };
        if from_data {
            shared.wake_data_waiters();
        }
        let is_go_away = frame.frame_type == TYPE_GO_AWAY;

        let hdr = frame.encode_header();
        if writer.write_all(&hdr).await.is_err() {
            break;
        }
        if !frame.payload.is_empty() && writer.write_all(&frame.payload).await.is_err() {
            break;
        }
        // Flush immediately on GoAway or when no further queued frames are waiting.
        if (is_go_away || (ctrl_rx.is_empty() && data_rx.is_empty()))
            && writer.flush().await.is_err()
        {
            break;
        }
        if is_go_away {
            break;
        }
    }
    let _ = writer.shutdown().await;
}

async fn run_reader<R: AsyncRead + Unpin>(
    mut reader: R,
    shared: Arc<SessionShared>,
    incoming_tx: mpsc::Sender<YamuxStream>,
    role: YamuxRole,
) {
    let mut hdr = [0u8; 12];
    loop {
        if reader.read_exact(&mut hdr).await.is_err() {
            break;
        }
        let version = hdr[0];
        if version != YAMUX_VERSION {
            let _ = shared.send_ctrl(YamuxFrame {
                frame_type: TYPE_GO_AWAY,
                flags: 0,
                stream_id: 0,
                length: 1,
                payload: Vec::new(),
            });
            break;
        }
        let frame_type = hdr[1];
        let flags = u16::from_be_bytes([hdr[2], hdr[3]]);
        let stream_id = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let length = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);

        match frame_type {
            TYPE_PING => {
                if flags & FLAG_SYN != 0 {
                    // Bounded control queue: if remote floods pings without draining ACKs,
                    // close the session immediately instead of buffering unboundedly.
                    if !shared.send_ctrl(YamuxFrame {
                        frame_type: TYPE_PING,
                        flags: FLAG_ACK,
                        stream_id: 0,
                        length,
                        payload: Vec::new(),
                    }) {
                        break;
                    }
                } else if flags & FLAG_ACK != 0 {
                    if let Some(tx) = shared.pings.lock().remove(&length) {
                        let _ = tx.send(());
                    }
                }
            }
            TYPE_GO_AWAY => {
                shared.go_away_received.store(true, Ordering::Release);
                if length != 0 {
                    break;
                }
            }
            TYPE_DATA | TYPE_WINDOW_UPDATE => {
                let mut payload = Vec::new();
                if frame_type == TYPE_DATA && length > 0 {
                    if length > INITIAL_WINDOW_SIZE * 4 {
                        // Remote violated any sane window bound.
                        let _ = shared.send_ctrl(YamuxFrame {
                            frame_type: TYPE_GO_AWAY,
                            flags: 0,
                            stream_id: 0,
                            length: 1,
                            payload: Vec::new(),
                        });
                        break;
                    }
                    payload.resize(length as usize, 0);
                    if reader.read_exact(&mut payload).await.is_err() {
                        break;
                    }
                }

                // Handle inbound SYN (new peer-initiated stream).
                if flags & FLAG_SYN != 0 {
                    let valid_remote_parity = match role {
                        YamuxRole::Client => stream_id != 0 && stream_id % 2 == 0,
                        YamuxRole::Server => stream_id % 2 == 1,
                    };
                    if !valid_remote_parity {
                        let _ = shared.send_ctrl(YamuxFrame {
                            frame_type: TYPE_GO_AWAY,
                            flags: 0,
                            stream_id: 0,
                            length: 1,
                            payload: Vec::new(),
                        });
                        break;
                    }

                    let maybe_new = {
                        let mut streams = shared.streams.lock();
                        if streams.contains_key(&stream_id) {
                            None
                        } else if streams.len() >= MAX_ACTIVE_STREAMS {
                            if !shared.send_ctrl(YamuxFrame {
                                frame_type: TYPE_WINDOW_UPDATE,
                                flags: FLAG_RST,
                                stream_id,
                                length: 0,
                                payload: Vec::new(),
                            }) {
                                break;
                            }
                            continue;
                        } else {
                            let inner =
                                Arc::new(Mutex::with_rank(StreamInner::new(), lock_rank::L6));
                            streams.insert(stream_id, Arc::clone(&inner));
                            Some(inner)
                        }
                    };

                    if let Some(inner) = maybe_new {
                        if incoming_tx
                            .try_send(YamuxStream {
                                stream_id,
                                shared: Arc::clone(&shared),
                                inner,
                            })
                            .is_err()
                        {
                            shared.streams.lock().remove(&stream_id);
                            if !shared.send_ctrl(YamuxFrame {
                                frame_type: TYPE_WINDOW_UPDATE,
                                flags: FLAG_RST,
                                stream_id,
                                length: 0,
                                payload: Vec::new(),
                            }) {
                                break;
                            }
                            continue;
                        }
                        // Acknowledge inbound stream immediately.
                        if !shared.send_ctrl(YamuxFrame {
                            frame_type: TYPE_WINDOW_UPDATE,
                            flags: FLAG_ACK,
                            stream_id,
                            length: 0,
                            payload: Vec::new(),
                        }) {
                            break;
                        }
                    }
                }

                let stream_opt = shared.streams.lock().get(&stream_id).cloned();
                let Some(stream_arc) = stream_opt else {
                    // Unknown/already-closed stream: ignore FIN/RST/ACK, else send RST.
                    if flags & (FLAG_FIN | FLAG_RST | FLAG_ACK) == 0
                        && frame_type == TYPE_DATA
                        && !shared.send_ctrl(YamuxFrame {
                            frame_type: TYPE_WINDOW_UPDATE,
                            flags: FLAG_RST,
                            stream_id,
                            length: 0,
                            payload: Vec::new(),
                        })
                    {
                        break;
                    }
                    continue;
                };

                let mut should_cleanup = false;
                let mut send_rst = false;
                {
                    let mut inner = stream_arc.lock();
                    if frame_type == TYPE_WINDOW_UPDATE && length > 0 {
                        inner.send_window = inner.send_window.saturating_add(length);
                        if let Some(w) = inner.write_waker.take() {
                            w.wake();
                        }
                    } else if frame_type == TYPE_DATA && !payload.is_empty() {
                        if length > inner.recv_window_remaining {
                            inner.reset = true;
                            inner.wake_all();
                            send_rst = true;
                            should_cleanup = true;
                        } else {
                            inner.recv_window_remaining -= length;
                            inner.recv_buf.extend(payload);
                            if let Some(w) = inner.read_waker.take() {
                                w.wake();
                            }
                        }
                    }

                    if flags & FLAG_FIN != 0 {
                        inner.remote_fin = true;
                        if let Some(w) = inner.read_waker.take() {
                            w.wake();
                        }
                        if inner.local_fin {
                            should_cleanup = true;
                        }
                    }
                    if flags & FLAG_RST != 0 {
                        inner.reset = true;
                        inner.remote_fin = true;
                        inner.wake_all();
                        should_cleanup = true;
                    }
                }

                if send_rst
                    && !shared.send_ctrl(YamuxFrame {
                        frame_type: TYPE_WINDOW_UPDATE,
                        flags: FLAG_RST,
                        stream_id,
                        length: 0,
                        payload: Vec::new(),
                    })
                {
                    break;
                }
                if should_cleanup {
                    shared.streams.lock().remove(&stream_id);
                }
            }
            _ => {
                let _ = shared.send_ctrl(YamuxFrame {
                    frame_type: TYPE_GO_AWAY,
                    flags: 0,
                    stream_id: 0,
                    length: 1,
                    payload: Vec::new(),
                });
                break;
            }
        }
    }
}

/// Bidirectional Yamux v0 substream implementing `tokio::io::AsyncRead` and `AsyncWrite`.
pub struct YamuxStream {
    stream_id: u32,
    shared: Arc<SessionShared>,
    inner: Arc<Mutex<StreamInner>>,
}

impl YamuxStream {
    /// Returns the Yamux stream ID (odd for dialer-opened, even for listener-opened).
    #[inline]
    #[must_use]
    pub fn id(&self) -> u32 {
        self.stream_id
    }

    /// Immediately resets this substream (`RST`).
    pub fn reset(&self) {
        let should_remove = {
            let mut inner = self.inner.lock();
            if !inner.reset {
                inner.reset = true;
                inner.wake_all();
                let _ = self.shared.send_ctrl(YamuxFrame {
                    frame_type: TYPE_WINDOW_UPDATE,
                    flags: FLAG_RST,
                    stream_id: self.stream_id,
                    length: 0,
                    payload: Vec::new(),
                });
                SessionShared::is_closed_inner(&inner)
            } else {
                false
            }
        };
        if should_remove {
            self.shared.streams.lock().remove(&self.stream_id);
        }
    }
}

impl Drop for YamuxStream {
    fn drop(&mut self) {
        let (fin_to_send, should_remove) = {
            let mut inner = self.inner.lock();
            let fin = if !inner.local_fin
                && !inner.reset
                && !self.shared.closed.load(Ordering::Acquire)
            {
                inner.local_fin = true;
                Some(YamuxFrame {
                    frame_type: TYPE_DATA,
                    flags: FLAG_FIN,
                    stream_id: self.stream_id,
                    length: 0,
                    payload: Vec::new(),
                })
            } else {
                None
            };
            (fin, SessionShared::is_closed_inner(&inner))
        };
        if let Some(frame) = fin_to_send {
            if let Err(mpsc::error::TrySendError::Full(frame)) = self.shared.try_send_data(frame) {
                // Bounded data queue is temporarily full: hand FIN to a tiny async task
                // (bounded by MAX_ACTIVE_STREAMS = 256) so FIN is strictly delivered after all
                // previously queued Data frames instead of being silently dropped.
                let tx = self.shared.data_tx.clone();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let _ = tx.send(frame).await;
                    });
                }
            }
        }
        if should_remove {
            self.shared.streams.lock().remove(&self.stream_id);
        }
    }
}

impl AsyncRead for YamuxStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let mut window_grant = 0u32;

        let poll_res = {
            let mut inner = this.inner.lock();
            if !inner.recv_buf.is_empty() {
                let to_copy = buf.remaining().min(inner.recv_buf.len());
                for _ in 0..to_copy {
                    if let Some(b) = inner.recv_buf.pop_front() {
                        buf.put_slice(&[b]);
                    }
                }
                inner.recv_consumed = inner.recv_consumed.saturating_add(to_copy as u32);
                if inner.recv_consumed >= WINDOW_UPDATE_THRESHOLD
                    && !inner.remote_fin
                    && !inner.reset
                {
                    window_grant = inner.recv_consumed;
                    inner.recv_consumed = 0;
                    inner.recv_window_remaining =
                        inner.recv_window_remaining.saturating_add(window_grant);
                }
                Poll::Ready(Ok(()))
            } else if inner.reset {
                Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "yamux stream reset",
                )))
            } else if inner.remote_fin || this.shared.closed.load(Ordering::Acquire) {
                Poll::Ready(Ok(()))
            } else {
                // Flush any pending consumed window if the remote is potentially blocked.
                if inner.recv_consumed > 0 && inner.recv_window_remaining < WINDOW_UPDATE_THRESHOLD
                {
                    window_grant = inner.recv_consumed;
                    inner.recv_consumed = 0;
                    inner.recv_window_remaining =
                        inner.recv_window_remaining.saturating_add(window_grant);
                }
                inner.read_waker = Some(cx.waker().clone());
                Poll::Pending
            }
        };

        if window_grant > 0 {
            let _ = this.shared.send_ctrl(YamuxFrame {
                frame_type: TYPE_WINDOW_UPDATE,
                flags: 0,
                stream_id: this.stream_id,
                length: window_grant,
                payload: Vec::new(),
            });
        }
        poll_res
    }
}

impl AsyncWrite for YamuxStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        let (send_len, chunk) = {
            let mut inner = this.inner.lock();
            if inner.reset || this.shared.closed.load(Ordering::Acquire) {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "yamux stream reset or session closed",
                )));
            }
            if inner.local_fin {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "yamux stream write half closed",
                )));
            }
            if inner.send_window == 0 {
                inner.write_waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let send_len = buf
                .len()
                .min(inner.send_window as usize)
                .min(MAX_DATA_CHUNK);
            inner.send_window -= send_len as u32;
            (send_len, buf[..send_len].to_vec())
        };

        let frame = YamuxFrame {
            frame_type: TYPE_DATA,
            flags: 0,
            stream_id: this.stream_id,
            length: send_len as u32,
            payload: chunk,
        };
        match this.shared.try_send_data(frame) {
            Ok(()) => Poll::Ready(Ok(send_len)),
            Err(mpsc::error::TrySendError::Full(frame)) => {
                // Register waker BEFORE retrying `try_send_data` so a concurrent writer drain
                // can never race between Full and push() and lose a wake-up.
                this.shared.data_waiters.lock().push(cx.waker().clone());
                match this.shared.try_send_data(frame) {
                    Ok(()) => Poll::Ready(Ok(send_len)),
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        this.inner.lock().send_window += send_len as u32;
                        Poll::Pending
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "yamux writer closed",
                    ))),
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "yamux writer closed",
            ))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let should_send = {
            let inner = this.inner.lock();
            !inner.local_fin && !inner.reset
        };
        if should_send {
            let fin = YamuxFrame {
                frame_type: TYPE_DATA,
                flags: FLAG_FIN,
                stream_id: this.stream_id,
                length: 0,
                payload: Vec::new(),
            };
            match this.shared.try_send_data(fin) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(fin)) => {
                    this.shared.data_waiters.lock().push(cx.waker().clone());
                    match this.shared.try_send_data(fin) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => return Poll::Pending,
                        Err(mpsc::error::TrySendError::Closed(_)) => return Poll::Ready(Ok(())),
                    }
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    return Poll::Ready(Ok(()));
                }
            }
        }
        let should_remove = {
            let mut inner = this.inner.lock();
            inner.local_fin = true;
            SessionShared::is_closed_inner(&inner)
        };
        if should_remove {
            this.shared.streams.lock().remove(&this.stream_id);
        }
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn yamux_transfers_over_256kib_both_directions_without_deadlock() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (a, b) = tokio::io::duplex(64 * 1024);
            let (ar, aw) = tokio::io::split(a);
            let (br, bw) = tokio::io::split(b);

            let client = YamuxSession::new(ar, aw, YamuxRole::Client);
            let server = YamuxSession::new(br, bw, YamuxRole::Server);

            // Ping check.
            let rtt = client.ping(0x1234_5678).await.unwrap();
            assert!(rtt < Duration::from_secs(5));

            // 1 MiB > 4x INITIAL_WINDOW_SIZE (256 KiB) proves WindowUpdate flow control works.
            let payload: Vec<u8> = (0..(1024 * 1024)).map(|i| (i * 13 + 5) as u8).collect();
            let expected = payload.clone();

            let mut c_stream = client.open_stream().await.unwrap();
            assert_eq!(c_stream.id() % 2, 1);

            let srv_task = tokio::spawn(async move {
                let mut s_stream = server.accept_stream().await.expect("accept stream");
                assert_eq!(s_stream.id(), 1);
                let mut got = Vec::new();
                s_stream.read_to_end(&mut got).await.unwrap();
                // Echo back the full 1 MiB to prove reverse WindowUpdate flow control too!
                s_stream.write_all(&got).await.unwrap();
                s_stream.shutdown().await.unwrap();
                (got, server)
            });

            let write_half = tokio::spawn(async move {
                c_stream.write_all(&payload).await.unwrap();
                c_stream.shutdown().await.unwrap();
                let mut echoed = Vec::new();
                c_stream.read_to_end(&mut echoed).await.unwrap();
                echoed
            });

            let (echoed, srv_res) = tokio::join!(write_half, srv_task);
            let (srv_got, server) = srv_res.unwrap();
            assert_eq!(srv_got, expected);
            assert_eq!(echoed.unwrap(), expected);

            client.close().await;
            server.close().await;
        })
        .await
        .expect("yamux 1 MiB transfer timed out (WindowUpdate regression!)");
    }

    #[tokio::test]
    async fn yamux_enforces_receive_window_inbound_cap_and_ping_flood_bounds() {
        // 1. Receive-window overflow MUST reset the violating stream (RST) and fail reads.
        {
            let (mut raw_cli, srv_io) = tokio::io::duplex(512 * 1024);
            let (sr, sw) = tokio::io::split(srv_io);
            let server = YamuxSession::new(sr, sw, YamuxRole::Server);

            // Open stream 1 with SYN, then send INITIAL_WINDOW_SIZE + 1 bytes without reading WindowUpdate.
            let syn = YamuxFrame {
                frame_type: TYPE_WINDOW_UPDATE,
                flags: FLAG_SYN,
                stream_id: 1,
                length: 0,
                payload: Vec::new(),
            };
            raw_cli.write_all(&syn.encode_header()).await.unwrap();
            let mut s_stream = tokio::time::timeout(Duration::from_secs(2), server.accept_stream())
                .await
                .unwrap()
                .expect("stream 1 accepted");

            let over = YamuxFrame {
                frame_type: TYPE_DATA,
                flags: 0,
                stream_id: 1,
                length: INITIAL_WINDOW_SIZE + 1,
                payload: vec![0xaa; (INITIAL_WINDOW_SIZE + 1) as usize],
            };
            raw_cli.write_all(&over.encode_header()).await.unwrap();
            raw_cli.write_all(&over.payload).await.unwrap();
            raw_cli.flush().await.unwrap();

            // Server stream MUST report ConnectionReset (not accept overflow data).
            let mut buf = [0u8; 16];
            let err = tokio::time::timeout(Duration::from_secs(2), s_stream.read(&mut buf))
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
            server.close().await;
        }

        // 2. Inbound stream cap (MAX_ACTIVE_STREAMS = 256): 257th inbound SYN MUST receive RST.
        {
            let (mut raw_cli, srv_io) = tokio::io::duplex(512 * 1024);
            let (sr, sw) = tokio::io::split(srv_io);
            let server = YamuxSession::new(sr, sw, YamuxRole::Server);

            let mut held = Vec::with_capacity(MAX_ACTIVE_STREAMS);
            for i in 0..MAX_ACTIVE_STREAMS {
                let sid = (i as u32) * 2 + 1;
                let syn = YamuxFrame {
                    frame_type: TYPE_WINDOW_UPDATE,
                    flags: FLAG_SYN,
                    stream_id: sid,
                    length: 0,
                    payload: Vec::new(),
                };
                raw_cli.write_all(&syn.encode_header()).await.unwrap();
                let mut ack_hdr = [0u8; 12];
                raw_cli.read_exact(&mut ack_hdr).await.unwrap();
                assert_eq!(u16::from_be_bytes([ack_hdr[2], ack_hdr[3]]), FLAG_ACK);
                held.push(server.accept_stream().await.unwrap());
            }

            // 257th stream exceeds cap -> MUST receive RST, NOT ACK.
            let extra_sid = (MAX_ACTIVE_STREAMS as u32) * 2 + 1;
            let extra_syn = YamuxFrame {
                frame_type: TYPE_WINDOW_UPDATE,
                flags: FLAG_SYN,
                stream_id: extra_sid,
                length: 0,
                payload: Vec::new(),
            };
            raw_cli.write_all(&extra_syn.encode_header()).await.unwrap();
            let mut rst_hdr = [0u8; 12];
            raw_cli.read_exact(&mut rst_hdr).await.unwrap();
            assert_eq!(
                u32::from_be_bytes([rst_hdr[4], rst_hdr[5], rst_hdr[6], rst_hdr[7]]),
                extra_sid
            );
            assert_eq!(u16::from_be_bytes([rst_hdr[2], rst_hdr[3]]), FLAG_RST);
            drop(held);
            server.close().await;
        }

        // 3. Ping flood from a peer that never reads MUST terminate boundedly (zero OOM).
        {
            let (mut raw_cli, srv_io) = tokio::io::duplex(4096);
            let (sr, sw) = tokio::io::split(srv_io);
            let server = YamuxSession::new(sr, sw, YamuxRole::Server);

            let ping_flood = async {
                for i in 0u32..4096 {
                    let ping = YamuxFrame {
                        frame_type: TYPE_PING,
                        flags: FLAG_SYN,
                        stream_id: 0,
                        length: i,
                        payload: Vec::new(),
                    };
                    if raw_cli.write_all(&ping.encode_header()).await.is_err() {
                        break;
                    }
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(2), ping_flood).await;
            // Session must close cleanly once bounded control queue fills.
            assert!(
                tokio::time::timeout(Duration::from_secs(2), server.accept_stream())
                    .await
                    .unwrap()
                    .is_none()
            );
            server.close().await;
        }
    }

    /// Regression for Iter-2/Iter-3 Yamux bounded-queue findings: uses a stalled raw remote end
    /// so `data_tx.capacity()` is deterministically pinned at `0`, then verifies under true queue
    /// saturation:
    /// 1. 300 cancelled `open_stream()` futures leak `0` stream-table slots (`reserve().await` before insert).
    /// 2. A live `open_stream().await` waits for capacity and delivers `SYN` + payload + `FIN`.
    /// 3. `Drop` on a stream while `data_tx` is full delivers its `FIN` after drain.
    /// 4. `shutdown()` on a stream while `data_tx` is full parks and delivers its `FIN` after drain.
    /// 5. All `300 x 64B` writes on the filling stream arrive verbatim with zero dropped data.
    #[tokio::test]
    async fn yamux_bounded_queue_backpressure_preserves_syn_data_and_fin() {
        tokio::time::timeout(Duration::from_secs(10), async {
            // Raw remote end does NOT read until we explicitly drain, keeping `data_tx` at 0 free slots.
            let (cli_io, mut raw_srv) = tokio::io::duplex(256);
            let (cr, cw) = tokio::io::split(cli_io);
            let client = Arc::new(YamuxSession::new(cr, cw, YamuxRole::Client));

            let mut s_fill = client.open_stream().await.expect("open s_fill");
            let s_drop = client.open_stream().await.expect("open s_drop");
            let mut s_shut = client.open_stream().await.expect("open s_shut");
            let id_fill = s_fill.id();
            let id_drop = s_drop.id();
            let id_shut = s_shut.id();

            const CHUNKS: usize = 300;
            const CHUNK_LEN: usize = 64;
            let expected_fill: Vec<u8> = (0..(CHUNKS * CHUNK_LEN))
                .map(|i| ((i * 29 + 7) & 0xff) as u8)
                .collect();
            let expected_syn_data = b"syn-under-saturation-ok".to_vec();

            // Saturate duplex buffer + all 256 slots of `data_tx` (19.2 KiB << 256 KiB window).
            let exp_fill_w = expected_fill.clone();
            let fill_writer = tokio::spawn(async move {
                for chunk in exp_fill_w.chunks(CHUNK_LEN) {
                    s_fill.write_all(chunk).await.expect("write s_fill chunk");
                }
                s_fill.shutdown().await.expect("shutdown s_fill");
            });

            // Wait deterministically until `data_tx` has 0 free slots!
            tokio::time::timeout(Duration::from_secs(2), async {
                while client.shared.data_tx.capacity() > 0 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .expect("data_tx did not saturate");
            assert_eq!(client.shared.data_tx.capacity(), 0);

            // 1. Cancel 300 `open_stream()` futures under saturation: must leak 0 stream slots!
            for _ in 0..300 {
                let res =
                    tokio::time::timeout(Duration::from_millis(1), client.open_stream()).await;
                assert!(
                    res.is_err(),
                    "open_stream under full queue must park rather than returning immediately"
                );
            }
            assert_eq!(
                client.shared.streams.lock().len(),
                3,
                "cancelled open_stream() futures must leak 0 stream-table entries"
            );

            // 2. Live `open_stream().await` under full queue -> parks until drain, then sends SYN.
            let cli_syn = Arc::clone(&client);
            let exp_syn_w = expected_syn_data.clone();
            let syn_writer = tokio::spawn(async move {
                let mut s = cli_syn
                    .open_stream()
                    .await
                    .expect("open_stream must wait for capacity instead of failing Closed");
                let sid = s.id();
                s.write_all(&exp_syn_w).await.expect("write s_syn");
                s.shutdown().await.expect("shutdown s_syn");
                sid
            });

            // 3. Drop `s_drop` while `data_tx.capacity() == 0` -> spawns async FIN delivery!
            assert_eq!(client.shared.data_tx.capacity(), 0);
            drop(s_drop);

            // 4. `shutdown()` `s_shut` while `data_tx.capacity() == 0` -> parks on `data_waiters`!
            // Keep `s_shut` alive until AFTER `reader_task` observes all 4 FINs so Drop cannot
            // mask a missed `poll_shutdown` FIN.
            let shut_writer = tokio::spawn(async move {
                s_shut
                    .shutdown()
                    .await
                    .expect("shutdown s_shut under saturation");
                s_shut
            });

            // Let parked tasks register before draining raw_srv.
            tokio::time::sleep(Duration::from_millis(15)).await;

            // Drain raw Yamux wire frames and track SYN / Data / FIN per stream ID.
            let reader_task = tokio::spawn(async move {
                let mut syns: HashMap<u32, bool, RandomState> =
                    HashMap::with_hasher(RandomState::new());
                let mut fins: HashMap<u32, bool, RandomState> =
                    HashMap::with_hasher(RandomState::new());
                let mut data: HashMap<u32, Vec<u8>, RandomState> =
                    HashMap::with_hasher(RandomState::new());

                loop {
                    let mut hdr = [0u8; 12];
                    if raw_srv.read_exact(&mut hdr).await.is_err() {
                        break;
                    }
                    let frame_type = hdr[1];
                    let flags = u16::from_be_bytes([hdr[2], hdr[3]]);
                    let sid = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
                    let len = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
                    if frame_type == TYPE_DATA && len > 0 {
                        let mut payload = vec![0u8; len as usize];
                        raw_srv.read_exact(&mut payload).await.expect("read data");
                        data.entry(sid).or_default().extend_from_slice(&payload);
                    }
                    if flags & FLAG_SYN != 0 {
                        syns.insert(sid, true);
                    }
                    if flags & FLAG_FIN != 0 {
                        fins.insert(sid, true);
                    }
                    if fins.len() == 4 {
                        break;
                    }
                }
                (raw_srv, syns, fins, data)
            });

            let (r_fill, r_syn, r_shut, r_read) =
                tokio::join!(fill_writer, syn_writer, shut_writer, reader_task);
            r_fill.unwrap();
            let id_syn = r_syn.unwrap();
            let _s_shut_keepalive = r_shut.unwrap();
            let (_raw_srv_keepalive, syns, fins, data) = r_read.unwrap();

            for sid in [id_fill, id_drop, id_shut, id_syn] {
                assert!(
                    syns.get(&sid).copied().unwrap_or(false),
                    "missing SYN for stream {sid}"
                );
                assert!(
                    fins.get(&sid).copied().unwrap_or(false),
                    "missing FIN for stream {sid}"
                );
            }
            assert_eq!(
                data.get(&id_fill).map(Vec::as_slice),
                Some(expected_fill.as_slice())
            );
            assert_eq!(
                data.get(&id_syn).map(Vec::as_slice),
                Some(expected_syn_data.as_slice())
            );

            // Verify session still accepts fresh streams cleanly (no TooManyStreams leak!).
            let s_after = client
                .open_stream()
                .await
                .expect("open_stream after drain must succeed with 0 leaked slots");
            drop(s_after);

            client.close().await;
        })
        .await
        .expect("bounded Yamux backpressure test timed out (lost wake-up or dropped SYN/FIN)");
    }
}
