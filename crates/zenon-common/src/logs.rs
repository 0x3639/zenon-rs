//! Zero-`unsafe` bounded-channel logger (`ChannelLogger`) that writes the lines of go-zenon-v1's
//! logger (`internal/common/logger.go`), and per-instance test [`LogSink`] / [`SaveLogs`].
//!
//! Replaces `tracing` and `tracing-subscriber` with a `std::sync::mpsc` channel for `4,096` lines
//! drained by one background OS thread.

#![forbid(unsafe_code)]

use std::backtrace::{Backtrace, BacktraceStatus};
use std::cell::RefCell;
use std::fmt::{self, Write as FmtWrite};
use std::io::{self, BufWriter, Write};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, OnceLock};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant, SystemTime};

use crate::errors::{format_panic_payload, Expecter};
use crate::go_fmt::{go_duration, go_float, go_quote, go_trim_space};
use crate::letter_case::to_lower;
use crate::panics;
use crate::sync::Mutex;
use crate::time::{system_time_to_unix_secs, unix_secs_to_system_time, Clock, RealClock};

/// Per-subsystem target names mirroring Go's `common.*Logger` module tags.
pub mod targets {
    pub const CHAIN: &str = "zenon::chain";
    pub const CONSENSUS: &str = "zenon::consensus";
    pub const NODE: &str = "zenon::node";
    pub const P2P: &str = "zenon::p2p";
    pub const PILLAR: &str = "zenon::pillar";
    pub const PROTOCOL: &str = "zenon::handler";
    pub const FETCHER: &str = "zenon::handler::fetcher";
    pub const DOWNLOADER: &str = "zenon::handler::downloader";
    pub const RPC: &str = "zenon::rpc";
    pub const VERIFIER: &str = "zenon::verifier";
    pub const ZENON: &str = "zenon::zenon";
    pub const VM: &str = "zenon::vm";
    pub const SUPERVISOR: &str = "zenon::supervisor";
    pub const EMBEDDED: &str = "zenon::embedded";
    pub const WALLET: &str = "zenon::wallet";
}

/// How many lines wait for the output at most, without those for which somebody waits.
pub const CHANNEL_LOGGER_CAPACITY: usize = 4_096;
/// How much text finds a place beyond that.
const TEXT_CAPACITY: usize = 256;

const LOG_BUFFER_CAPACITY: usize = 64 * 1024;
const PERIODIC_FLUSH_INTERVAL: Duration = Duration::from_millis(250);
/// How long anybody waits at most until a line is written.
const WAIT_LIMIT: Duration = Duration::from_secs(2);

/// Severity level ordered from lowest (`Debug`) to highest (`Crit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Level {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
    Crit = 4,
}

impl Level {
    pub const DEBUG: Self = Self::Debug;
    pub const INFO: Self = Self::Info;
    pub const WARN: Self = Self::Warn;
    pub const ERROR: Self = Self::Error;
    pub const CRIT: Self = Self::Crit;

    /// The name of the level in a log line (`LogLevel.String`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Crit => "crit",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The level that `LogLevel` or `--loglevel` names (`parseNodeLogLevel`). Any other name is
/// [`Level::INFO`], without an error.
pub fn parse_log_level(name: &str) -> Level {
    let name = to_lower(name);
    match go_trim_space(name.as_bytes()) {
        b"crit" | b"critical" => Level::CRIT,
        b"error" | b"err" => Level::ERROR,
        b"warn" | b"warning" => Level::WARN,
        b"debug" | b"trace" => Level::DEBUG,
        _ => Level::INFO,
    }
}

/// The time at the start of a log line, in UTC and with microseconds.
pub fn format_log_time(t: SystemTime) -> String {
    let unix_secs = system_time_to_unix_secs(t);
    let micros = t
        .duration_since(unix_secs_to_system_time(unix_secs))
        .map_or(0, |rest| rest.subsec_micros());
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant civil calendar conversion from days since 1970-01-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{micros:06}Z")
}

/// A value or message as the logger of go-zenon-v1 writes it (`appendLogValue`). Text from a peer or
/// the configuration cannot start a line or send anything to the terminal.
pub fn format_log_value(value: &str) -> String {
    let plain = |b| matches!(b, b'!'..=b'~') && !matches!(b, b'"' | b'=' | b'\\');
    if !value.is_empty() && value.bytes().all(plain) {
        value.to_owned()
    } else {
        go_quote(value)
    }
}

/// The name of a value in a log line (`appendLogKey`). Unlike in a value, a backslash is no reason
/// to quote it.
fn format_log_key(key: &str) -> String {
    let plain = |b| matches!(b, b'!'..=b'~') && !matches!(b, b'"' | b'=');
    if key.is_empty() {
        "EMPTY_KEY".to_owned()
    } else if key.bytes().all(plain) {
        key.to_owned()
    } else {
        go_quote(key)
    }
}

/// Formats a complete log line (`<time> level=... msg=... key=val\n`). Go's `MISSING_VALUE` has no
/// counterpart: a key without a value does not compile.
pub fn format_log_line(
    timestamp: SystemTime,
    level: Level,
    msg: &str,
    fields: &[(String, String)],
) -> String {
    let mut line = format!(
        "{} level={level} msg={}",
        format_log_time(timestamp),
        format_log_value(msg)
    );
    for (k, v) in fields {
        let _ = write!(line, " {}={}", format_log_key(k), format_log_value(v));
    }
    line.push('\n');
    line
}

/// Structured log event delivered to [`LogSink`] implementations and formatted by [`ChannelLogger`].
#[derive(Debug, Clone)]
pub struct LogRecord {
    pub timestamp: SystemTime,
    pub level: Level,
    pub target: &'static str,
    pub message: String,
    pub fields: Vec<(String, String)>,
}

impl LogRecord {
    /// Renders this record as a single log line (including trailing `\n`).
    #[must_use]
    pub fn format_line(&self) -> String {
        format_log_line(self.timestamp, self.level, &self.message, &self.fields)
    }
}

/// Per-instance log event observer (used in tests and embedded hosts without global subscribers).
pub trait LogSink: Send + Sync {
    fn on_record(&self, record: &LogRecord);
}

/// What the background thread writes.
#[derive(Clone)]
enum Entry {
    Record(LogRecord),
    /// Text that is no log line.
    Text(Vec<u8>),
}

impl Entry {
    /// For an entry that the background thread cannot write any more.
    fn write_to_stderr(&self) {
        let _ = match self {
            Self::Record(record) => io::stderr().write_all(record.format_line().as_bytes()),
            Self::Text(text) => io::stderr().write_all(text),
        };
    }
}

struct LogMsg {
    entry: Entry,
    /// Is told as soon as `entry` and everything before it is written.
    written: Option<SyncSender<()>>,
}

/// Zero-`unsafe` background logger over a `std::sync::mpsc` channel.
///
/// - No line waits for the output, so that nobody who reads it slowly or not at all holds up the
///   node. Beyond [`CHANNEL_LOGGER_CAPACITY`] lines are lost and counted in
///   [`ChannelLogger::dropped_count`]. In go-zenon-v1 an error waits as long as it takes, but it
///   hardly logs one for what a stranger sends.
/// - Text of [`Stderr`] does not wait either, but has `TEXT_CAPACITY` places more, so that no
///   flood of lines displaces what the program has to say.
/// - `Crit` is the exception, for the failure that ends a node: it always finds a place and waits
///   until it is written, but at most 2 s.
/// - Lines are flushed every 250 ms, and when somebody waits.
/// - `Drop` flushes pending events.
pub struct ChannelLogger {
    min_level: AtomicU8,
    clock: Arc<dyn Clock>,
    tx: Sender<LogMsg>,
    /// The background thread.
    thread: ThreadId,
    /// It has panicked and said so.
    has_panicked: AtomicBool,
    /// How many lines are in the channel for which nobody waits.
    queued: Arc<AtomicUsize>,
    dropped: AtomicU64,
}

/// What the background thread writes to.
struct Output {
    writer: Option<BufWriter<Box<dyn Write + Send>>>,
    sinks: Vec<Arc<dyn LogSink>>,
    last_flush: Instant,
}

impl Output {
    fn write(&mut self, entry: &Entry) {
        let line;
        let bytes = match entry {
            Entry::Record(record) => {
                for sink in &self.sinks {
                    sink.on_record(record);
                }
                line = record.format_line();
                line.as_bytes()
            }
            Entry::Text(text) => text,
        };
        if let Some(writer) = &mut self.writer {
            // Nobody is left to tell about a stderr that is closed.
            let _ = writer.write_all(bytes);
        }
    }

    fn flush(&mut self) {
        if let Some(writer) = &mut self.writer {
            let _ = writer.flush();
        }
        self.last_flush = Instant::now();
    }

    fn run(mut self, rx: &mpsc::Receiver<LogMsg>, queued: &AtomicUsize) {
        loop {
            let left = PERIODIC_FLUSH_INTERVAL.saturating_sub(self.last_flush.elapsed());
            match rx.recv_timeout(left) {
                Ok(LogMsg { entry, written }) => {
                    self.write(&entry);
                    if let Some(written) = written {
                        self.flush();
                        let _ = written.send(());
                        continue;
                    }
                    queued.fetch_sub(1, Ordering::Relaxed);
                    if self.last_flush.elapsed() >= PERIODIC_FLUSH_INTERVAL {
                        self.flush();
                    }
                }
                Err(RecvTimeoutError::Timeout) => self.flush(),
                Err(RecvTimeoutError::Disconnected) => {
                    self.flush();
                    return;
                }
            }
        }
    }
}

impl ChannelLogger {
    /// Creates a logger that writes its lines to `writer`.
    pub fn with_writer(
        min_level: Level,
        clock: Arc<dyn Clock>,
        writer: impl Write + Send + 'static,
    ) -> Arc<Self> {
        Self::spawn(min_level, clock, Some(Box::new(writer)), Vec::new())
    }

    /// Creates an in-memory logger delivering records solely to `sink` with a custom `clock`.
    pub fn with_sink(min_level: Level, clock: Arc<dyn Clock>, sink: Arc<dyn LogSink>) -> Arc<Self> {
        Self::spawn(min_level, clock, None, vec![sink])
    }

    /// Creates an in-memory logger fanning out every record to multiple `sinks`.
    pub fn with_sinks(
        min_level: Level,
        clock: Arc<dyn Clock>,
        sinks: Vec<Arc<dyn LogSink>>,
    ) -> Arc<Self> {
        Self::spawn(min_level, clock, None, sinks)
    }

    fn spawn(
        min_level: Level,
        clock: Arc<dyn Clock>,
        writer: Option<Box<dyn Write + Send>>,
        sinks: Vec<Arc<dyn LogSink>>,
    ) -> Arc<Self> {
        let (tx, rx) = mpsc::channel::<LogMsg>();
        let output = Output {
            writer: writer.map(|writer| BufWriter::with_capacity(LOG_BUFFER_CAPACITY, writer)),
            sinks,
            last_flush: Instant::now(),
        };
        let queued = Arc::new(AtomicUsize::new(0));
        let left = Arc::clone(&queued);
        let thread = thread::Builder::new()
            .name("zenon-logger".to_owned())
            .spawn(move || output.run(&rx, &left))
            .expect("spawn zenon-logger thread");

        Arc::new(Self {
            min_level: AtomicU8::new(min_level as u8),
            clock,
            tx,
            thread: thread.thread().id(),
            has_panicked: AtomicBool::new(false),
            queued,
            dropped: AtomicU64::new(0),
        })
    }

    /// Reports whether events at `level` are recorded.
    #[inline]
    #[must_use]
    pub fn records(&self, level: Level) -> bool {
        level as u8 >= self.min_level.load(Ordering::Relaxed)
    }

    /// Changes the least severe level that is recorded (`RingLogger.SetLevel`).
    pub fn set_min_level(&self, level: Level) {
        self.min_level.store(level as u8, Ordering::Relaxed);
    }

    /// Returns how many records found no place in the channel and are lost (`Dropped`).
    #[inline]
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Submits a log record to the channel. Only `CRIT` waits until it is written, and not for
    /// long.
    pub fn log(
        &self,
        level: Level,
        target: &'static str,
        message: impl Into<String>,
        fields: Vec<(String, String)>,
    ) {
        if self.records(level) {
            let record = self.record(level, target, message.into(), fields);
            self.send(record, level == Level::CRIT);
        }
    }

    fn record(
        &self,
        level: Level,
        target: &'static str,
        message: String,
        fields: Vec<(String, String)>,
    ) -> Entry {
        Entry::Record(LogRecord {
            timestamp: self.clock.now(),
            level,
            target,
            message,
            fields,
        })
    }

    /// Submits `entry`. Who does `wait` always finds a place, and returns when everything up to
    /// `entry` is written or [`WAIT_LIMIT`] is over. Text that finds none is not counted: it is no
    /// record.
    fn send(&self, entry: Entry, wait: bool) {
        // The background thread is there as long as `self`, unless it has panicked. Then only what
        // somebody waits for is written, which is why the process ends. That may keep the thread in
        // the hook of the panic, so nobody waits for it once its own line is written.
        if wait {
            if thread::current().id() == self.thread {
                entry.write_to_stderr();
                return self.has_panicked.store(true, Ordering::Release);
            }
            if self.has_panicked.load(Ordering::Acquire) {
                return entry.write_to_stderr();
            }
            let (tx, written) = mpsc::sync_channel(1);
            let _ = self.tx.send(LogMsg {
                entry: entry.clone(),
                written: Some(tx),
            });
            let is_lost = match written.recv_timeout(WAIT_LIMIT) {
                Ok(()) => false,
                Err(RecvTimeoutError::Timeout) => self.has_panicked.load(Ordering::Acquire),
                Err(RecvTimeoutError::Disconnected) => true,
            };
            if is_lost {
                entry.write_to_stderr();
            }
            return;
        }
        let is_record = matches!(entry, Entry::Record(_));
        let places = CHANNEL_LOGGER_CAPACITY + if is_record { 0 } else { TEXT_CAPACITY };
        if self.queued.fetch_add(1, Ordering::Relaxed) < places {
            let _ = self.tx.send(LogMsg {
                entry,
                written: None,
            });
        } else {
            self.queued.fetch_sub(1, Ordering::Relaxed);
            self.dropped
                .fetch_add(u64::from(is_record), Ordering::Relaxed);
        }
    }

    /// Waits until all previously submitted records have been written and flushed, but not forever
    /// if nobody reads them.
    pub fn flush(&self) {
        self.flush_with("");
    }

    /// Like [`Self::flush`], with `last` after the records.
    fn flush_with(&self, last: &str) {
        self.send(Entry::Text(last.into()), true);
    }
}

impl Drop for ChannelLogger {
    fn drop(&mut self) {
        // The background thread ends when nobody can send to it any more.
        self.flush();
    }
}

static GLOBAL_LOGGER: OnceLock<Arc<ChannelLogger>> = OnceLock::new();
static NEXT_SCOPE_ID: AtomicU64 = AtomicU64::new(1);

type ScopedFrame = (u64, Vec<(String, String)>);

thread_local! {
    static SCOPED_LOGGER: RefCell<Option<Arc<ChannelLogger>>> = const { RefCell::new(None) };
    static SCOPED_FIELDS: RefCell<Vec<ScopedFrame>> = const { RefCell::new(Vec::new()) };
}

/// Thread-local (`!Send`, `!Sync`) RAII logging context attaching inherited structured fields
/// (e.g. `module`, `contract`) to every log emitted on the current thread while the guard is alive.
///
/// Each scope carries a unique monotonic ID so non-LIFO drop ordering removes only its own frame
/// and never truncates or corrupts another live scope.
pub struct LogScope {
    id: u64,
    _not_send: PhantomData<*const ()>,
}

impl LogScope {
    /// Pushes a new structured field scope onto the current thread's context stack.
    #[must_use]
    pub fn enter(fields: &[(&str, &str)]) -> Self {
        let id = NEXT_SCOPE_ID.fetch_add(1, Ordering::Relaxed);
        let owned: Vec<(String, String)> = fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        SCOPED_FIELDS.with(|cell| {
            cell.borrow_mut().push((id, owned));
        });
        Self {
            id,
            _not_send: PhantomData,
        }
    }

    /// Records or updates a structured field on this scope (matching `span.record(...)`).
    pub fn record(&self, key: &str, value: impl fmt::Display) {
        let val = value.to_string();
        SCOPED_FIELDS.with(|cell| {
            let mut stack = cell.borrow_mut();
            if let Some((_, frame)) = stack.iter_mut().find(|(fid, _)| *fid == self.id) {
                if let Some(entry) = frame.iter_mut().find(|(k, _)| k == key) {
                    entry.1 = val;
                } else {
                    frame.push((key.to_owned(), val));
                }
            }
        });
    }
}

impl Drop for LogScope {
    fn drop(&mut self) {
        SCOPED_FIELDS.with(|cell| {
            let mut stack = cell.borrow_mut();
            stack.retain(|(fid, _)| *fid != self.id);
        });
    }
}

/// Runs `f` with inherited context fields active on the current thread.
pub fn with_log_fields<F, R>(fields: &[(&str, &str)], f: F) -> R
where
    F: FnOnce() -> R,
{
    let _scope = LogScope::enter(fields);
    f()
}

/// A value that go-zenon-v1 writes in another way than Rust (`appendAnyValue`, `fmt.Sprint`).
pub trait LogValue {
    fn log_text(&self) -> String;
}

impl LogValue for f64 {
    fn log_text(&self) -> String {
        go_float(*self)
    }
}

impl LogValue for f32 {
    fn log_text(&self) -> String {
        go_float(*self)
    }
}

impl LogValue for Duration {
    fn log_text(&self) -> String {
        go_duration(*self)
    }
}

impl<T: fmt::Display> LogValue for Option<T> {
    fn log_text(&self) -> String {
        self.as_ref().map_or_else(|| "null".into(), T::to_string)
    }
}

impl<T: fmt::Display> LogValue for [T] {
    fn log_text(&self) -> String {
        let items: Vec<String> = self.iter().map(T::to_string).collect();
        format!("[{}]", items.join(" "))
    }
}

impl<T: fmt::Display, const N: usize> LogValue for [T; N] {
    fn log_text(&self) -> String {
        self.as_slice().log_text()
    }
}

impl<T: fmt::Display> LogValue for Vec<T> {
    fn log_text(&self) -> String {
        self.as_slice().log_text()
    }
}

impl LogValue for str {
    fn log_text(&self) -> String {
        self.to_owned()
    }
}

impl LogValue for String {
    fn log_text(&self) -> String {
        self.clone()
    }
}

impl<T: LogValue + ?Sized> LogValue for &T {
    fn log_text(&self) -> String {
        T::log_text(self)
    }
}

/// Selects [`LogValue`] for a `&&LogFmtWrap(&value)` that has it, and else the `Display` or the
/// `Debug` form.
#[doc(hidden)]
pub struct LogFmtWrap<T>(pub T);

#[doc(hidden)]
pub trait FormatLogValue {
    fn fmt_log_val(&self) -> String;
    fn debug_log_val(&self) -> String;
}

impl<T: LogValue + ?Sized> FormatLogValue for &LogFmtWrap<&T> {
    fn fmt_log_val(&self) -> String {
        self.0.log_text()
    }

    fn debug_log_val(&self) -> String {
        self.0.log_text()
    }
}

#[doc(hidden)]
pub trait FormatLogDisplay {
    fn fmt_log_val(&self) -> String;
}

impl<T: fmt::Display> FormatLogDisplay for LogFmtWrap<T> {
    fn fmt_log_val(&self) -> String {
        self.0.to_string()
    }
}

#[doc(hidden)]
pub trait FormatLogDebug {
    fn debug_log_val(&self) -> String;
}

impl<T: fmt::Debug> FormatLogDebug for LogFmtWrap<T> {
    fn debug_log_val(&self) -> String {
        format!("{:?}", self.0)
    }
}

/// The logger of the process. It says little until [`init_logging`] knows the level.
fn global_logger() -> &'static Arc<ChannelLogger> {
    GLOBAL_LOGGER
        .get_or_init(|| ChannelLogger::with_writer(Level::CRIT, Arc::new(RealClock), io::stderr()))
}

/// Makes the process log to stderr, from the level that the configuration names. A later call only
/// changes the level.
pub fn init_logging(level: &str) {
    global_logger().set_min_level(parse_log_level(level));
}

/// Writes `last` to stderr after everything logged so far, and waits until that is done, but not
/// forever if nobody reads it. A process that ends does not do it by itself.
pub fn flush_logging(last: &str) {
    if !last.is_empty() || GLOBAL_LOGGER.get().is_some() {
        global_logger().flush_with(last);
    }
}

/// Stderr for what is no log. Its text keeps its place between the log lines and waits no more than
/// they do, except in `flush`. The logger keeps [`io::stderr`] locked while nobody reads it, so
/// nothing else in the process may write there.
pub struct Stderr;

impl Write for Stderr {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        global_logger().send(Entry::Text(bytes.into()), false);
        Ok(bytes.len())
    }

    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> io::Result<()> {
        self.write_all(args.to_string().as_bytes())
    }

    fn flush(&mut self) -> io::Result<()> {
        flush_logging("");
        Ok(())
    }
}

/// Makes every panic a line of the log, which the hook of Rust would write to stderr itself.
///
/// One that nobody recovers ([`panics::recover`]) goes to `unrecovered` first, with a text that says
/// what it was and where, and with what writes its line, of level `crit`. That wants to know whether
/// it is the first one. The line of the first one has a backtrace. It may end the process, and so
/// does one on the main thread, so these lines wait until they are written. All other panics don't
/// wait: whoever can cause one that is recovered must not hold up the node with it.
///
/// `unrecovered` runs on the thread that panics, whatever that was doing. It must not panic itself,
/// which would end the process at once, nor take a lock under which anything can panic.
///
/// Panics, without a change to the hook, if the log gets no thread. The hook would do so in the
/// middle of a panic.
pub fn log_panics(unrecovered: impl Fn(&str, &dyn Fn(bool)) + Send + Sync + 'static) {
    global_logger();
    std::panic::set_hook(Box::new(move |panic| {
        let thread = thread::current();
        let reason = format_panic_payload(panic.payload());
        let at = panic.location().map(ToString::to_string);
        let write = |level: Level, wait: bool, backtrace: Backtrace| {
            let mut fields = vec![
                ("thread", thread.name().unwrap_or_default().to_owned()),
                ("reason", reason.clone()),
            ];
            fields.extend(at.clone().map(|at| ("at", at)));
            if backtrace.status() == BacktraceStatus::Captured {
                fields.push(("backtrace", backtrace.to_string()));
            }
            let fields = fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
            let logger = global_logger();
            if logger.records(level) {
                let line = logger.record(level, targets::ZENON, "panic".into(), fields);
                logger.send(line, wait);
            }
        };
        if panics::is_recovered() {
            return write(Level::ERROR, false, Backtrace::capture());
        }
        let why = match &at {
            Some(at) => format!("panic: {reason} (at {at})"),
            None => format!("panic: {reason}"),
        };
        unrecovered(&why, &|is_first| {
            let backtrace = if is_first {
                Backtrace::force_capture()
            } else {
                Backtrace::capture()
            };
            let wait = is_first || thread.name() == Some("main");
            write(Level::CRIT, wait, backtrace);
        });
    }));
}

/// Runs `f` with `logger` active on the current thread (parallel-test safe; touches no globals).
pub fn with_logger<F, R>(logger: Arc<ChannelLogger>, f: F) -> R
where
    F: FnOnce() -> R,
{
    struct ResetGuard(Option<Arc<ChannelLogger>>);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            // The logger that was used may end here and use what it finds in the cell.
            drop(SCOPED_LOGGER.with(|cell| cell.replace(self.0.take())));
        }
    }
    let prev = SCOPED_LOGGER.with(|cell| cell.borrow_mut().replace(logger));
    let _guard = ResetGuard(prev);
    f()
}

/// Returns `true` if the active thread-scoped or global logger will record events at `level`.
///
/// Checked by [`zlog!`] BEFORE evaluating or formatting any structured field expressions.
#[inline]
#[must_use]
pub fn is_enabled(level: Level) -> bool {
    SCOPED_LOGGER.with(|cell| {
        if let Some(ref logger) = *cell.borrow() {
            return logger.records(level);
        }
        GLOBAL_LOGGER
            .get()
            .map_or(level == Level::CRIT, |logger| logger.records(level))
    })
}

/// Emits a structured log record to the active thread-scoped or global [`ChannelLogger`],
/// prepending any active thread-local [`LogScope`] context fields. Only `CRIT`, after which a
/// process may end, does not need [`init_logging`].
pub fn emit(level: Level, target: &'static str, message: &str, fields: &[(&str, &str)]) {
    let maybe_logger = SCOPED_LOGGER
        .with(|cell| cell.borrow().clone())
        .or_else(|| match level {
            Level::CRIT => Some(Arc::clone(global_logger())),
            _ => GLOBAL_LOGGER.get().cloned(),
        });
    if let Some(logger) = maybe_logger {
        if !logger.records(level) {
            return;
        }
        let mut owned: Vec<(String, String)> = SCOPED_FIELDS.with(|cell| {
            let stack = cell.borrow();
            let total: usize = stack.iter().map(|(_, f)| f.len()).sum();
            let mut acc = Vec::with_capacity(total + fields.len());
            for (_, frame) in stack.iter() {
                acc.extend(frame.iter().cloned());
            }
            acc
        });
        owned.extend(
            fields
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        logger.log(level, target, message, owned);
    }
}

/// Structured logging macros targeting [`ChannelLogger`] (`zdebug!`, `zinfo!`, `zwarn!`, `zerror!`,
/// `zcrit!`).
///
/// Checks [`is_enabled`] BEFORE evaluating or formatting any field expressions, and supports
/// `k = ?v` (`Debug`), `k = %v` and `k = v` (`Display`). The first and the last write a
/// [`LogValue`] like go-zenon-v1 instead.
#[macro_export]
macro_rules! zlog {
    ($level:expr, target: $target:expr, $($rest:tt)+) => {{
        if $crate::logs::is_enabled($level) {
            $crate::zlog!(@parse $level, $target, [], $($rest)+);
        }
    }};
    ($level:expr, $fmt:literal $( , $arg:expr )* $(,)?) => {{
        if $crate::logs::is_enabled($level) {
            let msg = format!($fmt $( , $arg )*);
            $crate::logs::emit($level, module_path!(), &msg, &[]);
        }
    }};
    (@parse $level:expr, $target:expr, [$(($k:ident, $v:expr))*], $nk:ident = ?$nv:expr, $($rest:tt)+) => {
        $crate::zlog!(@parse $level, $target, [$(($k, $v))* ($nk, {
            #[allow(unused_imports)]
            use $crate::logs::{FormatLogDebug as _, FormatLogValue as _, LogFmtWrap};
            (&&LogFmtWrap(&$nv)).debug_log_val()
        })], $($rest)+)
    };
    (@parse $level:expr, $target:expr, [$(($k:ident, $v:expr))*], $nk:ident = %$nv:expr, $($rest:tt)+) => {
        $crate::zlog!(@parse $level, $target, [$(($k, $v))* ($nk, format!("{}", $nv))], $($rest)+)
    };
    (@parse $level:expr, $target:expr, [$(($k:ident, $v:expr))*], $nk:ident = $nv:expr, $($rest:tt)+) => {
        $crate::zlog!(
            @parse $level,
            $target,
            [$(($k, $v))* ($nk, {
                #[allow(unused_imports)]
                use $crate::logs::{FormatLogDisplay as _, FormatLogValue as _, LogFmtWrap};
                (&&LogFmtWrap(&$nv)).fmt_log_val()
            })],
            $($rest)+
        )
    };
    (@parse $level:expr, $target:expr, [$(($k:ident, $v:expr))*], $msg:expr $(,)?) => {{
        let fields: &[(&str, String)] = &[ $( (stringify!($k), $v) ),* ];
        let refs: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
        $crate::logs::emit($level, $target, $msg, &refs);
    }};
}

#[macro_export]
macro_rules! zdebug {
    ($($tt:tt)+) => { $crate::zlog!($crate::logs::Level::DEBUG, $($tt)+) };
}

#[macro_export]
macro_rules! zinfo {
    ($($tt:tt)+) => { $crate::zlog!($crate::logs::Level::INFO, $($tt)+) };
}

#[macro_export]
macro_rules! zwarn {
    ($($tt:tt)+) => { $crate::zlog!($crate::logs::Level::WARN, $($tt)+) };
}

#[macro_export]
macro_rules! zerror {
    ($($tt:tt)+) => { $crate::zlog!($crate::logs::Level::ERROR, $($tt)+) };
}

#[macro_export]
macro_rules! zcrit {
    ($($tt:tt)+) => { $crate::zlog!($crate::logs::Level::CRIT, $($tt)+) };
}

/// Per-instance deterministic test log sink mirroring Go's `common.SaveLogs`.
#[derive(Clone)]
pub struct SaveLogs {
    clock: Arc<dyn Clock>,
    buffer: Arc<Mutex<String>>,
    target_prefix: Option<String>,
}

/// Backwards-compatible alias for [`SaveLogs`].
pub type LogSaver = SaveLogs;

impl SaveLogs {
    /// Creates a `SaveLogs` sink capturing all targets using `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            buffer: Arc::new(Mutex::new(String::new())),
            target_prefix: None,
        }
    }

    /// What `f` returns, and all lines that it logs on this thread.
    pub fn of<R>(f: impl FnOnce() -> R) -> (R, String) {
        let clock: Arc<dyn Clock> = Arc::new(RealClock);
        let logs = Self::new(Arc::clone(&clock));
        let logger = ChannelLogger::with_sink(Level::DEBUG, clock, Arc::new(logs.clone()));
        let result = with_logger(Arc::clone(&logger), f);
        logger.flush();
        (result, logs.contents())
    }

    /// Creates a `SaveLogs` sink capturing only events whose target matches `target_prefix`.
    pub fn with_target(clock: Arc<dyn Clock>, target_prefix: impl Into<String>) -> Self {
        Self {
            clock,
            buffer: Arc::new(Mutex::new(String::new())),
            target_prefix: Some(target_prefix.into()),
        }
    }

    /// Appends a formatted log line directly, stamped with `self.clock.now()`.
    pub fn record(&self, level: Level, msg: &str, fields: &[(&str, &str)]) {
        let owned: Vec<(String, String)> = fields
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let line = format_log_line(self.clock.now(), level, msg, &owned);
        self.buffer.lock().push_str(&line);
    }

    /// Returns a snapshot of all accumulated log lines.
    pub fn contents(&self) -> String {
        self.buffer.lock().clone()
    }

    /// Returns a late-resolving [`Expecter`] over the accumulated log lines.
    pub fn expecter(&self) -> Expecter {
        let buf = Arc::clone(&self.buffer);
        Expecter::late_caller(move || Ok(buf.lock().clone()))
    }

    fn matches_target(&self, target: &str) -> bool {
        match &self.target_prefix {
            None => true,
            Some(prefix) => target == prefix || target.starts_with(&format!("{prefix}::")),
        }
    }
}

impl LogSink for SaveLogs {
    fn on_record(&self, record: &LogRecord) {
        if !self.matches_target(record.target) {
            return;
        }
        self.buffer.lock().push_str(&record.format_line());
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::time::MockClock;

    /// What the logger of go-zenon-v1 wrote (`tools/go-v1-log`).
    fn go_v1_log() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/go_v1_log.json")).unwrap()
    }

    fn pairs<'a>(vectors: &'a Value, of: &str) -> Vec<(&'a str, &'a str)> {
        let pair = |v: &'a Value| (v["of"].as_str().unwrap(), v["text"].as_str().unwrap());
        let pairs: Vec<_> = vectors[of].as_array().unwrap().iter().map(pair).collect();
        assert!(!pairs.is_empty(), "{of}");
        pairs
    }

    /// Everything that is written to it, one entry for each write, also after the logger is gone.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<Vec<u8>>>>);

    impl Written {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().concat()).unwrap()
        }
    }

    impl Write for Written {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().push(bytes.to_vec());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// 2001-09-09T01:46:50.123456Z, the time of the recorded lines.
    fn recorded_time() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_nanos(1_000_000_010_123_456_789)
    }

    #[test]
    fn levels_let_through_what_they_do_in_go_v1() {
        for (name, through) in pairs(&go_v1_log(), "levels") {
            let written = Written::default();
            let clock = Arc::new(RealClock);
            let level = parse_log_level(name);
            let logger = ChannelLogger::with_writer(level, clock, written.clone());
            with_logger(logger, || {
                zcrit!("crit");
                zerror!("error");
                zwarn!("warn");
                zinfo!("info");
                zdebug!("debug");
            });
            let messages: Vec<String> = written
                .text()
                .lines()
                .map(|line| line[line.find("msg=").unwrap() + 4..].to_owned())
                .collect();
            assert_eq!(messages.join(" "), through, "{name:?}");
        }
    }

    #[test]
    fn times_keys_and_values_are_written_like_in_go_v1() {
        let vectors = go_v1_log();
        for (nanos, text) in pairs(&vectors, "times") {
            let time = SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos.parse().unwrap());
            assert_eq!(format_log_time(time), text);
        }
        for (key, text) in pairs(&vectors, "keys") {
            assert_eq!(format_log_key(key), text, "{key:?}");
        }
        for (value, text) in pairs(&vectors, "values") {
            assert_eq!(format_log_value(value), text, "{value:?}");
            let line = format_log_line(recorded_time(), Level::INFO, value, &[]);
            let want = format!("2001-09-09T01:46:50.123456Z level=info msg={text}\n");
            assert_eq!(line, want);
        }
        for (bits, text) in pairs(&vectors, "float64_bits") {
            let float = f64::from_bits(u64::from_str_radix(bits, 16).unwrap());
            assert_eq!(format_log_value(&float.log_text()), text, "{float:e}");
        }
        for (bits, text) in pairs(&vectors, "float32_bits") {
            let float = f32::from_bits(u32::from_str_radix(bits, 16).unwrap());
            assert_eq!(format_log_value(&float.log_text()), text, "{float:e}");
        }
        for (nanos, text) in pairs(&vectors, "duration_nanoseconds") {
            let duration = Duration::from_nanos(nanos.parse().unwrap());
            assert_eq!(format_log_value(&duration.log_text()), text, "{nanos}");
        }
        for list in vectors["lists"].as_array().unwrap() {
            let items = list["of"].as_array().map_or(&[][..], Vec::as_slice);
            let items: Vec<String> = items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map_or_else(|| item.to_string(), str::to_owned)
                })
                .collect();
            assert_eq!(
                format_log_value(&items.log_text()),
                list["text"].as_str().unwrap()
            );
        }
    }

    /// The same calls as in `tools/go-v1-log`, except for the key without a value.
    #[test]
    fn lines_are_those_of_go_v1() {
        let written = Written::default();
        let logger = ChannelLogger::with_writer(
            Level::DEBUG,
            Arc::new(MockClock::new(recorded_time())),
            written.clone(),
        );
        with_logger(Arc::clone(&logger), || {
            {
                let _scope = LogScope::enter(&[("module", "embedded"), ("a key", "a value")]);
                zdebug!(
                    target: targets::EMBEDDED,
                    spork = "&{Name:spork-1 Desc:\"a=b\"}",
                    empty = "",
                    slash = r"a\b",
                    ratio = 1.5_f64,
                    "created"
                );
                let height = 5_u64;
                zinfo!(target: targets::EMBEDDED, height = height, ok = true, index = -3, "generated embedded-block");
            }
            zwarn!(
                target: targets::P2P,
                after = ?Duration::from_millis(1_500),
                peer = None::<String>,
                tried = ?["a", "b"],
                "slow"
            );
            zerror!(target: targets::CHAIN, err = %io::Error::other("bad hash"), "rejected");
            let _scope = LogScope::enter(&[("", "1")]);
            zcrit!(target: targets::NODE, "gone");
        });
        drop(logger);
        let vectors = go_v1_log();
        let recorded = vectors["lines"].as_str().unwrap();
        let (_, recorded) = recorded.split_once("alone=MISSING_VALUE\n").unwrap();
        assert_eq!(written.text(), recorded);
    }

    /// The macros write a value like go-zenon-v1 where it does so in another way than Rust, however
    /// they are given it.
    #[test]
    fn macros_find_the_form_of_a_value() {
        #[derive(Debug)]
        struct Named {
            _name: &'static str,
        }
        let saver = SaveLogs::new(Arc::new(RealClock));
        let sink = Arc::new(saver.clone());
        let logger = ChannelLogger::with_sink(Level::INFO, Arc::new(RealClock), sink);
        with_logger(Arc::clone(&logger), || {
            let (minute, list) = (Duration::from_secs(60), vec!["a".to_owned()]);
            let (text, some) = ("text".to_owned(), Some(7));
            zinfo!(target: "t", a = minute, b = &minute, c = ?minute, d = ?&minute, e = 2.5e10_f32, f = ?1e6_f64, "m");
            zinfo!(target: "t", a = list, b = ?&list, c = ?list[..], d = [1, 2], e = ?[0_u8; 2][..], "m");
            zinfo!(target: "t", a = some, b = ?some, c = ?None::<u8>, d = text, e = ?text, f = ?"text", g = %text, "m");
            zinfo!(target: "t", a = 5, b = ?5, c = ?Named { _name: "n" }, d = ?(1, 2), e = 'x', "m");
        });
        logger.flush();
        let fields: Vec<String> = saver
            .contents()
            .lines()
            .map(|line| line[line.find("msg=m ").unwrap() + 6..].to_owned())
            .collect();
        assert_eq!(
            fields,
            [
                "a=1m0s b=1m0s c=1m0s d=1m0s e=2.5e+10 f=1e+06",
                r#"a=[a] b=[a] c=[a] d="[1 2]" e="[0 0]""#,
                "a=7 b=7 c=null d=text e=text f=text g=text",
                r#"a=5 b=5 c="Named { _name: \"n\" }" d="(1, 2)" e=x"#,
            ]
        );
    }

    /// Writes nothing while somebody else has the lock, and takes its time then.
    struct Slow(Arc<Mutex<()>>, Written);

    impl Write for Slow {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let _held = self.0.lock();
            std::thread::sleep(Duration::from_millis(80));
            self.1.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// An error is no reason to wait for a slow output, nor to write each line for itself.
    #[test]
    fn an_error_waits_for_nothing() {
        let written = Written::default();
        let writer = Slow(Arc::default(), written.clone());
        let logger = ChannelLogger::with_writer(Level::INFO, Arc::new(RealClock), writer);
        let start = Instant::now();
        for _ in 0..100 {
            logger.log(Level::ERROR, "t", "error", Vec::new());
        }
        let took = start.elapsed();
        assert!(took < Duration::from_secs(2), "{took:?}");
        logger.flush();
        assert_eq!(written.text().lines().count(), 100);
        let writes = written.0.lock().len();
        assert!(writes < 20, "{writes}");
    }

    /// What `call` returns, on another thread, unless it takes longer than `limit`.
    fn within<T: Send + 'static>(limit: Duration, call: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || tx.send(call()));
        rx.recv_timeout(limit).expect("waits for a reader")
    }

    /// A logger that can take no more lines, because nobody reads the pipe that it writes to, and
    /// how many it was given.
    fn blocked_logger() -> (Arc<ChannelLogger>, io::PipeReader, u64) {
        let (reader, writer) = io::pipe().unwrap();
        let logger = ChannelLogger::with_writer(Level::INFO, Arc::new(RealClock), writer);
        let (mut lines, mut blocked) = (0, Instant::now());
        while blocked.elapsed() < Duration::from_millis(100) {
            let dropped = logger.dropped_count();
            logger.log(Level::INFO, "t", "x".repeat(1_000), Vec::new());
            lines += 1;
            let limit = 2 * CHANNEL_LOGGER_CAPACITY as u64;
            assert!(lines < limit, "there is no end to the queue");
            if logger.dropped_count() == dropped {
                blocked = Instant::now();
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        (logger, reader, lines)
    }

    #[test]
    fn nobody_waits_long_for_a_pipe_that_nobody_reads() {
        let (logger, mut reader, lines) = blocked_logger();
        let dropped = logger.dropped_count();
        for level in [Level::WARN, Level::ERROR] {
            let logger = Arc::clone(&logger);
            within(Duration::from_secs(1), move || {
                for _ in 0..1_000 {
                    logger.log(level, "t", "line", Vec::new());
                }
            });
        }
        assert_eq!(logger.dropped_count() - dropped, 2_000);
        let waiting = Arc::clone(&logger);
        within(WAIT_LIMIT * 3, move || waiting.flush());
        let waiting = Arc::clone(&logger);
        within(WAIT_LIMIT * 3, move || {
            waiting.log(Level::CRIT, "t", "gone", Vec::new());
        });
        // Those who wait lose nothing, however long nobody reads.
        assert_eq!(logger.dropped_count() - dropped, 2_000);
        let dropped = logger.dropped_count();
        within(WAIT_LIMIT * 3, move || drop(logger));
        // Every line is there or was counted.
        let mut text = String::new();
        io::Read::read_to_string(&mut reader, &mut text).unwrap();
        assert_eq!(text.lines().count() as u64 + dropped, lines + 2_001);
        assert!(text.ends_with(" level=crit msg=gone\n"), "{}", text.len());
    }

    /// Whoever reads again before the process has ended learns why it did, also when no other line
    /// found a place any more.
    #[test]
    fn last_words_wait_for_a_reader() {
        let (logger, mut reader, _) = blocked_logger();
        let reader = std::thread::spawn(move || {
            std::thread::sleep(WAIT_LIMIT / 10);
            let mut text = String::new();
            io::Read::read_to_string(&mut reader, &mut text).unwrap();
            text
        });
        let dropped = logger.dropped_count();
        logger.log(Level::CRIT, "t", "why", Vec::new());
        logger.flush_with("last words\n");
        assert_eq!(logger.dropped_count(), dropped);
        drop(logger);
        let text = reader.join().unwrap();
        assert!(text.contains(" level=crit msg=why\n"), "{}", text.len());
        assert!(text.ends_with("\nlast words\n"), "{}", text.len());
    }

    /// Text for the user finds a place also where the records have taken all of theirs, and does
    /// not wait for it. It is no record, so it does not count as a lost one either.
    #[test]
    fn text_has_places_of_its_own() {
        let (logger, mut reader, _) = blocked_logger();
        let dropped = logger.dropped_count();
        let writing = Arc::clone(&logger);
        within(Duration::from_secs(1), move || {
            for _ in 0..300 {
                writing.send(Entry::Text(b"libznn: why\n".into()), false);
            }
        });
        logger.log(Level::ERROR, "t", "error", Vec::new());
        assert_eq!(logger.dropped_count(), dropped + 1);
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            io::Read::read_to_string(&mut reader, &mut text).unwrap();
            text
        });
        logger.flush();
        drop(logger);
        let text = reader.join().unwrap();
        assert_eq!(text.matches("\nlibznn: why").count(), 256);
        assert!(text.ends_with("\nlibznn: why\n"), "{}", text.len());
    }

    /// The thread that writes the log can't write that it has panicked itself. Neither can it write
    /// anything after that.
    #[test]
    fn the_log_thread_may_panic() {
        const CHILD: &str = "ZENON_TEST_LOG_THREAD_PANICS";
        // The hook and the logger belong to the whole process, so this is another one.
        let Some(when) = std::env::var_os(CHILD) else {
            let name = "logs::tests::the_log_thread_may_panic";
            let next: &[&str] = &[" level=crit msg=\"written nevertheless\""];
            let hows = [
                ("while it runs", next),
                ("in the last flush", &[]),
                ("before the last words", &[]),
                ("after the last words", &[]),
            ];
            for (when, next) in hows {
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                let out = child.args(["--exact", name]).env(CHILD, when).output();
                let out = out.unwrap();
                let stderr = String::from_utf8(out.stderr).unwrap();
                assert_eq!(out.status.code(), Some(2), "{when}: {stderr}");
                let panic = " level=crit msg=panic thread=zenon-logger reason=broken ";
                let all: Vec<&str> = [&[panic], next, &["last words"]].concat();
                assert_eq!(stderr.lines().count(), all.len(), "{when}: {stderr}");
                for (line, part) in stderr.lines().zip(all) {
                    assert!(line.contains(part), "{when}: {stderr}");
                }
            }
            return;
        };
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                panic!("broken")
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let logger = ChannelLogger::with_writer(Level::INFO, Arc::new(RealClock), Broken);
        assert!(GLOBAL_LOGGER.set(logger).is_ok());
        if when == "in the last flush" {
            // The log thread ends the process itself, with all that is left to say.
            log_panics(|_, write| {
                write(true);
                flush_logging("last words\n");
                std::process::exit(2);
            });
            flush_logging("lost with the writer\n");
            std::process::exit(1);
        }
        if when != "while it runs" {
            // Another thread ends the process, and the log thread waits for that in the hook.
            let is_before = when == "before the last words";
            let (tell, told) = mpsc::channel();
            log_panics(move |_, write| {
                if !is_before {
                    tell.send(()).unwrap();
                    thread::sleep(Duration::from_millis(200));
                }
                write(true);
                let _ = tell.send(());
                loop {
                    thread::park();
                }
            });
            crate::zinfo!("nobody will read this");
            told.recv_timeout(Duration::from_secs(10)).unwrap();
            let start = Instant::now();
            flush_logging("last words\n");
            let is_late = is_before && start.elapsed() >= WAIT_LIMIT;
            std::process::exit(if is_late { 1 } else { 2 });
        }
        let (tell, told) = mpsc::channel();
        log_panics(move |why, write| {
            write(true);
            tell.send(why.to_owned()).unwrap();
        });
        crate::zinfo!("nobody will read this");
        let why = told.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(why.starts_with("panic: broken (at "), "{why}");
        crate::zinfo!("nor this");
        crate::zcrit!("written nevertheless");
        flush_logging("last words\n");
        std::process::exit(2);
    }

    /// What a crit line says is written when the call returns, together with what came before.
    #[test]
    fn a_crit_line_is_written_at_once() {
        let written = Written::default();
        let logger = ChannelLogger::with_writer(Level::INFO, Arc::new(RealClock), written.clone());
        for n in 1..=2 {
            for _ in 0..99 {
                logger.log(Level::WARN, "t", "before", Vec::new());
            }
            logger.log(Level::CRIT, "t", "crit", Vec::new());
            assert_eq!(written.text().lines().count(), 100 * n);
        }
        logger.flush_with("last words\n");
        assert!(written.text().ends_with(" msg=crit\nlast words\n"));
    }

    #[test]
    fn the_level_can_be_changed() {
        let written = Written::default();
        let logger = ChannelLogger::with_writer(Level::WARN, Arc::new(RealClock), written.clone());
        with_logger(Arc::clone(&logger), || {
            zinfo!("before");
            logger.set_min_level(Level::INFO);
            zinfo!("between");
            logger.set_min_level(Level::CRIT);
            zerror!("after");
        });
        logger.flush();
        let text = written.text();
        assert!(text.ends_with(" level=info msg=between\n"), "{text}");
        assert_eq!(text.lines().count(), 1);
    }

    /// A logger may be gone with the end of `with_logger`, and its clock may have something to say.
    #[test]
    fn a_logger_that_ends_may_log() {
        #[derive(Debug)]
        struct Leaving;
        impl Clock for Leaving {
            fn now(&self) -> SystemTime {
                recorded_time()
            }
        }
        impl Drop for Leaving {
            fn drop(&mut self) {
                zinfo!("leaving");
            }
        }
        let (_, logs) = SaveLogs::of(|| {
            let sink = Arc::new(SaveLogs::new(Arc::new(RealClock)));
            let inner = ChannelLogger::with_sink(Level::INFO, Arc::new(Leaving), sink);
            with_logger(inner, || ());
        });
        assert!(logs.ends_with(" level=info msg=leaving\n"), "{logs}");
    }

    #[test]
    fn channel_logger_sink_filters_targets_and_formats_lines() {
        // 2001-09-09T01:46:50 == Unix 1_000_000_010
        let clock = Arc::new(MockClock::from_unix(1_000_000_010));
        let saver = Arc::new(SaveLogs::with_target(clock.clone(), targets::EMBEDDED));
        let exp = saver.expecter();
        let logger = ChannelLogger::with_sink(Level::DEBUG, clock.clone(), saver.clone());

        with_logger(Arc::clone(&logger), || {
            // Different target should be ignored by target filter.
            zinfo!(target: targets::CHAIN, "ignored");

            // Matching target with unquoted msg, inherited scope fields across BOTH events,
            // the order of the fields, and the quoting of go-zenon-v1.
            let _scope = LogScope::enter(&[("module", "embedded"), ("contract", "spork")]);
            zdebug!(
                target: targets::EMBEDDED,
                spork = "&{Name:spork-1 Desc:\"a=b\"}",
                empty = "",
                slash = r"a\b",
                ratio = 1.5_f64,
                "created"
            );
            clock.advance(Duration::from_secs(40));
            zinfo!(
                target: targets::EMBEDDED,
                height = 5u64,
                "generated embedded-block"
            );
        });
        logger.flush();

        exp.equals(
            "2001-09-09T01:46:50.000000Z level=debug msg=created module=embedded contract=spork spork=\"&{Name:spork-1 Desc:\\\"a=b\\\"}\" empty=\"\" slash=\"a\\\\b\" ratio=1.5\n\
             2001-09-09T01:47:30.000000Z level=info msg=\"generated embedded-block\" module=embedded contract=spork height=5",
        );
    }

    #[test]
    fn multiple_save_logs_sinks_receive_identical_lines() {
        let clock = Arc::new(MockClock::from_unix(1_000_000_010));
        let saver_a = Arc::new(SaveLogs::with_target(clock.clone(), targets::CHAIN));
        let saver_b = Arc::new(SaveLogs::new(clock.clone()));
        let logger =
            ChannelLogger::with_sinks(Level::DEBUG, clock, vec![saver_a.clone(), saver_b.clone()]);

        with_logger(Arc::clone(&logger), || {
            let scope = LogScope::enter(&[("module", "chain")]);
            scope.record("height", 42u64);
            zerror!(target: targets::CHAIN, "boom");
        });
        logger.flush();

        let expected = "2001-09-09T01:46:50.000000Z level=error msg=boom module=chain height=42\n";
        assert_eq!(saver_a.contents(), expected);
        assert_eq!(saver_b.contents(), expected);
    }

    #[test]
    fn warn_level_leaves_info_out_and_fields_come_from_the_scope() {
        let written = Written::default();
        let level = parse_log_level("warn");
        let logger = ChannelLogger::with_writer(level, Arc::new(RealClock), written.clone());
        with_logger(logger, || {
            {
                let scope = LogScope::enter(&[("module", "chain"), ("contract", "spork")]);
                scope.record("extra", "recorded");
                zinfo!(target: targets::CHAIN, "suppressed-info");
                zwarn!(target: targets::CHAIN, height = 7u64, "warn-event");
                zerror!(target: targets::CHAIN, reason = "bad hash", "rejected");
            }
            with_log_fields(&[("subsystem", "vm")], || {
                zerror!(target: targets::VM, "vm-failure");
            });
        });
        let text = written.text();
        let lines: Vec<&str> = text
            .lines()
            .map(|line| line.split_once(' ').unwrap().1)
            .collect();
        assert_eq!(
            lines,
            [
                "level=warn msg=warn-event module=chain contract=spork extra=recorded height=7",
                "level=error msg=rejected module=chain contract=spork extra=recorded reason=\"bad hash\"",
                "level=error msg=vm-failure subsystem=vm",
            ]
        );
    }

    #[test]
    fn zlog_skips_field_evaluation_when_level_suppressed() {
        let clock = Arc::new(MockClock::from_unix(1_000_000_010));
        let saver = Arc::new(SaveLogs::new(clock.clone()));
        let logger = ChannelLogger::with_sink(Level::WARN, clock, saver.clone());
        let eval_count = AtomicU64::new(0);

        with_logger(Arc::clone(&logger), || {
            zdebug!(
                target: targets::CHAIN,
                val = {
                    eval_count.fetch_add(1, Ordering::Relaxed);
                    1.25_f32
                },
                "suppressed"
            );
            zwarn!(
                target: targets::CHAIN,
                val = {
                    eval_count.fetch_add(1, Ordering::Relaxed);
                    1.25_f32
                },
                "emitted"
            );
        });
        logger.flush();

        assert_eq!(eval_count.load(Ordering::Relaxed), 1);
        assert!(saver
            .contents()
            .contains("level=warn msg=emitted val=1.25\n"));
    }

    #[test]
    fn log_scope_non_lifo_drop_preserves_remaining_scope() {
        let clock = Arc::new(MockClock::from_unix(1_000_000_010));
        let saver = Arc::new(SaveLogs::new(clock.clone()));
        let logger = ChannelLogger::with_sink(Level::INFO, clock, saver.clone());

        with_logger(Arc::clone(&logger), || {
            let s1 = LogScope::enter(&[("a", "1")]);
            let s2 = LogScope::enter(&[("b", "2")]);
            // Drop outer scope FIRST (non-LIFO): inner scope `s2` MUST stay intact.
            drop(s1);
            s2.record("c", 3u64);
            zinfo!(target: targets::CHAIN, "after-non-lifo");
            drop(s2);
            zinfo!(target: targets::CHAIN, "clean");
        });
        logger.flush();

        let out = saver.contents();
        assert_eq!(
            out,
            "2001-09-09T01:46:50.000000Z level=info msg=after-non-lifo b=2 c=3\n\
             2001-09-09T01:46:50.000000Z level=info msg=clean\n"
        );
    }
}
