//! Zero-`unsafe` bounded-channel logger (`ChannelLogger`), log15-compatible logfmt
//! formatting, rotating file writer, and per-instance test [`LogSink`] / [`SaveLogs`].
//!
//! Replaces `tracing` and `tracing-subscriber` with a `4,096`-slot
//! `std::sync::mpsc::sync_channel` drained by one background OS thread.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::fmt::{self, Write as FmtWrite};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::errors::Expecter;
use crate::go_fmt::go_quote;
use crate::sync::Mutex;
use crate::time::{system_time_to_unix_secs, Clock, RealClock};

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

/// Default log rotation constants matching Go `defaultLogger` (`lumberjack.Logger`).
pub const DEFAULT_MAX_LOG_SIZE_BYTES: u64 = 100 * 1024 * 1024; // 100 MiB
pub const DEFAULT_MAX_BACKUPS: usize = 14;
pub const DEFAULT_MAX_AGE_DAYS: u64 = 14;

/// Bounded capacity of [`ChannelLogger`]'s `mpsc::sync_channel`.
pub const CHANNEL_LOGGER_CAPACITY: usize = 4_096;

const LOG_BUFFER_CAPACITY: usize = 64 * 1024;
const LOG_AUTO_FLUSH_INTERVAL: Duration = Duration::from_millis(250);

/// Severity level ordered from lowest (`Trace`) to highest (`Error`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Trace = 0,
    Debug = 1,
    Info = 2,
    Warn = 3,
    Error = 4,
}

impl Level {
    pub const TRACE: Self = Self::Trace;
    pub const DEBUG: Self = Self::Debug;
    pub const INFO: Self = Self::Info;
    pub const WARN: Self = Self::Warn;
    pub const ERROR: Self = Self::Error;

    /// Returns the log15 4-char lowercase level tag matching `log15.Lvl.String()`.
    #[must_use]
    pub const fn as_log15_str(self) -> &'static str {
        log15_level_str(self)
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_log15_str())
    }
}

/// Errors returned by [`init_logging`] / [`ChannelLogger::with_files`].
#[derive(Debug)]
pub enum LogInitError {
    Io(io::Error),
    AlreadyInitialized,
}

impl fmt::Display for LogInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "log file I/O error: {e}"),
            Self::AlreadyInitialized => f.write_str("global logger already initialized"),
        }
    }
}

impl std::error::Error for LogInitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::AlreadyInitialized => None,
        }
    }
}

impl From<io::Error> for LogInitError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Parses a Go `log15.LvlFromString` level name (case-insensitive, matching
/// `github.com/inconshreveable/log15/logger.go:61-75`).
pub fn parse_log_level_strict(level: &str) -> Option<Level> {
    match level.to_ascii_lowercase().as_str() {
        "dbug" | "debug" => Some(Level::DEBUG),
        "info" => Some(Level::INFO),
        "warn" => Some(Level::WARN),
        "eror" | "error" | "crit" => Some(Level::ERROR),
        _ => None,
    }
}

/// Parses a Go `log15.LvlFromString` level name, falling back to [`Level::INFO`] when
/// unrecognized (matching Go `common.InitLogging`).
pub fn parse_log_level(level: &str) -> Level {
    parse_log_level_strict(level).unwrap_or(Level::INFO)
}

/// Returns the log15 4-char lowercase level tag matching `log15.Lvl.String()`.
pub const fn log15_level_str(level: Level) -> &'static str {
    match level {
        Level::Trace => "trce",
        Level::Debug => "dbug",
        Level::Info => "info",
        Level::Warn => "warn",
        Level::Error => "eror",
    }
}

/// Formats a UTC `SystemTime` as Go log15's `2006-01-02T15:04:05+0000` timestamp.
pub fn format_log15_utc_timestamp(t: SystemTime) -> String {
    let unix_secs = system_time_to_unix_secs(t);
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

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}+0000")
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

/// Formats a complete log15 logfmt line (`t=... lvl=... msg=... key=val\n`).
pub fn format_log15_line(
    timestamp: SystemTime,
    level: &str,
    msg: &str,
    fields: &[(String, String)],
) -> String {
    let mut line = String::new();
    let _ = write!(
        line,
        "t={} lvl={} msg={}",
        format_log15_utc_timestamp(timestamp),
        level,
        format_log_value(msg)
    );
    for (k, v) in fields {
        line.push(' ');
        line.push_str(k);
        line.push('=');
        line.push_str(&format_log_value(v));
    }
    line.push('\n');
    line
}

/// Returns the log directory `<data_path>/log`, matching Go's `runLogDir`.
pub fn run_log_dir(data_path: &Path) -> PathBuf {
    data_path.join("log")
}

fn backup_path(path: &Path, ts_nanos: u128) -> PathBuf {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("zenon");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("log");
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    dir.join(format!("{stem}-{ts_nanos}.{ext}"))
}

/// Size- and age-rotating log file writer mirroring Go's `lumberjack.Logger` configuration.
#[derive(Clone)]
pub struct RotatingFileWriter {
    inner: Arc<Mutex<RotatingFileState>>,
}

struct RotatingFileState {
    path: PathBuf,
    max_size_bytes: u64,
    max_backups: usize,
    max_age: Duration,
    current_size: u64,
    last_flush: Instant,
    file: Option<BufWriter<File>>,
}

impl RotatingFileWriter {
    /// Creates a rotating file writer at `path` with Go's default limits.
    pub fn new(path: PathBuf) -> io::Result<Self> {
        Self::with_limits(
            path,
            DEFAULT_MAX_LOG_SIZE_BYTES,
            DEFAULT_MAX_BACKUPS,
            Duration::from_secs(DEFAULT_MAX_AGE_DAYS * 86_400),
        )
    }

    /// Creates a rotating file writer with explicit rotation limits.
    pub fn with_limits(
        path: PathBuf,
        max_size_bytes: u64,
        max_backups: usize,
        max_age: Duration,
    ) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let current_size = file.metadata()?.len();
        Ok(Self {
            inner: Arc::new(Mutex::new(RotatingFileState {
                path,
                max_size_bytes,
                max_backups,
                max_age,
                current_size,
                last_flush: Instant::now(),
                file: Some(BufWriter::with_capacity(LOG_BUFFER_CAPACITY, file)),
            })),
        })
    }

    /// Writes `buf` to the rotating log file, flushing immediately when `force_flush` is true.
    pub fn write_all(&self, buf: &[u8], force_flush: bool) -> io::Result<()> {
        let mut st = self.inner.lock();
        st.write_all_bytes(buf, force_flush)
    }

    /// Flushes the underlying buffered file handle.
    pub fn flush(&self) -> io::Result<()> {
        let mut st = self.inner.lock();
        if let Some(ref mut f) = st.file {
            f.flush()?;
            st.last_flush = Instant::now();
        }
        Ok(())
    }
}

impl RotatingFileState {
    fn write_all_bytes(&mut self, buf: &[u8], force_flush: bool) -> io::Result<()> {
        if self.max_size_bytes > 0 && self.current_size + buf.len() as u64 > self.max_size_bytes {
            self.rotate()?;
        }
        if self.file.is_none() {
            let f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.current_size = f.metadata()?.len();
            self.file = Some(BufWriter::with_capacity(LOG_BUFFER_CAPACITY, f));
        }
        let f = self.file.as_mut().expect("file opened above");
        f.write_all(buf)?;
        self.current_size += buf.len() as u64;
        if force_flush || self.last_flush.elapsed() >= LOG_AUTO_FLUSH_INTERVAL {
            f.flush()?;
            self.last_flush = Instant::now();
        }
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
        if self.path.exists() {
            let ts = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let backup = backup_path(&self.path, ts);
            fs::rename(&self.path, &backup)?;
        }
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        self.current_size = 0;
        self.last_flush = Instant::now();
        self.file = Some(BufWriter::with_capacity(LOG_BUFFER_CAPACITY, f));
        self.prune_old_backups();
        Ok(())
    }

    fn prune_old_backups(&self) {
        let Some(parent) = self.path.parent() else {
            return;
        };
        let stem = self
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("zenon");
        let ext = self
            .path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("log");
        let prefix = format!("{stem}-");
        let suffix = format!(".{ext}");
        let Ok(entries) = fs::read_dir(parent) else {
            return;
        };
        let now = SystemTime::now();
        let mut backups: Vec<(SystemTime, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if p == self.path {
                continue;
            }
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !(name.starts_with(&prefix) && name.ends_with(&suffix)) {
                continue;
            }
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if !self.max_age.is_zero() {
                if let Ok(age) = now.duration_since(mtime) {
                    if age > self.max_age {
                        let _ = fs::remove_file(&p);
                        continue;
                    }
                }
            }
            backups.push((mtime, p));
        }
        backups.sort_by_key(|a| std::cmp::Reverse(a.0));
        if self.max_backups > 0 && backups.len() > self.max_backups {
            for (_, old) in backups.into_iter().skip(self.max_backups) {
                let _ = fs::remove_file(old);
            }
        }
    }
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
    /// Renders this record as a single log15 logfmt line (including trailing `\n`).
    #[must_use]
    pub fn format_log15(&self) -> String {
        format_log15_line(
            self.timestamp,
            self.level.as_log15_str(),
            &self.message,
            &self.fields,
        )
    }
}

/// Per-instance log event observer (used in tests and embedded hosts without global subscribers).
pub trait LogSink: Send + Sync {
    fn on_record(&self, record: &LogRecord);
}

enum LogMsg {
    Record(LogRecord),
    Flush(mpsc::SyncSender<()>),
    Shutdown,
}

/// Zero-`unsafe` bounded-channel background logger over `std::sync::mpsc::sync_channel(4096)`.
///
/// - `Debug`/`Info` events use non-blocking `try_send` so validator hot paths never stall on
///   disk I/O (burst drops are tracked in [`ChannelLogger::dropped_count`]).
/// - `Warn`/`Error` events NEVER drop: they block on `send` and flush immediately on the writer thread.
/// - Buffered non-urgent records flush periodically every 250 ms via `recv_timeout`.
/// - `Drop` flushes pending events and joins the background thread cleanly.
pub struct ChannelLogger {
    min_level: Level,
    clock: Arc<dyn Clock>,
    tx: SyncSender<LogMsg>,
    dropped: AtomicU64,
    worker: Mutex<Option<JoinHandle<()>>>,
}

const PERIODIC_FLUSH_INTERVAL: Duration = Duration::from_millis(250);

impl ChannelLogger {
    /// Creates a logger writing log15 lines to `<data_path>/log/zenon.log` and
    /// `<data_path>/log/error/zenon.error.log` (matching Go `common.InitLogging`).
    pub fn with_files(
        data_path: &Path,
        level_str: &str,
        sink: Option<Arc<dyn LogSink>>,
    ) -> Result<Arc<Self>, LogInitError> {
        let log_dir = run_log_dir(data_path);
        let main_writer = RotatingFileWriter::new(log_dir.join("zenon.log"))?;
        let err_writer = RotatingFileWriter::new(log_dir.join("error").join("zenon.error.log"))?;
        let sinks = sink.into_iter().collect();
        Ok(Self::spawn(
            parse_log_level(level_str),
            Arc::new(RealClock),
            Some(main_writer),
            Some(err_writer),
            sinks,
        ))
    }

    /// Creates an in-memory logger delivering records solely to `sink` with a custom `clock`.
    pub fn with_sink(min_level: Level, clock: Arc<dyn Clock>, sink: Arc<dyn LogSink>) -> Arc<Self> {
        Self::spawn(min_level, clock, None, None, vec![sink])
    }

    /// Creates an in-memory logger fanning out every record to multiple `sinks`.
    pub fn with_sinks(
        min_level: Level,
        clock: Arc<dyn Clock>,
        sinks: Vec<Arc<dyn LogSink>>,
    ) -> Arc<Self> {
        Self::spawn(min_level, clock, None, None, sinks)
    }

    fn spawn(
        min_level: Level,
        clock: Arc<dyn Clock>,
        main_writer: Option<RotatingFileWriter>,
        err_writer: Option<RotatingFileWriter>,
        sinks: Vec<Arc<dyn LogSink>>,
    ) -> Arc<Self> {
        let (tx, rx) = mpsc::sync_channel::<LogMsg>(CHANNEL_LOGGER_CAPACITY);
        let handle = std::thread::Builder::new()
            .name("zenon-logger".to_owned())
            .spawn(move || {
                let mut dirty = false;
                let mut last_flush = Instant::now();
                loop {
                    match rx.recv_timeout(PERIODIC_FLUSH_INTERVAL) {
                        Ok(LogMsg::Record(rec)) => {
                            let force_flush = rec.level >= Level::WARN
                                || last_flush.elapsed() >= PERIODIC_FLUSH_INTERVAL;
                            let formatted = rec.format_log15();
                            if let Some(ref w) = main_writer {
                                let _ = w.write_all(formatted.as_bytes(), force_flush);
                                if force_flush {
                                    dirty = false;
                                    last_flush = Instant::now();
                                } else {
                                    dirty = true;
                                }
                            }
                            if rec.level >= Level::ERROR {
                                if let Some(ref ew) = err_writer {
                                    let _ = ew.write_all(formatted.as_bytes(), true);
                                }
                            }
                            for s in &sinks {
                                s.on_record(&rec);
                            }
                        }
                        Ok(LogMsg::Flush(ack)) => {
                            if let Some(ref w) = main_writer {
                                let _ = w.flush();
                            }
                            if let Some(ref ew) = err_writer {
                                let _ = ew.flush();
                            }
                            dirty = false;
                            last_flush = Instant::now();
                            let _ = ack.send(());
                        }
                        Ok(LogMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                            if let Some(ref w) = main_writer {
                                let _ = w.flush();
                            }
                            if let Some(ref ew) = err_writer {
                                let _ = ew.flush();
                            }
                            break;
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            if dirty {
                                if let Some(ref w) = main_writer {
                                    let _ = w.flush();
                                }
                                if let Some(ref ew) = err_writer {
                                    let _ = ew.flush();
                                }
                                dirty = false;
                                last_flush = Instant::now();
                            }
                        }
                    }
                }
            })
            .expect("spawn zenon-logger thread");

        Arc::new(Self {
            min_level,
            clock,
            tx,
            dropped: AtomicU64::new(0),
            worker: Mutex::new(Some(handle)),
        })
    }

    /// Returns the configured minimum severity level.
    #[inline]
    #[must_use]
    pub fn min_level(&self) -> Level {
        self.min_level
    }

    /// Returns the count of low-priority log records dropped due to channel backpressure.
    #[inline]
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Submits a log record to the channel.
    ///
    /// `WARN` and `ERROR` records block if the channel is momentarily full rather than
    /// dropping; `DEBUG` and `INFO` records drop under backpressure to protect hot paths.
    pub fn log(
        &self,
        level: Level,
        target: &'static str,
        message: impl Into<String>,
        fields: Vec<(String, String)>,
    ) {
        if level < self.min_level {
            return;
        }
        let rec = LogRecord {
            timestamp: self.clock.now(),
            level,
            target,
            message: message.into(),
            fields,
        };
        if level >= Level::WARN {
            let _ = self.tx.send(LogMsg::Record(rec));
        } else {
            match self.tx.try_send(LogMsg::Record(rec)) {
                Ok(()) => {}
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    /// Waits until all previously submitted records have been written and flushed.
    pub fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(LogMsg::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }
}

impl Drop for ChannelLogger {
    fn drop(&mut self) {
        let _ = self.tx.send(LogMsg::Shutdown);
        if let Some(handle) = self.worker.lock().take() {
            let _ = handle.join();
        }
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

/// Runs `f` with inherited log15 context fields active on the current thread.
pub fn with_log_fields<F, R>(fields: &[(&str, &str)], f: F) -> R
where
    F: FnOnce() -> R,
{
    let _scope = LogScope::enter(fields);
    f()
}

/// Internal autoref-dispatch wrapper implementing Go `log15` `%.3f` float formatting for
/// `f32`/`f64` while accepting any `Display` value without moving it.
#[doc(hidden)]
pub struct LogFmtWrap<T>(pub T);

#[doc(hidden)]
pub trait FormatLogFloat {
    fn fmt_log_val(self) -> String;
}

impl FormatLogFloat for &LogFmtWrap<&f64> {
    #[inline]
    fn fmt_log_val(self) -> String {
        format!("{:.3}", self.0)
    }
}

impl FormatLogFloat for &LogFmtWrap<&&f64> {
    #[inline]
    fn fmt_log_val(self) -> String {
        format!("{:.3}", self.0)
    }
}

impl FormatLogFloat for &LogFmtWrap<&f32> {
    #[inline]
    fn fmt_log_val(self) -> String {
        format!("{:.3}", self.0)
    }
}

impl FormatLogFloat for &LogFmtWrap<&&f32> {
    #[inline]
    fn fmt_log_val(self) -> String {
        format!("{:.3}", self.0)
    }
}

#[doc(hidden)]
pub trait FormatLogDisplay {
    fn fmt_log_val(&self) -> String;
}

impl<T: fmt::Display> FormatLogDisplay for &LogFmtWrap<T> {
    #[inline]
    fn fmt_log_val(&self) -> String {
        format!("{}", self.0)
    }
}

/// Installs the process-wide global [`ChannelLogger`] (idempotent for first caller).
pub fn init_logging(data_path: &Path, level_str: &str) -> Result<Arc<ChannelLogger>, LogInitError> {
    let logger = ChannelLogger::with_files(data_path, level_str, None)?;
    GLOBAL_LOGGER
        .set(Arc::clone(&logger))
        .map_err(|_| LogInitError::AlreadyInitialized)?;
    Ok(logger)
}

/// Runs `f` with `logger` active on the current thread (parallel-test safe; touches no globals).
pub fn with_logger<F, R>(logger: Arc<ChannelLogger>, f: F) -> R
where
    F: FnOnce() -> R,
{
    struct ResetGuard(Option<Arc<ChannelLogger>>);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            SCOPED_LOGGER.with(|cell| {
                *cell.borrow_mut() = self.0.take();
            });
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
            return level >= logger.min_level();
        }
        GLOBAL_LOGGER
            .get()
            .is_some_and(|logger| level >= logger.min_level())
    })
}

/// Emits a structured log record to the active thread-scoped or global [`ChannelLogger`],
/// prepending any active thread-local [`LogScope`] context fields.
pub fn emit(level: Level, target: &'static str, message: &str, fields: &[(&str, &str)]) {
    let maybe_logger = SCOPED_LOGGER
        .with(|cell| cell.borrow().clone())
        .or_else(|| GLOBAL_LOGGER.get().cloned());
    if let Some(logger) = maybe_logger {
        if level < logger.min_level() {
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

/// Structured logging macros targeting [`ChannelLogger`] (`zdebug!`, `zinfo!`, `zwarn!`, `zerror!`).
///
/// Checks [`is_enabled`] BEFORE evaluating or formatting any field expressions, supports
/// `k = ?v` (`Debug`), `k = %v` (`Display`), and `k = v` (`log15` `%.3f` for `f32`/`f64`,
/// `Display` for all other types).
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
        $crate::zlog!(@parse $level, $target, [$(($k, $v))* ($nk, format!("{:?}", $nv))], $($rest)+)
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
                use $crate::logs::{FormatLogDisplay as _, FormatLogFloat as _, LogFmtWrap};
                (&LogFmtWrap(&$nv)).fmt_log_val()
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

    /// Creates a `SaveLogs` sink capturing only events whose target matches `target_prefix`.
    pub fn with_target(clock: Arc<dyn Clock>, target_prefix: impl Into<String>) -> Self {
        Self {
            clock,
            buffer: Arc::new(Mutex::new(String::new())),
            target_prefix: Some(target_prefix.into()),
        }
    }

    /// Appends a formatted log15 logfmt record directly, stamped with `self.clock.now()`.
    pub fn record(&self, level: &str, msg: &str, fields: &[(&str, &str)]) {
        let owned: Vec<(String, String)> = fields
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let line = format_log15_line(self.clock.now(), level, msg, &owned);
        self.buffer.lock().push_str(&line);
    }

    /// Returns a snapshot of all accumulated log lines.
    pub fn contents(&self) -> String {
        self.buffer.lock().clone()
    }

    /// Returns a late-resolving [`Expecter`] over the accumulated logfmt output.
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
        let line = format_log15_line(
            record.timestamp,
            record.level.as_log15_str(),
            &record.message,
            &record.fields,
        );
        self.buffer.lock().push_str(&line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_lock::ScratchDir;
    use crate::time::MockClock;

    #[test]
    fn parse_log_level_strict_matches_log15() {
        assert_eq!(parse_log_level_strict("dbug"), Some(Level::DEBUG));
        assert_eq!(parse_log_level_strict("debug"), Some(Level::DEBUG));
        assert_eq!(parse_log_level_strict("info"), Some(Level::INFO));
        assert_eq!(parse_log_level_strict("warn"), Some(Level::WARN));
        assert_eq!(parse_log_level_strict("eror"), Some(Level::ERROR));
        assert_eq!(parse_log_level_strict("error"), Some(Level::ERROR));
        assert_eq!(parse_log_level_strict("crit"), Some(Level::ERROR));

        assert_eq!(parse_log_level_strict("WARN"), Some(Level::WARN));
        assert_eq!(parse_log_level_strict("DEBUG"), Some(Level::DEBUG));
        assert_eq!(parse_log_level_strict("Debug"), Some(Level::DEBUG));
        assert_eq!(parse_log_level_strict("DBUG"), Some(Level::DEBUG));
        assert_eq!(parse_log_level_strict("INFO"), Some(Level::INFO));
        assert_eq!(parse_log_level_strict("ERROR"), Some(Level::ERROR));
        assert_eq!(parse_log_level_strict("EROR"), Some(Level::ERROR));
        assert_eq!(parse_log_level_strict("CRIT"), Some(Level::ERROR));

        assert_eq!(parse_log_level_strict("warning"), None);
        assert_eq!(parse_log_level_strict("WARNING"), None);
        assert_eq!(parse_log_level_strict("trace"), None);
        assert_eq!(parse_log_level_strict(""), None);
        assert_eq!(parse_log_level_strict("verbose"), None);

        assert_eq!(parse_log_level("warning"), Level::INFO);
        assert_eq!(parse_log_level("WARN"), Level::WARN);
        assert_eq!(parse_log_level("DEBUG"), Level::DEBUG);
        assert_eq!(parse_log_level("ERROR"), Level::ERROR);
        assert_eq!(parse_log_level("dbug"), Level::DEBUG);
        assert_eq!(parse_log_level("warn"), Level::WARN);
    }

    #[test]
    fn rotating_file_writer_rotates_and_prunes() {
        let dir = ScratchDir::new("zenon_log_rot").unwrap();
        let path = dir.path().join("zenon.log");
        let writer =
            RotatingFileWriter::with_limits(path.clone(), 32, 2, Duration::from_secs(86_400))
                .unwrap();

        for i in 0..5 {
            let msg = format!("log-entry-number-{i:04}-padding\n");
            writer.write_all(msg.as_bytes(), false).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        writer.flush().unwrap();

        assert!(path.exists());
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(entries.len() <= 3, "got {} files", entries.len());
    }

    /// The right sides are the output of go-zenon-v1's logger.
    #[test]
    fn values_are_quoted_like_go_zenon_v1_quotes_them() {
        for plain in ["hello", "/ip4/1.2.3.4/tcp/1", "[::1]:35995", "'`,;{}[]"] {
            assert_eq!(format_log_value(plain), plain);
        }
        for (value, quoted) in [
            ("", r#""""#),
            ("a b", r#""a b""#),
            ("a=b", r#""a=b""#),
            (r#"a"b"#, r#""a\"b""#),
            (r"a\b", r#""a\\b""#),
            (r"a\ b", r#""a\\ b""#),
            ("a\nb\rc\td", r#""a\nb\rc\td""#),
            ("a\x01b", r#""a\x01b""#),
            ("a\x1b[31mb", r#""a\x1b[31mb""#),
            ("a\x7fb", r#""a\x7fb""#),
            ("a\u{85}b", r#""a\u0085b""#),
            ("a\u{a0}b", r#""a\u00a0b""#),
            ("a\u{200b}b", r#""a\u200bb""#),
            ("a\u{202e}b", r#""a\u202eb""#),
            ("\u{ad}", r#""\u00ad""#),
            ("\u{feff}", r#""\ufeff""#),
            ("\u{e9}", "\"\u{e9}\""),
            ("\u{65e5}\u{672c}", "\"\u{65e5}\u{672c}\""),
            ("\u{1f600}", "\"\u{1f600}\""),
        ] {
            assert_eq!(format_log_value(value), quoted);
            let line = format_log15_line(SystemTime::UNIX_EPOCH, "info", value, &[]);
            assert!(line.ends_with(&format!(" msg={quoted}\n")), "{line}");
        }
    }

    #[test]
    fn channel_logger_sink_filters_targets_and_formats_log15() {
        // 2001-09-09T01:46:50+0000 == Unix 1_000_000_010
        let clock = Arc::new(MockClock::from_unix(1_000_000_010));
        let saver = Arc::new(SaveLogs::with_target(clock.clone(), targets::EMBEDDED));
        let exp = saver.expecter();
        let logger = ChannelLogger::with_sink(Level::DEBUG, clock.clone(), saver.clone());

        with_logger(Arc::clone(&logger), || {
            // Different target should be ignored by target filter.
            zinfo!(target: targets::CHAIN, "ignored");

            // Matching target with unquoted msg, inherited scope fields across BOTH events,
            // exact v1 field order (`spork, empty, slash, ratio`), `%.3f` float formatting,
            // and the quoting of go-zenon-v1.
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
            "t=2001-09-09T01:46:50+0000 lvl=dbug msg=created module=embedded contract=spork spork=\"&{Name:spork-1 Desc:\\\"a=b\\\"}\" empty=\"\" slash=\"a\\\\b\" ratio=1.500\n\
             t=2001-09-09T01:47:30+0000 lvl=info msg=\"generated embedded-block\" module=embedded contract=spork height=5",
        );
    }

    #[test]
    fn channel_logger_writes_main_and_error_files_with_level_filtering() {
        let dir = ScratchDir::new("zenon_log_files").unwrap();
        let logger = ChannelLogger::with_files(dir.path(), "dbug", None).unwrap();
        with_logger(Arc::clone(&logger), || {
            zdebug!(target: targets::CHAIN, height = 1u64, "synced");
            zwarn!(target: targets::CHAIN, peer = "p1", "slow");
            zerror!(target: targets::CHAIN, reason = "bad hash", "rejected");
        });
        logger.flush();
        drop(logger);

        let main_log = fs::read_to_string(dir.path().join("log/zenon.log")).unwrap();
        let err_log = fs::read_to_string(dir.path().join("log/error/zenon.error.log")).unwrap();
        assert!(
            main_log.contains("lvl=dbug msg=synced height=1"),
            "{main_log}"
        );
        assert!(main_log.contains("lvl=warn msg=slow peer=p1"), "{main_log}");
        assert!(
            main_log.contains("lvl=eror msg=rejected reason=\"bad hash\""),
            "{main_log}"
        );
        assert!(!err_log.contains("lvl=dbug"), "{err_log}");
        assert!(!err_log.contains("lvl=warn"), "{err_log}");
        assert!(
            err_log.contains("lvl=eror msg=rejected reason=\"bad hash\""),
            "{err_log}"
        );
    }

    #[test]
    fn multiple_save_logs_sinks_receive_identical_logfmt() {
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

        let expected = "t=2001-09-09T01:46:50+0000 lvl=eror msg=boom module=chain height=42\n";
        assert_eq!(saver_a.contents(), expected);
        assert_eq!(saver_b.contents(), expected);
    }

    #[test]
    fn channel_logger_warn_level_filters_info_and_routes_error_with_fields() {
        let dir = ScratchDir::new("zenon_log_warn").unwrap();
        let logger = ChannelLogger::with_files(dir.path(), "warn", None).unwrap();
        with_logger(Arc::clone(&logger), || {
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
        logger.flush();
        drop(logger);

        let main_log = fs::read_to_string(dir.path().join("log/zenon.log")).unwrap();
        let err_log = fs::read_to_string(dir.path().join("log/error/zenon.error.log")).unwrap();

        assert!(!main_log.contains("suppressed-info"), "{main_log}");
        assert!(
            main_log.contains(
                "lvl=warn msg=warn-event module=chain contract=spork extra=recorded height=7"
            ),
            "{main_log}"
        );
        assert!(
            main_log.contains(
                "lvl=eror msg=rejected module=chain contract=spork extra=recorded reason=\"bad hash\""
            ),
            "{main_log}"
        );
        assert!(
            main_log.contains("lvl=eror msg=vm-failure subsystem=vm"),
            "{main_log}"
        );

        assert!(!err_log.contains("suppressed-info"), "{err_log}");
        assert!(!err_log.contains("warn-event"), "{err_log}");
        assert!(
            err_log.contains(
                "lvl=eror msg=rejected module=chain contract=spork extra=recorded reason=\"bad hash\""
            ),
            "{err_log}"
        );
        assert!(
            err_log.contains("lvl=eror msg=vm-failure subsystem=vm"),
            "{err_log}"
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
        assert!(saver.contents().contains("lvl=warn msg=emitted val=1.250"));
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
            "t=2001-09-09T01:46:50+0000 lvl=info msg=after-non-lifo b=2 c=3\n\
             t=2001-09-09T01:46:50+0000 lvl=info msg=clean\n"
        );
    }
}
