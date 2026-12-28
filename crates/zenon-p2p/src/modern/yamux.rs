//! Yamux v0 stream multiplexer (`/yamux/1.0.0`) with `256 KiB` initial window and deadlock-free
//! `WindowUpdate` flow control.
//!
//! Wire format (12-byte big-endian header):
//! - `version: u8` (`0`)
//! - `frame_type: u8` (`0=Data`, `1=WindowUpdate`, `2=Ping`, `3=GoAway`)
//! - `flags: u16` (`0x1=SYN`, `0x2=ACK`, `0x4=FIN`, `0x8=RST`)
//! - `stream_id: u32` (`0` for Ping/GoAway; odd for dialer/client; even for listener/server)
//! - `length: u32` (data len / window delta / ping opaque / go-away or reset error code)
//!
//! Deadlock-freedom design:
//! - Independent `reader_task` and `writer_task` over split `(R, W)` halves.
//! - Separate high-priority control queue (`Ping(ACK)`, `SYN` answers, `RST`) so what the remote waits
//!   for NEVER stalls behind outbound `Data`.
//! - Lossless flow control: `WindowUpdate` grants are coalesced in a per-stream map (at most one entry
//!   per live stream), so none is ever dropped, which would deadlock the remote sender, and none takes
//!   the place of an answer in the bounded control queue.
//! - The writer takes grants and control frames in turns, and data at least every `DATA_TURN` frames.
//!   Only our own pings, one at a time, go before everything else.
//! - Lossless `FIN` on `Drop`: a `FIN` that does not fit in the bounded data queue is parked in a
//!   deferred FIFO that the writer (and every later dropper) moves into the data queue as soon as a
//!   slot frees, keeping it behind the stream's earlier `Data` frames. No Tokio runtime is needed,
//!   so dropping a stream from a non-runtime thread never panics and never loses its `FIN`. Only
//!   when `MAX_ACTIVE_STREAMS` of them are waiting already is a stream reset instead, and when the
//!   control queue has no room for that `RST` either the session ends.
//! - A remote that takes no frame for `CONNECTION_WRITE_TIMEOUT` ends the session, so whatever waits
//!   for the queues ends with it.
//! - A remote that says nothing for `KEEP_ALIVE_PERIOD` and then does not answer a ping is gone too.
//! - Peer-keyed stream map uses explicit `std::collections::hash_map::RandomState` (C6).

#![forbid(unsafe_code)]

use std::collections::hash_map::{Entry, RandomState};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::pin::{pin, Pin};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use zenon_common::panics::Recover;
use zenon_common::sync::{lock_rank, Mutex};

use super::stream_limiter::StreamPermit;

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

/// Maximum streams of our own in a session at once (256 per `ARCHITECTURE_UPGRADE_PLAN.md`). The
/// remote's are limited where they are accepted (`stream_limiter`).
const MAX_ACTIVE_STREAMS: usize = 256;

/// How long the connection may take to accept one frame before the session ends (go-yamux
/// `Config.ConnectionWriteTimeout`).
const CONNECTION_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the remote is pinged, and how long it may say nothing before it has to answer one
/// (go-yamux `Config.MeasureRTTInterval` and `Config.KeepAliveInterval`).
const KEEP_ALIVE_PERIOD: Duration = Duration::from_secs(30);

/// Bounded capacity for high-priority control frames (prevents ping-flood OOM).
const CTRL_QUEUE_CAP: usize = 256;

/// So many frames of other kinds go out in front of data at most.
const DATA_TURN: u32 = 16;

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
    /// A ping was not answered in time.
    Timeout,
    Protocol(String),
    Io(io::Error),
}

impl fmt::Display for YamuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("yamux session closed"),
            Self::GoAway(code) => write!(f, "yamux remote sent GoAway({code})"),
            Self::TooManyStreams => f.write_str("yamux max concurrent streams exceeded"),
            Self::Timeout => f.write_str("yamux ping timeout"),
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

/// A ping for the writer, which says when it takes it: right before it is written.
type PingRequest = (u32, oneshot::Sender<()>);

fn go_away_frame(code: u32) -> YamuxFrame {
    YamuxFrame {
        frame_type: TYPE_GO_AWAY,
        flags: 0,
        stream_id: 0,
        length: code,
        payload: Vec::new(),
    }
}

type PingMap = HashMap<u32, oneshot::Sender<()>, RandomState>;

/// Waits for the answer to the ping `id` as long as it lives.
struct PingWaiter<'a> {
    pings: &'a Mutex<PingMap>,
    id: u32,
}

impl Drop for PingWaiter<'_> {
    fn drop(&mut self) {
        self.pings.lock().remove(&self.id);
    }
}

type StreamMap = HashMap<u32, Arc<Mutex<StreamInner>>, RandomState>;

/// Index into [`SessionShared::streams`]: each side opens only ids of its own parity.
fn side(stream_id: u32) -> usize {
    (stream_id % 2) as usize
}

struct SessionShared {
    /// Live streams by id, those with an even id and those with an odd one apart ([`side`]).
    streams: Mutex<[StreamMap; 2]>,
    pings: Mutex<PingMap>,
    /// The number of the next ping, whoever sends it.
    next_ping_id: AtomicU32,
    ping_tx: mpsc::Sender<PingRequest>,
    started: Instant,
    /// When the last frame arrived, in microseconds since `started`.
    heard_at: AtomicU64,
    data_waiters: Mutex<Vec<Waker>>,
    /// `WindowUpdate` grants the writer has not taken yet (`stream_id -> delta`).
    pending_grants: Mutex<HashMap<u32, u32, RandomState>>,
    /// Stream IDs whose `Drop` `FIN` did not fit in `data_tx` (FIFO, drained into `data_tx`).
    deferred_fins: Mutex<VecDeque<u32>>,
    /// Wakes the writer when `pending_grants` gains an entry.
    grant_notify: tokio::sync::Notify,
    ctrl_tx: mpsc::Sender<YamuxFrame>,
    data_tx: mpsc::Sender<YamuxFrame>,
    closed: AtomicBool,
    /// Stops the reader task, and with it the session ([`SessionShared::end`]).
    ended: tokio::sync::Notify,
    /// Stops the writer task without a `GoAway`: the remote is gone.
    cut: tokio::sync::Notify,
    go_away_received: AtomicBool,
    /// Set once a local `GoAway` was enqueued (so `close()` waits for the writer to flush it).
    go_away_queued: AtomicBool,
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

    /// Non-blocking enqueue behind the data already queued (go-yamux sends every frame through
    /// one FIFO), so a final message written just before a reset or close is not overtaken. Falls
    /// back to the control queue when the data queue is full: a stalled session still ends.
    fn send_after_data(&self, frame: YamuxFrame) -> bool {
        match self.try_send_data(frame) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(frame)) => self.send_ctrl(frame),
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// The writer has taken a frame from the data queue.
    fn data_taken(&self) {
        self.wake_data_waiters();
        self.flush_deferred_fins();
    }

    fn wake_data_waiters(&self) {
        let waiters: Vec<Waker> = std::mem::take(&mut *self.data_waiters.lock());
        for w in waiters {
            w.wake();
        }
    }

    /// Enqueues `GoAway(code)` (once per session) without blocking; returns `true` if it was
    /// queued by this call.
    fn queue_go_away(&self, code: u32) -> bool {
        if self.go_away_queued.swap(true, Ordering::AcqRel) {
            return false;
        }
        let ok = self.send_after_data(go_away_frame(code));
        if !ok {
            self.go_away_queued.store(false, Ordering::Release);
        }
        ok
    }

    /// Leaves a `WindowUpdate(delta)` for `stream_id` to the writer, together with what is waiting for
    /// that stream already.
    fn queue_window_grant(&self, stream_id: u32, delta: u32) {
        if delta == 0 || self.closed.load(Ordering::Acquire) {
            return;
        }
        {
            let mut pending = self.pending_grants.lock();
            let slot = pending.entry(stream_id).or_insert(0);
            *slot = slot.saturating_add(delta);
        }
        self.grant_notify.notify_one();
    }

    /// Takes every pending grant.
    fn take_pending_grants(&self) -> Vec<(u32, u32)> {
        let mut pending = self.pending_grants.lock();
        if pending.is_empty() {
            return Vec::new();
        }
        pending.drain().collect()
    }

    /// Queues the `Drop` `FIN` of `stream_id` behind the ones parked in `deferred_fins`, and moves
    /// what fits into `data_tx` (closing the race with a writer that just emptied it). When too
    /// many are parked already the stream is reset instead.
    fn defer_fin(&self, stream_id: u32) {
        let parked = {
            let mut deferred = self.deferred_fins.lock();
            self.move_fins(&mut deferred);
            let room = deferred.len() < MAX_ACTIVE_STREAMS;
            if room {
                deferred.push_back(stream_id);
                self.move_fins(&mut deferred);
            }
            room
        };
        if !parked
            && !self.send_ctrl(YamuxFrame {
                frame_type: TYPE_WINDOW_UPDATE,
                flags: FLAG_RST,
                stream_id,
                length: 0,
                payload: Vec::new(),
            })
        {
            self.end();
        }
    }

    fn flush_deferred_fins(&self) {
        self.move_fins(&mut self.deferred_fins.lock());
    }

    /// Moves parked FINs (oldest first) into `data_tx` while it has free slots. Because `data_tx`
    /// is FIFO and a FIN is parked only after its stream's last `Data` frame was enqueued, a moved
    /// FIN always reaches the wire after that stream's data.
    fn move_fins(&self, deferred: &mut VecDeque<u32>) {
        while let Some(&stream_id) = deferred.front() {
            match self.data_tx.try_send(YamuxFrame {
                frame_type: TYPE_DATA,
                flags: FLAG_FIN,
                stream_id,
                length: 0,
                payload: Vec::new(),
            }) {
                Ok(()) => {
                    deferred.pop_front();
                }
                Err(mpsc::error::TrySendError::Full(_)) => break,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    deferred.clear();
                    break;
                }
            }
        }
    }

    /// Ends the session by stopping the reader task: when nothing can be written any more, or when
    /// both queues are full and the remote would never hear that a stream is gone.
    fn end(&self) {
        self.closed.store(true, Ordering::Release);
        self.ended.notify_one();
    }

    /// Pings the remote and waits for the answer. The answer has `limit` from when the writer has
    /// taken the ping, which must happen within `limit` too (go-yamux `Session.Ping`).
    async fn ping(&self, limit: Duration) -> Result<Duration, YamuxError> {
        let (sent_tx, sent) = oneshot::channel();
        let (answer_tx, answer) = oneshot::channel();
        let id = self.next_ping_id.fetch_add(1, Ordering::Relaxed);
        self.pings.lock().insert(id, answer_tx);
        let _waiter = PingWaiter {
            pings: &self.pings,
            id,
        };
        let hand_over = async {
            self.ping_tx.send((id, sent_tx)).await.ok()?;
            sent.await.ok()
        };
        let handed_over = tokio::time::timeout(limit, hand_over).await;
        handed_over
            .map_err(|_| YamuxError::Timeout)?
            .ok_or(YamuxError::Closed)?;
        let sent_at = Instant::now();
        let answered = tokio::time::timeout(limit, answer).await;
        answered
            .map_err(|_| YamuxError::Timeout)?
            .map_err(|_| YamuxError::Closed)?;
        Ok(sent_at.elapsed())
    }

    /// Returns once nothing has arrived for `period`.
    async fn silent_for(&self, period: Duration) {
        loop {
            let heard_at = Duration::from_micros(self.heard_at.load(Ordering::Relaxed));
            let until = self.started + heard_at + period;
            if until <= Instant::now() {
                return;
            }
            tokio::time::sleep_until(until).await;
        }
    }

    fn mark_all_closed(&self) {
        self.closed.store(true, Ordering::Release);
        let stream_arcs: Vec<Arc<Mutex<StreamInner>>> = {
            let mut guard = self.streams.lock();
            let all = guard.iter_mut().flat_map(HashMap::drain);
            all.map(|(_, v)| v).collect()
        };
        for s in stream_arcs {
            let mut inner = s.lock();
            inner.reset = true;
            inner.wake_all();
        }
        self.pings.lock().clear();
        self.wake_data_waiters();
    }

    fn is_closed_inner(inner: &StreamInner) -> bool {
        inner.reset || (inner.local_fin && inner.remote_fin)
    }

    /// Takes `inner` out of the table. The entry may belong to a newer stream by now: a remote can
    /// use an id again once it has reset the stream.
    fn remove_stream(&self, stream_id: u32, inner: &Arc<Mutex<StreamInner>>) {
        let streams = &mut self.streams.lock()[side(stream_id)];
        if streams
            .get(&stream_id)
            .is_some_and(|cur| Arc::ptr_eq(cur, inner))
        {
            streams.remove(&stream_id);
        }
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
        let limit = CONNECTION_WRITE_TIMEOUT;
        Self::start(reader, writer, role, limit, KEEP_ALIVE_PERIOD)
    }

    pub(super) fn start<R, W>(
        reader: R,
        writer: W,
        role: YamuxRole,
        write_timeout: Duration,
        keep_alive: Duration,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (ctrl_tx, ctrl_rx) = mpsc::channel(CTRL_QUEUE_CAP);
        let (data_tx, data_rx) = mpsc::channel(DATA_QUEUE_CAP);
        let (ping_tx, ping_rx) = mpsc::channel(1);
        let (incoming_tx, incoming_rx) = mpsc::channel(INCOMING_QUEUE_CAP);

        let first_id = match role {
            YamuxRole::Client => 1,
            YamuxRole::Server => 2,
        };

        let shared = Arc::new(SessionShared {
            streams: Mutex::with_rank(Default::default(), lock_rank::L5),
            pings: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L5),
            next_ping_id: AtomicU32::new(0),
            ping_tx,
            started: Instant::now(),
            heard_at: AtomicU64::new(0),
            data_waiters: Mutex::with_rank(Vec::new(), lock_rank::L6),
            pending_grants: Mutex::with_rank(
                HashMap::with_hasher(RandomState::new()),
                lock_rank::L6,
            ),
            deferred_fins: Mutex::with_rank(VecDeque::new(), lock_rank::L6),
            grant_notify: tokio::sync::Notify::new(),
            ctrl_tx,
            data_tx,
            closed: AtomicBool::new(false),
            ended: tokio::sync::Notify::new(),
            cut: tokio::sync::Notify::new(),
            go_away_received: AtomicBool::new(false),
            go_away_queued: AtomicBool::new(false),
            next_stream_id: AtomicU32::new(first_id),
        });

        let writer_shared = Arc::clone(&shared);
        let writer_task = tokio::spawn(async move {
            let shared = Arc::clone(&writer_shared);
            let write = pin!(async {
                tokio::select! {
                    biased;
                    () = writer_shared.cut.notified() => {}
                    () = run_writer(writer, ping_rx, ctrl_rx, data_rx, shared, write_timeout) => {}
                }
            });
            // A panic ends the session only, as in go-yamux.
            let _ = Recover(write).await;
            writer_shared.end();
            writer_shared.mark_all_closed();
        });

        let reader_shared = Arc::clone(&shared);
        let reader_task = tokio::spawn(async move {
            let read = pin!(async {
                tokio::select! {
                    () = run_reader(reader, Arc::clone(&reader_shared), incoming_tx, role) => {}
                    () = reader_shared.ended.notified() => {}
                    () = run_pings(&reader_shared, keep_alive, write_timeout) => {
                        // go-yamux says no `GoAway` here, so nobody else may either until the
                        // writer has ended.
                        reader_shared.go_away_queued.store(true, Ordering::Release);
                        reader_shared.cut.notify_one();
                    }
                }
            });
            let _ = Recover(read).await;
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
        if self.shared.go_away_received.load(Ordering::Acquire) {
            return Err(YamuxError::GoAway(0));
        }
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(YamuxError::Closed);
        }

        // Reserve queue capacity BEFORE mutating `streams` (100% cancel-safe, zero slot leaks).
        let permit = self
            .shared
            .data_tx
            .reserve()
            .await
            .map_err(|_| YamuxError::Closed)?;

        if self.shared.go_away_received.load(Ordering::Acquire) {
            return Err(YamuxError::GoAway(0));
        }
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(YamuxError::Closed);
        }

        let inner = Arc::new(Mutex::with_rank(StreamInner::new(), lock_rank::L6));
        let id = {
            let next_id = &self.shared.next_stream_id;
            let streams = &mut self.shared.streams.lock()[side(next_id.load(Ordering::Relaxed))];
            if streams.len() >= MAX_ACTIVE_STREAMS {
                return Err(YamuxError::TooManyStreams);
            }
            let id = next_id.fetch_add(2, Ordering::Relaxed);
            streams.insert(id, Arc::clone(&inner));
            id
        };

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
            permit: None,
            unfinished: None,
        })
    }

    /// Returns `true` once the session is closed (locally, by the remote's `GoAway`, or because the
    /// remote half-closed / reset the underlying transport).
    #[inline]
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire) || self.go_away_received()
    }

    /// Returns `true` once the remote peer sent `GoAway`.
    #[inline]
    #[must_use]
    pub fn go_away_received(&self) -> bool {
        self.shared.go_away_received.load(Ordering::Acquire)
    }

    /// Streams that take up a slot, whichever side has opened them.
    pub(crate) fn active_streams(&self) -> usize {
        self.shared.streams.lock().iter().map(HashMap::len).sum()
    }

    /// Accepts the next inbound peer-opened Yamux stream, returning `None` when the session closes.
    pub async fn accept_stream(&self) -> Option<YamuxStream> {
        self.incoming_rx.lock().await.recv().await
    }

    /// Sends a Yamux `Ping(SYN)` and waits for the `Ping(ACK)` with the same number.
    pub async fn ping(&self) -> Result<Duration, YamuxError> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(YamuxError::Closed);
        }
        self.shared.ping(CONNECTION_WRITE_TIMEOUT).await
    }

    /// Synchronously starts closing the session: marks it closed (new streams fail, every live
    /// stream is reset, `accept_stream` drains to `None`), enqueues `GoAway(0)` without blocking
    /// and stops the reader. The writer keeps running just long enough to flush the `GoAway`;
    /// [`YamuxSession::close`] (run afterwards, e.g. by the server's stream router) bounds that.
    pub fn begin_close(&self) {
        self.shared.closed.store(true, Ordering::Release);
        if !self.writer_task.is_finished() {
            let _ = self.shared.queue_go_away(0);
        }
        self.shared.mark_all_closed();
        self.reader_task.abort();
    }

    /// Sends `GoAway(0)`, allows a brief flush window so `GoAway` reaches the wire, then
    /// terminates the session background tasks.
    pub async fn close(&self) {
        self.shared.closed.store(true, Ordering::Release);
        // Send `GoAway(0)` unless one is already queued or the writer is gone: also when the
        // session already ended because the remote half-closed its side (our write side is still
        // open, so the remote learns we are going away before the teardown).
        if !self.writer_task.is_finished()
            && !self.shared.go_away_queued.swap(true, Ordering::AcqRel)
            && !self.shared.send_after_data(go_away_frame(0))
            && self
                .shared
                .ctrl_tx
                .send_timeout(go_away_frame(0), Duration::from_millis(25))
                .await
                .is_err()
        {
            self.shared.go_away_queued.store(false, Ordering::Release);
        }
        if self.shared.go_away_queued.load(Ordering::Acquire) {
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

/// Pings the remote at the start and in every `period`, which go-yamux does to measure the round
/// trip, and once nothing has arrived for `period`. Returns if a ping is not answered within
/// `limit` and that silence has lasted: the remote is gone (go-yamux `startMeasureRTT`,
/// `startKeepalive`).
async fn run_pings(shared: &SessionShared, period: Duration, limit: Duration) {
    let mut rounds = tokio::time::interval_at(Instant::now() + period, period);
    rounds.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let mut silent = false;
        let ping = shared.ping(limit);
        tokio::pin!(ping);
        let outcome = loop {
            tokio::select! {
                outcome = &mut ping => break outcome,
                () = shared.silent_for(period), if !silent => silent = true,
            }
        };
        if silent && outcome.is_err() {
            break;
        }
        // On a quick connection both are due at almost the same time; one ping is enough.
        tokio::select! {
            biased;
            _ = rounds.tick() => {}
            () = shared.silent_for(period) => {}
        }
    }
}

/// Writes one frame after the other. As in go-yamux, the next one is taken only when the one before
/// it has left for the connection, and pings go first. Nothing else has to wait until there is no
/// more of something: a remote may ping without end, and streams may be read all the time.
async fn run_writer<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut ping_rx: mpsc::Receiver<PingRequest>,
    mut ctrl_rx: mpsc::Receiver<YamuxFrame>,
    mut data_rx: mpsc::Receiver<YamuxFrame>,
    shared: Arc<SessionShared>,
    write_timeout: Duration,
) {
    let mut deadline = Instant::now();
    let mut grants = Vec::new();
    // Taken from where it was waiting, and only pings may go before it now.
    let mut next: Option<YamuxFrame> = None;
    let mut was_grant = false;
    let mut before_data = 0;
    loop {
        if next.is_none() && before_data >= DATA_TURN {
            before_data = 0;
            next = data_rx.try_recv().ok();
            if next.is_some() {
                shared.data_taken();
            }
        }
        if next.is_none() && was_grant {
            next = ctrl_rx.try_recv().ok();
            was_grant = false;
        }
        if next.is_none() {
            if grants.is_empty() {
                grants = shared.take_pending_grants();
            }
            next = grants.pop().map(|(stream_id, delta)| YamuxFrame {
                frame_type: TYPE_WINDOW_UPDATE,
                flags: 0,
                stream_id,
                length: delta,
                payload: Vec::new(),
            });
            was_grant = next.is_some();
        }
        let frame = tokio::select! {
            biased;
            Some((id, sent)) = ping_rx.recv() => {
                if sent.send(()).is_err() {
                    // Nobody waits for the answer any more.
                    continue;
                }
                YamuxFrame {
                    frame_type: TYPE_PING,
                    flags: FLAG_SYN,
                    stream_id: 0,
                    length: id,
                    payload: Vec::new(),
                }
            }
            Some(frame) = async { next.take() } => frame,
            () = shared.grant_notify.notified() => continue,
            ctrl = ctrl_rx.recv() => match ctrl {
                Some(frame) => frame,
                None => break,
            },
            data = data_rx.recv() => match data {
                Some(frame) => {
                    before_data = 0;
                    shared.data_taken();
                    frame
                }
                None => break,
            },
        };
        before_data += 1;

        // One write, and so one Noise message, for each frame. go-yamux sets a new deadline once
        // half of the time is over.
        let mut bytes = frame.encode_header().to_vec();
        bytes.extend_from_slice(&frame.payload);
        let now = Instant::now();
        if now + write_timeout / 2 > deadline {
            deadline = now + write_timeout;
        }
        let write = async {
            writer.write_all(&bytes).await?;
            writer.flush().await
        };
        if !matches!(tokio::time::timeout_at(deadline, write).await, Ok(Ok(()))) {
            return;
        }
        if frame.frame_type == TYPE_GO_AWAY {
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
        let heard_at = shared.started.elapsed().as_micros() as u64;
        shared.heard_at.store(heard_at, Ordering::Relaxed);
        let version = hdr[0];
        if version != YAMUX_VERSION {
            let _ = shared.queue_go_away(1);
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
                } else if let Some(answered) = shared.pings.lock().remove(&length) {
                    let _ = answered.send(());
                }
            }
            TYPE_GO_AWAY => {
                shared.go_away_received.store(true, Ordering::Release);
                break;
            }
            TYPE_DATA | TYPE_WINDOW_UPDATE => {
                // Handle inbound SYN (new peer-initiated stream).
                if flags & FLAG_SYN != 0 {
                    let valid_remote_parity = match role {
                        YamuxRole::Client => stream_id != 0 && stream_id % 2 == 0,
                        YamuxRole::Server => stream_id % 2 == 1,
                    };
                    if !valid_remote_parity {
                        let _ = shared.queue_go_away(1);
                        break;
                    }

                    let maybe_new = match shared.streams.lock()[side(stream_id)].entry(stream_id) {
                        Entry::Occupied(_) => None,
                        Entry::Vacant(free) => {
                            let inner = Mutex::with_rank(StreamInner::new(), lock_rank::L6);
                            Some(Arc::clone(free.insert(Arc::new(inner))))
                        }
                    };

                    let Some(inner) = maybe_new else {
                        let _ = shared.queue_go_away(1);
                        break;
                    };
                    if let Err(refused) = incoming_tx.try_send(YamuxStream {
                        stream_id,
                        shared: Arc::clone(&shared),
                        inner,
                        permit: None,
                        unfinished: None,
                    }) {
                        // Just dropping it would send a `FIN`.
                        refused.into_inner().reset();
                    }
                    // Acknowledge inbound stream immediately.
                    else if !shared.send_ctrl(YamuxFrame {
                        frame_type: TYPE_WINDOW_UPDATE,
                        flags: FLAG_ACK,
                        stream_id,
                        length: 0,
                        payload: Vec::new(),
                    }) {
                        break;
                    }
                }

                let stream_opt = shared.streams.lock()[side(stream_id)]
                    .get(&stream_id)
                    .cloned();
                let Some(stream_arc) = stream_opt else {
                    // As in go-yamux, what arrives for a stream that has ended or was refused is
                    // read and dropped, and grants no window. An RST could overtake the last
                    // message we sent on the stream.
                    if frame_type == TYPE_DATA && length > 0 {
                        let mut rest = (&mut reader).take(u64::from(length));
                        let dropped = tokio::io::copy(&mut rest, &mut tokio::io::sink()).await;
                        if !matches!(dropped, Ok(n) if n == u64::from(length)) {
                            break;
                        }
                    }
                    continue;
                };

                let mut payload = Vec::new();
                if frame_type == TYPE_DATA && length > 0 {
                    if length > stream_arc.lock().recv_window_remaining {
                        let _ = shared.queue_go_away(1);
                        break;
                    }
                    payload.resize(length as usize, 0);
                    if reader.read_exact(&mut payload).await.is_err() {
                        break;
                    }
                }

                let mut should_cleanup = false;
                {
                    let mut inner = stream_arc.lock();
                    if frame_type == TYPE_WINDOW_UPDATE && length > 0 {
                        inner.send_window = inner.send_window.saturating_add(length);
                        if let Some(w) = inner.write_waker.take() {
                            w.wake();
                        }
                    } else if frame_type == TYPE_DATA && !payload.is_empty() {
                        inner.recv_window_remaining -= length;
                        inner.recv_buf.extend(payload);
                        if let Some(w) = inner.read_waker.take() {
                            w.wake();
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
                        inner.wake_all();
                        should_cleanup = true;
                    }
                }

                if should_cleanup {
                    shared.remove_stream(stream_id, &stream_arc);
                }
            }
            _ => {
                let _ = shared.queue_go_away(1);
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
    /// The place an accepted stream takes up, for as long as it has an owner.
    pub(super) permit: Option<StreamPermit>,
    /// The code to reset the stream with if it is dropped now, instead of closing it.
    pub(super) unfinished: Option<u32>,
}

impl YamuxStream {
    /// Whether `place` finds room for an accepted stream in the limits.
    pub(super) fn count(&mut self, place: impl FnOnce(&mut StreamPermit) -> bool) -> bool {
        self.permit.as_mut().is_some_and(place)
    }

    /// Returns the Yamux stream ID (odd for dialer-opened, even for listener-opened).
    #[inline]
    #[must_use]
    pub fn id(&self) -> u32 {
        self.stream_id
    }

    /// Resets this substream: local reads and writes fail at once; the `RST` is sent after the data
    /// this session already queued. If it cannot be sent the session ends.
    pub fn reset(&self) {
        self.reset_with(0);
    }

    /// [`YamuxStream::reset`] with an error code for the remote.
    pub fn reset_with(&self, code: u32) {
        let should_remove = {
            let mut inner = self.inner.lock();
            if !SessionShared::is_closed_inner(&inner) {
                inner.reset = true;
                inner.wake_all();
                if !self.shared.send_after_data(YamuxFrame {
                    frame_type: TYPE_WINDOW_UPDATE,
                    flags: FLAG_RST,
                    stream_id: self.stream_id,
                    length: code,
                    payload: Vec::new(),
                }) {
                    self.shared.end();
                }
                SessionShared::is_closed_inner(&inner)
            } else {
                false
            }
        };
        if should_remove {
            self.shared.remove_stream(self.stream_id, &self.inner);
        }
    }
}

/// Closes the stream in both directions, as go-yamux's `Stream.Close`: the remote gets a `FIN`, and
/// the stream is gone at once, whether or not the remote ever ends its side.
impl Drop for YamuxStream {
    fn drop(&mut self) {
        if let Some(code) = self.unfinished {
            self.reset_with(code);
        }
        let fin_to_send = {
            let mut inner = self.inner.lock();
            // Unread data goes too, also when the reader task still holds the stream.
            inner.recv_buf = VecDeque::new();
            if !inner.local_fin && !inner.reset && !self.shared.closed.load(Ordering::Acquire) {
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
            }
        };
        if let Some(frame) = fin_to_send {
            // Non-blocking `try_send` first (works inside or outside a Tokio runtime). When the
            // bounded data queue is full the FIN is parked in the writer-drained deferred FIFO
            // (at most one entry per stream), which needs no runtime handle.
            let pending_earlier = !self.shared.deferred_fins.lock().is_empty();
            if pending_earlier {
                // Keep FIN order behind FINs parked earlier.
                self.shared.defer_fin(self.stream_id);
            } else if let Err(mpsc::error::TrySendError::Full(_)) = self.shared.try_send_data(frame)
            {
                self.shared.defer_fin(self.stream_id);
            }
        }
        self.shared.remove_stream(self.stream_id, &self.inner);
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
            } else if inner.remote_fin {
                // Also if the stream was reset or the session ended after that.
                Poll::Ready(Ok(()))
            } else if inner.reset || this.shared.closed.load(Ordering::Acquire) {
                Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "yamux stream reset or session closed",
                )))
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
            this.shared.queue_window_grant(this.stream_id, window_grant);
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
                        let mut inner = this.inner.lock();
                        inner.send_window = inner.send_window.saturating_add(send_len as u32);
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
            this.shared.remove_stream(this.stream_id, &this.inner);
        }
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;

    use super::super::noise::{handshake_initiator, handshake_responder, ModernIdentity};
    use super::*;

    /// `RST` and the closing `GoAway` follow the data already queued, as in go-yamux (one FIFO):
    /// a `Disc` frame written right before `Stream.Reset()` / `Conn.Close()` still reaches the
    /// remote.
    #[tokio::test]
    async fn yamux_rst_and_closing_go_away_do_not_overtake_queued_data() {
        for close_session in [false, true] {
            let (a, b) = tokio::io::duplex(64 * 1024);
            let (ar, aw) = tokio::io::split(a);
            let (br, bw) = tokio::io::split(b);
            let client = YamuxSession::new(ar, aw, YamuxRole::Client);
            let server = YamuxSession::new(br, bw, YamuxRole::Server);
            let mut local = client.open_stream().await.unwrap();
            let mut remote = server.accept_stream().await.expect("remote stream");
            // Once both are answered, so are the first pings of the sessions. One that cannot be
            // sent any more because the other side is gone ends the session, with what is unread.
            for session in [&client, &server] {
                session.ping().await.unwrap();
            }

            // No await point between the write and the reset / close, so the writer task sees both
            // frames queued at once.
            local.write_all(b"disc").await.unwrap();
            if close_session {
                client.begin_close();
            } else {
                local.reset();
            }

            let mut got = [0u8; 4];
            tokio::time::timeout(Duration::from_secs(2), remote.read_exact(&mut got))
                .await
                .expect("read stalled")
                .unwrap_or_else(|e| panic!("close_session={close_session}: data lost: {e}"));
            assert_eq!(&got, b"disc");
            let end = tokio::time::timeout(Duration::from_secs(2), remote.read(&mut got))
                .await
                .expect("the remote stream must end");
            if !close_session {
                assert_eq!(
                    end.expect_err("a reset is not a clean EOF").kind(),
                    io::ErrorKind::ConnectionReset
                );
            }
            client.close().await;
            server.close().await;
        }
    }

    /// Writes one frame as a peer that has no session logic of its own.
    async fn raw_frame<W: AsyncWrite + Unpin>(
        io: &mut W,
        kind: u8,
        flags: u16,
        id: u32,
        data: &[u8],
    ) {
        let frame = YamuxFrame {
            frame_type: kind,
            flags,
            stream_id: id,
            length: data.len() as u32,
            payload: Vec::new(),
        };
        io.write_all(&frame.encode_header()).await.unwrap();
        io.write_all(data).await.unwrap();
    }

    /// Reads one frame, but none of the pings a session sends by itself: `(type, flags, stream id,
    /// payload)`.
    async fn raw_read<R: AsyncRead + Unpin>(io: &mut R) -> (u8, u16, u32, Vec<u8>) {
        let mut h = [0, TYPE_PING, 0, FLAG_SYN as u8, 0, 0, 0, 0, 0, 0, 0, 0];
        while h[1..4] == [TYPE_PING, 0, FLAG_SYN as u8] {
            tokio::time::timeout(Duration::from_secs(2), io.read_exact(&mut h))
                .await
                .expect("no frame")
                .unwrap();
        }
        let mut data = Vec::new();
        if h[1] == TYPE_DATA {
            data.resize(u32::from_be_bytes([h[8], h[9], h[10], h[11]]) as usize, 0);
            io.read_exact(&mut data).await.unwrap();
        }
        let id = u32::from_be_bytes([h[4], h[5], h[6], h[7]]);
        (h[1], u16::from_be_bytes([h[2], h[3]]), id, data)
    }

    /// A stream we have closed is gone at once, as in go-yamux, even if the remote never ends its
    /// side: it takes up no slot, and what still arrives for it is dropped. The remote gets
    /// everything we wrote before and no `RST` that could overtake it.
    #[tokio::test]
    async fn yamux_closed_streams_do_not_wait_for_the_remote() {
        let (io, mut raw) = tokio::io::duplex(4 * 1024 * 1024);
        let (r, w) = tokio::io::split(io);
        let session = YamuxSession::new(r, w, YamuxRole::Server);
        let ids = || (0..MAX_ACTIVE_STREAMS as u32).map(|i| i * 2 + 1);
        let mut gone = Vec::new();
        for id in ids() {
            raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_SYN, id, &[]).await;
            raw_frame(&mut raw, TYPE_DATA, 0, id, &[7; 1024]).await;
            let mut stream = session.accept_stream().await.unwrap();
            stream.write_all(b"disc").await.unwrap();
            // `StreamRw` shuts a refused stream down first; the router just drops some.
            if id % 4 == 1 {
                stream.shutdown().await.unwrap();
            }
            gone.push(Arc::downgrade(&stream.inner));
        }
        assert_eq!(session.active_streams(), 0);

        // Late frames neither bring a stream back nor are kept. go-yamux takes any length here.
        for id in ids() {
            raw_frame(&mut raw, TYPE_DATA, 0, id, &[7; 4096]).await;
            raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_ACK, id, &[]).await;
        }
        raw_frame(&mut raw, TYPE_DATA, 0, 1, &vec![7; 1536 * 1024]).await;
        raw_frame(&mut raw, TYPE_DATA, FLAG_FIN, 3, &[7; 16]).await;
        raw_frame(&mut raw, TYPE_PING, FLAG_SYN, 0, &[]).await;
        let mut got: HashMap<u32, Vec<Vec<u8>>> = HashMap::new();
        loop {
            let (kind, flags, id, data) = raw_read(&mut raw).await;
            assert_eq!(flags & FLAG_RST, 0, "stream {id} was reset");
            assert_ne!(kind, TYPE_GO_AWAY);
            if kind == TYPE_PING {
                break;
            }
            if kind == TYPE_DATA {
                assert_eq!(flags & FLAG_FIN != 0, data.is_empty());
                got.entry(id).or_default().push(data);
            }
        }
        for id in ids() {
            assert_eq!(got[&id], [b"disc".to_vec(), Vec::new()], "stream {id}");
        }
        assert_eq!(session.active_streams(), 0);
        assert!(gone.iter().all(|inner| inner.strong_count() == 0));

        let mut fresh = session.open_stream().await.unwrap();
        fresh.write_all(b"hi").await.unwrap();
        assert_eq!(raw_read(&mut raw).await.1, FLAG_SYN);
        assert_eq!(raw_read(&mut raw).await.3, b"hi");
        assert_eq!(session.active_streams(), 1);
        session.close().await;
    }

    /// A stream leaves the table by identity: once the remote has reset one and used its id again,
    /// dropping the old handle does not end the new stream.
    #[tokio::test]
    async fn yamux_a_stale_handle_does_not_remove_a_newer_stream() {
        let (io, mut raw) = tokio::io::duplex(64 * 1024);
        let (r, w) = tokio::io::split(io);
        let session = YamuxSession::new(r, w, YamuxRole::Server);
        raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_SYN, 1, &[]).await;
        let old = session.accept_stream().await.unwrap();
        raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_RST, 1, &[]).await;
        raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_SYN, 1, &[]).await;
        let mut new = session.accept_stream().await.unwrap();
        drop(old);
        raw_frame(&mut raw, TYPE_DATA, 0, 1, b"hi").await;
        let mut got = [0u8; 2];
        tokio::time::timeout(Duration::from_secs(2), new.read_exact(&mut got))
            .await
            .expect("the new stream is still in the table")
            .unwrap();
        assert_eq!(&got, b"hi");
        session.close().await;
    }

    /// A session whose remote reads nothing, with a full data queue and a stream to hold it so.
    async fn stalled() -> (YamuxSession, YamuxStream, tokio::io::DuplexStream) {
        let (io, raw) = tokio::io::duplex(64);
        let (r, w) = tokio::io::split(io);
        let session = YamuxSession::new(r, w, YamuxRole::Client);
        let mut fill = session.open_stream().await.unwrap();
        let full = tokio::time::timeout(Duration::from_millis(200), async {
            while fill.write_all(&[0; 64]).await.is_ok() {}
        });
        assert!(full.await.is_err(), "the data queue fills up");
        (session, fill, raw)
    }

    async fn assert_ends(session: &YamuxSession) {
        let end = tokio::time::timeout(Duration::from_secs(2), session.accept_stream()).await;
        assert!(end.expect("the session goes on").is_none());
        assert!(session.is_closed());
        assert_eq!(session.active_streams(), 0);
    }

    /// Closed streams give their slot back at once, so the slots no longer bound how many `FIN`s
    /// can wait for a remote that reads just enough to stay connected. Too many become `RST`s, and
    /// once those do not fit either the session is over: the remote would never hear of the end.
    #[tokio::test]
    async fn yamux_waiting_fins_are_bounded() {
        let (session, _fill, _raw) = stalled().await;
        let mut ids = (1..).map(|i| i * 2 + 1);
        for id in ids.by_ref().take(MAX_ACTIVE_STREAMS + CTRL_QUEUE_CAP) {
            session.shared.defer_fin(id);
        }
        assert_eq!(
            session.shared.deferred_fins.lock().len(),
            MAX_ACTIVE_STREAMS
        );
        assert!(!session.is_closed());
        session.shared.defer_fin(ids.next().unwrap());
        assert_ends(&session).await;
        session.close().await;
    }

    /// `FIN`s that wait only because the writer has not come to them yet are not in the way.
    #[tokio::test]
    async fn yamux_a_fin_that_fits_is_not_a_reset() {
        let (io, mut raw) = tokio::io::duplex(64 * 1024);
        let (r, w) = tokio::io::split(io);
        let session = YamuxSession::new(r, w, YamuxRole::Client);
        let ids: Vec<u32> = (0..=MAX_ACTIVE_STREAMS as u32).map(|i| i * 2 + 1).collect();
        let (last, waiting) = ids.split_last().unwrap();
        session.shared.deferred_fins.lock().extend(waiting);
        session.shared.defer_fin(*last);
        for id in ids {
            let frame = raw_read(&mut raw).await;
            assert_eq!(frame, (TYPE_DATA, FLAG_FIN, id, Vec::new()));
        }
        session.close().await;
    }

    /// The same holds for a stream that is reset.
    #[tokio::test]
    async fn yamux_a_reset_the_remote_cannot_hear_of_ends_the_session() {
        let (session, fill, _raw) = stalled().await;
        while session.shared.send_ctrl(YamuxFrame {
            frame_type: TYPE_PING,
            flags: FLAG_ACK,
            stream_id: 0,
            length: 0,
            payload: Vec::new(),
        }) {}
        fill.reset();
        assert_ends(&session).await;
        session.close().await;
    }

    /// A stream that finds the accept queue full is refused with one `RST`, as in go-yamux.
    #[tokio::test]
    async fn yamux_a_stream_over_the_accept_backlog_is_only_reset() {
        let (io, mut raw) = tokio::io::duplex(64 * 1024);
        let (r, w) = tokio::io::split(io);
        let session = YamuxSession::new(r, w, YamuxRole::Server);
        // The remote ends them again, so they wait in the queue without a slot.
        for i in 0..INCOMING_QUEUE_CAP as u32 {
            raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_SYN, i * 2 + 1, &[]).await;
            raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_RST, i * 2 + 1, &[]).await;
            assert_eq!(raw_read(&mut raw).await.1, FLAG_ACK);
        }
        let id = INCOMING_QUEUE_CAP as u32 * 2 + 1;
        raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_SYN, id, &[]).await;
        raw_frame(&mut raw, TYPE_DATA, 0, id, b"late").await;
        let refused = (TYPE_WINDOW_UPDATE, FLAG_RST, id, Vec::new());
        assert_eq!(raw_read(&mut raw).await, refused);
        let nothing = tokio::time::timeout(Duration::from_millis(100), raw.read_u8()).await;
        assert!(nothing.is_err(), "more than one frame: {nothing:?}");
        assert_eq!(session.active_streams(), 0);
        session.close().await;
    }

    /// The streams of each side are apart: those of the remote do not keep us from opening ours,
    /// nor the other way round.
    #[tokio::test]
    async fn yamux_each_side_has_its_own_stream_limit() {
        for role in [YamuxRole::Client, YamuxRole::Server] {
            let (io, raw) = tokio::io::duplex(64 * 1024);
            let (r, w) = tokio::io::split(io);
            let (mut rr, mut rw) = tokio::io::split(raw);
            let session = YamuxSession::new(r, w, role);
            let frames = tokio::spawn(async move {
                loop {
                    let (kind, flags, id, _) = raw_read(&mut rr).await;
                    assert_eq!(flags & FLAG_RST, 0, "stream {id} was reset");
                    if kind == TYPE_PING {
                        break;
                    }
                }
            });
            let first = if role == YamuxRole::Client { 2 } else { 1 };
            let theirs = |i: usize| first + i as u32 * 2;
            let mut held = Vec::new();
            for i in 0..MAX_ACTIVE_STREAMS {
                raw_frame(&mut rw, TYPE_WINDOW_UPDATE, FLAG_SYN, theirs(i), &[]).await;
                held.push(session.accept_stream().await.unwrap());
            }
            for _ in 0..MAX_ACTIVE_STREAMS {
                held.push(session.open_stream().await.expect("our own streams"));
            }
            assert_eq!(session.active_streams(), 2 * MAX_ACTIVE_STREAMS);
            let more = session.open_stream().await;
            assert!(matches!(more, Err(YamuxError::TooManyStreams)));

            let more = theirs(MAX_ACTIVE_STREAMS);
            raw_frame(&mut rw, TYPE_WINDOW_UPDATE, FLAG_SYN, more, &[]).await;
            raw_frame(&mut rw, TYPE_PING, FLAG_SYN, 0, &[]).await;
            frames.await.unwrap();
            assert_eq!(session.accept_stream().await.unwrap().id(), more);
            session.close().await;
        }
    }

    /// A stream the remote has ended reads as ended, whatever happens to it or to the session after
    /// that. One the remote has not ended is cut off (go-yamux `Stream.forceClose`,
    /// `Stream.processFlags`, `Stream.ResetWithError`).
    #[tokio::test]
    async fn yamux_an_end_stays_an_end() {
        for then in ["go away", "end of the connection", "reset", "our reset"] {
            let (io, mut raw) = tokio::io::duplex(64 * 1024);
            let (r, w) = tokio::io::split(io);
            let session = YamuxSession::new(r, w, YamuxRole::Server);
            let mut streams = Vec::new();
            for (id, flags) in [(1, FLAG_FIN), (3, 0)] {
                raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_SYN, id, &[]).await;
                raw_frame(&mut raw, TYPE_DATA, flags, id, b"all").await;
                let mut stream = session.accept_stream().await.unwrap();
                stream.read_exact(&mut [0; 3]).await.unwrap();
                streams.push(stream);
            }
            match then {
                "go away" => raw
                    .write_all(&go_away_frame(0).encode_header())
                    .await
                    .unwrap(),
                "end of the connection" => raw.shutdown().await.unwrap(),
                "reset" => {
                    for id in [1, 3] {
                        raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_RST, id, &[]).await;
                    }
                }
                _ => streams.iter().for_each(YamuxStream::reset),
            }
            // The one that is cut off tells when the rest has arrived.
            let cut_off = streams[1].read(&mut [0]).await.expect_err(then);
            assert_eq!(cut_off.kind(), io::ErrorKind::ConnectionReset, "{then}");
            assert_eq!(streams[0].read(&mut [0]).await.expect(then), 0);
            streams[0].write_all(b"more").await.expect_err(then);
            session.close().await;
        }
    }

    /// go-yamux gives the connection 10 s to take a frame. A remote that stops reading holds its
    /// streams, their buffers and both tasks no longer than that.
    #[tokio::test]
    async fn yamux_a_remote_that_stops_reading_ends_the_session() {
        let (io, _raw) = tokio::io::duplex(64);
        let (r, w) = tokio::io::split(io);
        let limit = Duration::from_millis(200);
        let session = YamuxSession::start(r, w, YamuxRole::Client, limit, KEEP_ALIVE_PERIOD);
        let mut stream = session.open_stream().await.unwrap();
        let cut = tokio::time::timeout(Duration::from_secs(5), async {
            while stream.write_all(&[0; 64]).await.is_ok() {}
        });
        cut.await.expect("the write waits for good");
        assert_ends(&session).await;
        assert!(session.reader_task.is_finished() && session.writer_task.is_finished());
        session.close().await;
    }

    /// Reads the next ping the session sends by itself, within `limit`.
    async fn next_ping<R: AsyncRead + Unpin>(io: &mut R, limit: Duration) -> u32 {
        let mut h = [0u8; 12];
        let read = tokio::time::timeout(limit, io.read_exact(&mut h)).await;
        read.expect("no ping").unwrap();
        assert_eq!(h[..8], [0, TYPE_PING, 0, FLAG_SYN as u8, 0, 0, 0, 0]);
        u32::from_be_bytes([h[8], h[9], h[10], h[11]])
    }

    /// Answers the ping `id`.
    async fn pong<W: AsyncWrite + Unpin>(io: &mut W, id: u32) {
        let mut pong = go_away_frame(id);
        (pong.frame_type, pong.flags) = (TYPE_PING, FLAG_ACK);
        io.write_all(&pong.encode_header()).await.unwrap();
    }

    /// Every ping has its own number, whoever sends it, so none takes the answer of another. A
    /// caller that stops waiting leaves nothing behind, and its ping is not sent any more.
    #[tokio::test]
    async fn yamux_pings_do_not_share_a_number() {
        let (io, mut raw) = tokio::io::duplex(1024);
        let (r, w) = tokio::io::split(io);
        let session = YamuxSession::new(r, w, YamuxRole::Client);
        let limit = Duration::from_secs(5);
        let (first, second, ()) = tokio::join!(session.ping(), session.ping(), async {
            // The session has sent the first one by itself.
            for id in 0..3 {
                assert_eq!(next_ping(&mut raw, limit).await, id);
            }
            assert_eq!(session.shared.pings.lock().len(), 3);
            for id in [2, 0, 1] {
                pong(&mut raw, id).await;
            }
        });
        assert!(first.is_ok() && second.is_ok(), "{first:?} {second:?}");

        let mut given_up = Box::pin(session.ping());
        let polled = std::future::poll_fn(|cx| Poll::Ready(given_up.as_mut().poll(cx))).await;
        assert!(polled.is_pending());
        drop(given_up);
        assert!(session.shared.pings.lock().is_empty());
        let (answered, ()) = tokio::join!(session.ping(), async {
            assert_eq!(next_ping(&mut raw, limit).await, 4);
            pong(&mut raw, 4).await;
        });
        answered.expect("the answer to the last ping");
        session.close().await;
    }

    /// go-yamux pings when the session starts and every 30 s after that. A remote that answers, and
    /// says nothing else, keeps its session.
    #[tokio::test]
    async fn yamux_pings_the_remote() {
        assert_eq!(KEEP_ALIVE_PERIOD, Duration::from_secs(30));
        assert_eq!(CONNECTION_WRITE_TIMEOUT, Duration::from_secs(10));
        let (io, mut raw) = tokio::io::duplex(1024);
        let (r, w) = tokio::io::split(io);
        let period = Duration::from_millis(300);
        let session = YamuxSession::start(r, w, YamuxRole::Client, period, period);
        let started = Instant::now();
        for i in 0..5 {
            assert_eq!(next_ping(&mut raw, period * 3).await, i);
            let at = started.elapsed();
            assert!(at + period / 6 > period * i, "ping {i} after {at:?}");
            pong(&mut raw, i).await;
        }
        assert!(!session.is_closed());
        session.close().await;
    }

    /// A remote that answers no ping keeps its session as long as it says anything at all. Once it
    /// is silent for the period and does not answer the ping after that, the session ends, and
    /// without a `GoAway`. So there is nothing to wait for when it is closed after that.
    #[tokio::test(start_paused = true)]
    async fn yamux_a_remote_that_is_gone_ends_the_session() {
        let (io, mut raw) = tokio::io::duplex(64 * 1024);
        let (r, w) = tokio::io::split(io);
        let (limit, period) = (Duration::from_millis(200), Duration::from_millis(600));
        let session = YamuxSession::start(r, w, YamuxRole::Client, limit, period);
        let started = Instant::now();
        while started.elapsed() < (period + limit) * 2 {
            raw_frame(&mut raw, TYPE_WINDOW_UPDATE, 0, 2, &[]).await;
            tokio::time::sleep(period / 6).await;
            assert!(!session.is_closed(), "after {:?}", started.elapsed());
        }
        let silent = Instant::now();
        let end = tokio::time::timeout(Duration::from_secs(5), session.accept_stream()).await;
        assert!(end.expect("the session goes on").is_none());
        let after = silent.elapsed();
        assert!(after + period / 6 > period, "ended after {after:?}");
        assert!(session.shared.go_away_queued.load(Ordering::Acquire));
        let ended = Instant::now();
        session.close().await;
        let closing = ended.elapsed();
        assert!(
            closing < Duration::from_millis(10),
            "closed after {closing:?}"
        );
        let mut said = Vec::new();
        raw.read_to_end(&mut said).await.unwrap();
        let kinds: Vec<u8> = said.chunks(12).map(|h| h[1]).collect();
        assert!(kinds.len() > 1 && kinds.iter().all(|k| *k == TYPE_PING));
    }

    /// The time for the answer starts when the ping is on its way, not while the frame before it
    /// is still being written.
    #[tokio::test]
    async fn yamux_a_ping_waits_for_the_frame_before_it() {
        let (io, mut raw) = tokio::io::duplex(64);
        let (r, w) = tokio::io::split(io);
        let limit = Duration::from_millis(600);
        let session = YamuxSession::start(r, w, YamuxRole::Client, limit, KEEP_ALIVE_PERIOD);
        assert_eq!(next_ping(&mut raw, limit).await, 0);
        let mut stream = session.open_stream().await.unwrap();
        stream.write_all(&[7; 256]).await.unwrap();
        tokio::time::sleep(limit / 6).await;
        let (answered, ()) = tokio::join!(session.shared.ping(limit), async {
            tokio::time::sleep(limit * 2 / 3).await;
            assert_eq!(raw_read(&mut raw).await.1, FLAG_SYN);
            assert_eq!(raw_read(&mut raw).await.3, [7; 256]);
            assert_eq!(next_ping(&mut raw, limit).await, 1);
            tokio::time::sleep(limit * 2 / 3).await;
            pong(&mut raw, 1).await;
        });
        answered.expect("within the limit");
        let unanswered = session.shared.ping(limit).await;
        assert!(matches!(unanswered, Err(YamuxError::Timeout)));
        session.close().await;
    }

    /// A session over Noise, as in production, and its remote. What the session sends arrives at
    /// one byte per millisecond, and little of it fits on the way.
    async fn over_a_slow_line() -> (
        YamuxSession,
        impl AsyncRead + Unpin,
        impl AsyncWrite + Unpin,
    ) {
        let (near, line) = tokio::io::duplex(64);
        let (mut line_r, mut line_w) = tokio::io::split(line);
        let (line, far) = tokio::io::duplex(64 * 1024);
        let (mut back_r, mut back_w) = tokio::io::split(line);
        tokio::spawn(async move { tokio::io::copy(&mut back_r, &mut line_w).await });
        tokio::spawn(async move {
            let mut buf = [0; 64];
            while let Ok(n @ 1..) = line_r.read(&mut buf).await {
                tokio::time::sleep(Duration::from_millis(n as u64)).await;
                back_w.write_all(&buf[..n]).await.unwrap();
            }
        });
        let ours = ModernIdentity::generate_ed25519().unwrap();
        let theirs = ModernIdentity::generate_ed25519().unwrap();
        let (near, far) = tokio::join!(
            handshake_initiator(near, &ours, None),
            handshake_responder(far, &theirs)
        );
        let (r, w) = near.unwrap().stream.into_split();
        let session = YamuxSession::new(r, w, YamuxRole::Client);
        let (mut r, mut w) = far.unwrap().stream.into_split();
        assert_eq!(ping_after(&mut r).await, (0, 0));
        pong(&mut w, 0).await;
        (session, r, w)
    }

    /// Reads up to the next ping: `(number, payload bytes before it)`.
    async fn ping_after<R: AsyncRead + Unpin>(io: &mut R) -> (u32, u32) {
        let mut before = 0;
        loop {
            let mut h = [0; 12];
            io.read_exact(&mut h).await.unwrap();
            let length = u32::from_be_bytes([h[8], h[9], h[10], h[11]]);
            match h[1] {
                TYPE_PING => return (length, before),
                TYPE_DATA => {
                    before += length;
                    io.read_exact(&mut vec![0; length as usize]).await.unwrap();
                }
                _ => {}
            }
        }
    }

    /// Pings a remote that answers `delay` after the ping has arrived. Returns the round trip and
    /// the payload bytes that arrived before the ping.
    async fn ping_answered_after(
        session: &YamuxSession,
        io: (
            &mut (impl AsyncRead + Unpin),
            &mut (impl AsyncWrite + Unpin),
        ),
        delay: Duration,
    ) -> Result<(u128, u32), YamuxError> {
        let mut before = 0;
        let remote = async {
            let id;
            (id, before) = ping_after(io.0).await;
            tokio::time::sleep(delay).await;
            pong(io.1, id).await;
            std::future::pending::<()>().await;
        };
        let answered = tokio::select! {
            answered = session.ping() => answered?,
            () = remote => unreachable!(),
        };
        Ok((answered.as_millis(), before))
    }

    /// The remote has the whole time for its answer from when the ping is on its way, not from
    /// when the frame before it has only been sealed (go-yamux writes a frame before it takes the
    /// next one).
    #[tokio::test(start_paused = true)]
    async fn yamux_a_ping_is_not_sent_before_the_frame_ahead_is_out() {
        let (session, mut r, mut w) = over_a_slow_line().await;
        let mut stream = session.open_stream().await.unwrap();
        for _ in 0..3 {
            stream.write_all(&[7; 6000]).await.unwrap();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let delay = Duration::from_secs(9);
        let answered = ping_answered_after(&session, (&mut r, &mut w), delay).await;
        let (took, before) = answered.expect("answered in time");
        assert_eq!(before, 6000);
        assert!((9000..9200).contains(&took), "{took} ms");
        session.close().await;
    }

    /// A ping gets its turn as long as the remote takes a frame within the limit: only the frame
    /// being written goes before it, neither the data nor the window grants that wait.
    #[tokio::test(start_paused = true)]
    async fn yamux_a_ping_goes_before_all_that_waits() {
        let (session, mut r, mut w) = over_a_slow_line().await;
        let mut stream = session.open_stream().await.unwrap();
        for _ in 0..2 {
            stream.write_all(&[7; 9000]).await.unwrap();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let grants = (1..1000).map(|id| (2 * id, 1));
        session.shared.pending_grants.lock().extend(grants);
        session.shared.grant_notify.notify_one();
        let started = Instant::now();
        for expected in [9000, 0, 0] {
            let answered = ping_answered_after(&session, (&mut r, &mut w), Duration::ZERO).await;
            let (_, before) = answered.expect("the ping gets its turn");
            assert_eq!(before, expected);
        }
        let took = started.elapsed();
        assert!(
            took < Duration::from_secs(9),
            "after all the grants: {took:?}"
        );
        session.close().await;
    }

    /// The code of the `GoAway` the session has said goodbye with.
    async fn last_go_away<R: AsyncRead + Unpin>(io: &mut R) -> Option<u32> {
        let mut code = None;
        let mut h = [0u8; 12];
        while io.read_exact(&mut h).await.is_ok() {
            let length = u32::from_be_bytes([h[8], h[9], h[10], h[11]]);
            if h[1] == TYPE_DATA {
                io.read_exact(&mut vec![0; length as usize]).await.unwrap();
            }
            code = (h[1] == TYPE_GO_AWAY).then_some(length);
        }
        code
    }

    /// As in go-yamux a stream id that is still in use cannot be opened again, and a remote that
    /// says it goes away is gone, whatever its reason. Either ends the session with all its
    /// streams.
    #[tokio::test]
    async fn yamux_a_duplicate_syn_or_a_go_away_ends_the_session() {
        for (kind, flags, id, ours) in [
            (TYPE_WINDOW_UPDATE, FLAG_SYN, 1, Some(1)),
            (TYPE_DATA, FLAG_SYN, 3, Some(1)),
            (TYPE_GO_AWAY, 0, 0, Some(0)),
        ] {
            let (io, mut raw) = tokio::io::duplex(64 * 1024);
            let (r, w) = tokio::io::split(io);
            let session = YamuxSession::new(r, w, YamuxRole::Server);
            let mut streams = Vec::new();
            for id in [1, 3] {
                raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_SYN, id, &[]).await;
                streams.push(session.accept_stream().await.unwrap());
            }
            raw_frame(&mut raw, TYPE_DATA, 0, 1, b"disc").await;
            raw_frame(&mut raw, kind, flags, id, &[]).await;
            assert_ends(&session).await;
            let mut said = [0; 4];
            streams[0].read_exact(&mut said).await.unwrap();
            assert_eq!(&said, b"disc", "what came before still counts");
            for stream in &mut streams {
                let end = stream.read(&mut said).await.unwrap_err();
                assert_eq!(end.kind(), io::ErrorKind::ConnectionReset);
            }
            assert!(session.open_stream().await.is_err());
            session.close().await;
            assert_eq!(last_go_away(&mut raw).await, ours);
        }

        // An id is free again once its stream has ended on both sides.
        let (io, mut raw) = tokio::io::duplex(64 * 1024);
        let (r, w) = tokio::io::split(io);
        let session = YamuxSession::new(r, w, YamuxRole::Server);
        for _ in 0..3 {
            raw_frame(&mut raw, TYPE_WINDOW_UPDATE, FLAG_SYN, 1, &[]).await;
            let mut stream = session.accept_stream().await.unwrap();
            raw_frame(&mut raw, TYPE_DATA, FLAG_FIN, 1, &[]).await;
            assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
        }
        session.close().await;
    }

    /// A slow remote is not cut off: the time counts for one frame, not for all of them.
    #[tokio::test]
    async fn yamux_a_slow_remote_keeps_its_session() {
        let (io, mut raw) = tokio::io::duplex(64);
        let (r, w) = tokio::io::split(io);
        let limit = Duration::from_secs(1);
        let session = YamuxSession::start(r, w, YamuxRole::Client, limit, KEEP_ALIVE_PERIOD);
        let mut stream = session.open_stream().await.unwrap();
        let started = Instant::now();
        let read = async {
            let mut buf = [0; 64];
            while started.elapsed() < limit * 3 / 2 {
                raw.read_exact(&mut buf).await.unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let write = async { while stream.write_all(&[0; 64]).await.is_ok() {} };
        tokio::select! {
            () = read => {}
            () = write => panic!("cut off after {:?}", started.elapsed()),
        }
        assert!(!session.is_closed());
        session.close().await;
    }

    #[tokio::test]
    async fn yamux_transfers_over_256kib_both_directions_without_deadlock() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (a, b) = tokio::io::duplex(64 * 1024);
            let (ar, aw) = tokio::io::split(a);
            let (br, bw) = tokio::io::split(b);

            let client = YamuxSession::new(ar, aw, YamuxRole::Client);
            let server = YamuxSession::new(br, bw, YamuxRole::Server);

            // Ping check.
            let rtt = client.ping().await.unwrap();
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
        // 1. Data beyond the receive window MUST end the session, before any of it is read.
        {
            let (mut raw_cli, srv_io) = tokio::io::duplex(512 * 1024);
            let (sr, sw) = tokio::io::split(srv_io);
            let server = YamuxSession::new(sr, sw, YamuxRole::Server);
            raw_frame(&mut raw_cli, TYPE_WINDOW_UPDATE, FLAG_SYN, 1, &[]).await;
            assert_eq!(raw_read(&mut raw_cli).await.1, FLAG_ACK);
            let mut s_stream = server.accept_stream().await.expect("stream 1 accepted");

            let window = vec![0xaa; INITIAL_WINDOW_SIZE as usize];
            raw_frame(&mut raw_cli, TYPE_DATA, 0, 1, &window).await;
            raw_frame(&mut raw_cli, TYPE_PING, FLAG_SYN, 0, &[]).await;
            assert_eq!(raw_read(&mut raw_cli).await.0, TYPE_PING);
            assert!(!server.is_closed(), "a full window is fine");
            let mut over = go_away_frame(1);
            (over.frame_type, over.stream_id) = (TYPE_DATA, 1);
            raw_cli.write_all(&over.encode_header()).await.unwrap();
            assert_ends(&server).await;

            let mut got = Vec::new();
            let end = tokio::time::timeout(Duration::from_secs(2), s_stream.read_to_end(&mut got));
            let end = end.await.expect("the stream stays open").unwrap_err();
            assert_eq!(end.kind(), io::ErrorKind::ConnectionReset);
            assert_eq!(got.len(), window.len());
            server.close().await;
            assert_eq!(last_go_away(&mut raw_cli).await, Some(1));
        }

        // 2. Accepted streams have no limit here, as in go-yamux; `stream_limiter` has it.
        {
            let (mut raw_cli, srv_io) = tokio::io::duplex(512 * 1024);
            let (sr, sw) = tokio::io::split(srv_io);
            let server = YamuxSession::new(sr, sw, YamuxRole::Server);

            let mut held = Vec::new();
            for i in 0..=2 * INCOMING_QUEUE_CAP as u32 {
                raw_frame(&mut raw_cli, TYPE_WINDOW_UPDATE, FLAG_SYN, i * 2 + 1, &[]).await;
                let ack = (TYPE_WINDOW_UPDATE, FLAG_ACK, i * 2 + 1, Vec::new());
                assert_eq!(raw_read(&mut raw_cli).await, ack);
                held.push(server.accept_stream().await.unwrap());
            }
            assert_eq!(server.active_streams(), held.len());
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
                client.active_streams(),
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

    fn go_away_header(code: u32) -> [u8; 12] {
        YamuxFrame {
            frame_type: TYPE_GO_AWAY,
            flags: 0,
            stream_id: 0,
            length: code,
            payload: Vec::new(),
        }
        .encode_header()
    }

    /// Saturates `data_tx` of a client session whose raw remote does not read yet, returning
    /// the filling writer task (which keeps its stream alive in its output, so no `Drop` of the
    /// filling stream flushes anything behind the test's back).
    async fn saturate(client: &Arc<YamuxSession>) -> tokio::task::JoinHandle<YamuxStream> {
        let mut s_fill = client.open_stream().await.expect("open s_fill");
        let fill = tokio::spawn(async move {
            for _ in 0..600 {
                if s_fill.write_all(&[0x5a; 64]).await.is_err() {
                    break;
                }
            }
            s_fill
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while client.shared.data_tx.capacity() > 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("data_tx did not saturate");
        fill
    }

    /// Carry-over: `open_stream` parked in `reserve()` must re-check `GoAway` and `closed` once
    /// the permit arrives instead of opening a stream on a dying session.
    /// A session that refuses a stream because of the remote's `GoAway` counts as closed, also while
    /// the reader is not done with it yet: whoever wants a stream then tries another session of
    /// the peer (`ModernServer::open_eth_stream`).
    #[tokio::test]
    async fn yamux_a_go_away_closes_the_session_at_once() {
        let (io, _raw) = tokio::io::duplex(1024);
        let (r, w) = tokio::io::split(io);
        let session = YamuxSession::new(r, w, YamuxRole::Client);
        session
            .shared
            .go_away_received
            .store(true, Ordering::Release);
        let refused = session.open_stream().await;
        assert!(matches!(refused, Err(YamuxError::GoAway(_))));
        assert!(session.is_closed());
        session.close().await;
    }

    #[tokio::test]
    async fn yamux_open_stream_rechecks_go_away_and_closed_after_reserve() {
        // GoAway received while parked.
        {
            let (cli_io, mut raw) = tokio::io::duplex(256);
            let (cr, cw) = tokio::io::split(cli_io);
            let client = Arc::new(YamuxSession::new(cr, cw, YamuxRole::Client));
            let _fill = saturate(&client).await;
            let c2 = Arc::clone(&client);
            let opener = tokio::spawn(async move { c2.open_stream().await.map(|s| s.id()) });
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(
                !opener.is_finished(),
                "open_stream must park on a full queue"
            );
            raw.write_all(&go_away_header(0)).await.unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                while !client.go_away_received() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .expect("GoAway not observed");
            let drain = tokio::spawn(async move {
                let mut sink = vec![0u8; 4096];
                while raw.read(&mut sink).await.map(|n| n > 0).unwrap_or(false) {}
            });
            let res = tokio::time::timeout(Duration::from_secs(2), opener)
                .await
                .expect("parked open_stream never resolved")
                .unwrap();
            assert!(
                matches!(res, Err(YamuxError::GoAway(_))),
                "open_stream after GoAway must fail, got {res:?}"
            );
            client.close().await;
            drain.abort();
        }
        // Remote half-closed (session closed) while parked.
        {
            let (cli_io, mut raw) = tokio::io::duplex(256);
            let (cr, cw) = tokio::io::split(cli_io);
            let client = Arc::new(YamuxSession::new(cr, cw, YamuxRole::Client));
            let _fill = saturate(&client).await;
            let c2 = Arc::clone(&client);
            let opener = tokio::spawn(async move { c2.open_stream().await.map(|s| s.id()) });
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(!opener.is_finished());
            raw.shutdown().await.unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                while !client.is_closed() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .expect("remote EOF did not close the session");
            let drain = tokio::spawn(async move {
                let mut sink = vec![0u8; 4096];
                while raw.read(&mut sink).await.map(|n| n > 0).unwrap_or(false) {}
            });
            let res = tokio::time::timeout(Duration::from_secs(2), opener)
                .await
                .expect("parked open_stream never resolved")
                .unwrap();
            assert!(
                matches!(res, Err(YamuxError::Closed)),
                "open_stream on a closed session must fail, got {res:?}"
            );
            assert!(
                client.active_streams() <= 1,
                "no stream may be inserted into a closed session"
            );
            client.close().await;
            drain.abort();
        }
    }

    /// Carry-over: the outbound side enforces the `256`-stream cap.
    #[tokio::test]
    async fn yamux_outbound_stream_cap_is_256() {
        let (cli_io, mut raw) = tokio::io::duplex(1024 * 1024);
        let (cr, cw) = tokio::io::split(cli_io);
        let client = YamuxSession::new(cr, cw, YamuxRole::Client);
        let drain = tokio::spawn(async move {
            let mut sink = vec![0u8; 4096];
            while raw.read(&mut sink).await.map(|n| n > 0).unwrap_or(false) {}
        });
        let mut held = Vec::with_capacity(MAX_ACTIVE_STREAMS);
        for i in 0..MAX_ACTIVE_STREAMS {
            let s = client.open_stream().await.expect("open within cap");
            assert_eq!(
                s.id(),
                (i as u32) * 2 + 1,
                "client stream ids are odd and sequential"
            );
            held.push(s);
        }
        assert!(matches!(
            client.open_stream().await,
            Err(YamuxError::TooManyStreams)
        ));
        drop(held);
        client.close().await;
        drain.abort();
    }

    /// Carry-over: a `poll_write` that parks on a full data queue must give its reserved send
    /// window back, or a stream writing exactly one full window stalls forever (the raw remote
    /// here never grants more window).
    #[tokio::test]
    async fn yamux_send_window_is_restored_when_write_parks() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (cli_io, mut raw) = tokio::io::duplex(256);
            let (cr, cw) = tokio::io::split(cli_io);
            let client = Arc::new(YamuxSession::new(cr, cw, YamuxRole::Client));
            let mut s = client.open_stream().await.unwrap();
            let sid = s.id();
            let payload: Vec<u8> = (0..INITIAL_WINDOW_SIZE as usize)
                .map(|i| (i * 7 + 1) as u8)
                .collect();
            let expected = payload.clone();
            let writer = tokio::spawn(async move {
                for chunk in payload.chunks(64) {
                    s.write_all(chunk).await.expect("write within the window");
                }
                s
            });
            // Hold the remote until the queue is full so parked writes definitely occur.
            tokio::time::timeout(Duration::from_secs(2), async {
                while client.shared.data_tx.capacity() > 0 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .expect("data_tx did not saturate");
            let mut got = Vec::with_capacity(expected.len());
            while got.len() < expected.len() {
                let mut hdr = [0u8; 12];
                raw.read_exact(&mut hdr).await.unwrap();
                let len = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
                let fsid = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
                if hdr[1] == TYPE_DATA && len > 0 {
                    let mut body = vec![0u8; len];
                    raw.read_exact(&mut body).await.unwrap();
                    assert_eq!(fsid, sid);
                    got.extend_from_slice(&body);
                }
            }
            assert_eq!(got, expected);
            let _s = writer.await.unwrap();
            client.close().await;
        })
        .await
        .expect("full-window write stalled: send window leaked while parked");
    }

    /// Carry-over: a remote that half-closes its write side (EOF) while never reading ends the
    /// session: `accept_stream` returns `None` and the session reports closed.
    #[tokio::test]
    async fn yamux_half_closed_stalled_remote_ends_session() {
        let (srv_io, mut raw) = tokio::io::duplex(64);
        let (sr, sw) = tokio::io::split(srv_io);
        let server = YamuxSession::new(sr, sw, YamuxRole::Server);
        raw.shutdown().await.unwrap(); // half-close; `raw` never reads
        let accepted = tokio::time::timeout(Duration::from_secs(2), server.accept_stream())
            .await
            .expect("accept_stream hung on a half-closed remote");
        assert!(accepted.is_none());
        assert!(server.is_closed());
        server.close().await;
        assert!(
            server.writer_task.is_finished() || {
                tokio::time::sleep(Duration::from_millis(20)).await;
                server.writer_task.is_finished()
            }
        );
    }

    /// Whatever there is always more of, the rest goes out as well: neither streams that are read all
    /// the time nor a remote that pings without end hold up answers, grants or data.
    #[tokio::test]
    async fn yamux_nothing_waits_for_the_rest_to_run_dry() {
        // One frame at a time.
        let (io, mut raw) = tokio::io::duplex(12);
        let (r, w) = tokio::io::split(io);
        let session = YamuxSession::new(r, w, YamuxRole::Client);
        let mut stream = session.open_stream().await.unwrap();
        let writing =
            tokio::spawn(async move { while stream.write_all(&[7; 64]).await.is_ok() {} });
        let mut sent = Vec::new();
        for _ in 0..200 {
            // More streams than frames in which an answer has to go out.
            for id in 0..8 {
                session.shared.queue_window_grant(id * 2 + 1, 1);
            }
            let pong = || YamuxFrame {
                frame_type: TYPE_PING,
                flags: FLAG_ACK,
                stream_id: 0,
                length: 0,
                payload: Vec::new(),
            };
            while session.shared.send_ctrl(pong()) {}
            sent.push(raw_read(&mut raw).await.0);
        }
        let kinds =
            |of: &[u8]| [TYPE_WINDOW_UPDATE, TYPE_PING, TYPE_DATA].map(|kind| of.contains(&kind));
        let begun = &sent[20..];
        for some in begun.windows(DATA_TURN as usize) {
            assert_eq!(kinds(some), [true; 3], "{sent:?}");
        }
        for few in begun.windows(4) {
            assert_eq!(kinds(few)[..2], [true; 2], "{sent:?}");
        }
        session.close().await;
        writing.await.unwrap();
    }

    /// Many streams may be read while a frame is on its way. That leaves the control queue alone, which
    /// has to have room for the answer to a ping, or the session ends.
    #[tokio::test]
    async fn yamux_grants_take_no_room_from_the_answers() {
        let (io, mut raw) = tokio::io::duplex(12);
        let (r, w) = tokio::io::split(io);
        let session = YamuxSession::new(r, w, YamuxRole::Server);
        let streams = 4 * CTRL_QUEUE_CAP as u32;
        for id in 0..streams {
            if id == streams / 2 {
                // Now the writer waits for us and takes nothing more.
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            session.shared.queue_window_grant(id * 2 + 1, 5);
        }
        raw_frame(&mut raw, TYPE_PING, FLAG_SYN, 0, &[]).await;
        let (mut granted, mut answered) = (0, false);
        while granted < 5 * streams || !answered {
            let mut frame = [0; 12];
            let read = tokio::time::timeout(Duration::from_secs(2), raw.read_exact(&mut frame));
            read.await.expect("a frame is missing").unwrap();
            match frame[1] {
                TYPE_WINDOW_UPDATE => granted += u32::from(frame[11]),
                TYPE_PING => answered |= frame[3] == FLAG_ACK as u8,
                other => panic!("{other}"),
            }
        }
        assert!(!session.is_closed());
        session.close().await;
    }

    /// Carry-over: a `WindowUpdate` grant produced while the control queue is full is coalesced
    /// and delivered once the writer drains, never dropped.
    #[tokio::test]
    async fn yamux_window_grant_is_lossless_when_control_queue_full() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (srv_io, mut raw) = tokio::io::duplex(64);
            let (sr, sw) = tokio::io::split(srv_io);
            let server = YamuxSession::new(sr, sw, YamuxRole::Server);
            // Remote opens stream 1 (the ACK fits in the empty control queue).
            let syn = YamuxFrame {
                frame_type: TYPE_WINDOW_UPDATE,
                flags: FLAG_SYN,
                stream_id: 1,
                length: 0,
                payload: Vec::new(),
            };
            raw.write_all(&syn.encode_header()).await.unwrap();
            let mut s = server.accept_stream().await.expect("stream 1");
            // Saturate the control queue while the remote reads nothing. First let the writer
            // pop frames until it is parked writing into the full 64-byte pipe, so it cannot
            // free any queue slot later; then fill every remaining slot.
            let mut fillers = 0u32;
            for _ in 0..16 {
                let _ = server.shared.ctrl_tx.try_send(YamuxFrame {
                    frame_type: TYPE_PING,
                    flags: FLAG_ACK,
                    stream_id: 0,
                    length: fillers,
                    payload: Vec::new(),
                });
                fillers += 1;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
            while server
                .shared
                .ctrl_tx
                .try_send(YamuxFrame {
                    frame_type: TYPE_PING,
                    flags: FLAG_ACK,
                    stream_id: 0,
                    length: fillers,
                    payload: Vec::new(),
                })
                .is_ok()
            {
                fillers += 1;
            }
            assert_eq!(server.shared.ctrl_tx.capacity(), 0);
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(
                server.shared.ctrl_tx.capacity(),
                0,
                "the parked writer must not free control slots"
            );
            // Remote sends one threshold's worth of data; reading it produces a grant.
            let data = vec![0x7bu8; WINDOW_UPDATE_THRESHOLD as usize];
            let hdr = YamuxFrame {
                frame_type: TYPE_DATA,
                flags: 0,
                stream_id: 1,
                length: data.len() as u32,
                payload: Vec::new(),
            }
            .encode_header();
            let (mut raw_r, mut raw_w) = tokio::io::split(raw);
            let feeder = tokio::spawn(async move {
                raw_w.write_all(&hdr).await.unwrap();
                raw_w.write_all(&data).await.unwrap();
                raw_w
            });
            let mut buf = vec![0u8; WINDOW_UPDATE_THRESHOLD as usize];
            s.read_exact(&mut buf).await.unwrap();
            let _raw_w = feeder.await.unwrap();
            assert!(
                server
                    .shared
                    .pending_grants
                    .lock()
                    .get(&1)
                    .copied()
                    .unwrap_or(0)
                    >= WINDOW_UPDATE_THRESHOLD,
                "a grant produced while the control queue is full must be parked, not dropped"
            );
            // Now drain the remote side and look for the stream-1 grant.
            let mut granted = 0u32;
            while granted < WINDOW_UPDATE_THRESHOLD {
                let mut fh = [0u8; 12];
                raw_r.read_exact(&mut fh).await.unwrap();
                let flags = u16::from_be_bytes([fh[2], fh[3]]);
                let fsid = u32::from_be_bytes([fh[4], fh[5], fh[6], fh[7]]);
                let len = u32::from_be_bytes([fh[8], fh[9], fh[10], fh[11]]);
                if fh[1] == TYPE_DATA && len > 0 {
                    let mut skip = vec![0u8; len as usize];
                    raw_r.read_exact(&mut skip).await.unwrap();
                }
                if fh[1] == TYPE_WINDOW_UPDATE && fsid == 1 && flags & (FLAG_SYN | FLAG_ACK) == 0 {
                    granted = granted.saturating_add(len);
                }
            }
            assert!(granted >= WINDOW_UPDATE_THRESHOLD);
            assert!(server.shared.pending_grants.lock().is_empty());
            drop(s);
            server.close().await;
        })
        .await
        .expect("WindowUpdate grant was dropped while the control queue was full");
    }

    /// Carry-over: dropping a stream on a thread without a Tokio runtime while the data queue is
    /// full must neither panic nor lose its `FIN`.
    #[test]
    fn yamux_drop_outside_runtime_defers_fin_without_panic() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (client, mut raw, victim, victim_id, fill) = rt.block_on(async {
            let (cli_io, raw) = tokio::io::duplex(256);
            let (cr, cw) = tokio::io::split(cli_io);
            let client = Arc::new(YamuxSession::new(cr, cw, YamuxRole::Client));
            let victim = client.open_stream().await.unwrap();
            let victim_id = victim.id();
            let fill = saturate(&client).await;
            assert_eq!(client.shared.data_tx.capacity(), 0);
            (client, raw, victim, victim_id, fill)
        });
        std::thread::spawn(move || {
            assert!(tokio::runtime::Handle::try_current().is_err());
            drop(victim);
        })
        .join()
        .expect("dropping a YamuxStream outside a Tokio runtime panicked");
        assert!(
            client.shared.deferred_fins.lock().contains(&victim_id),
            "full-queue FIN must be parked in the deferred FIFO"
        );
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let mut hdr = [0u8; 12];
                    raw.read_exact(&mut hdr).await.unwrap();
                    let flags = u16::from_be_bytes([hdr[2], hdr[3]]);
                    let sid = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
                    let len = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
                    if hdr[1] == TYPE_DATA && len > 0 {
                        let mut skip = vec![0u8; len as usize];
                        raw.read_exact(&mut skip).await.unwrap();
                    }
                    if sid == victim_id && flags & FLAG_FIN != 0 {
                        break;
                    }
                }
            })
            .await
            .expect("FIN of the stream dropped outside the runtime never reached the wire");
            // The filling stream stayed alive the whole time (still writing, or held in the
            // un-awaited task output), so no other `Drop` could have flushed the parked FIN:
            // only the writer's drain moved it.
            client.close().await;
            drop(fill);
        });
    }
}
