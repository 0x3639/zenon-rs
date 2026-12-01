//! Subsystem logging targets, log15-compatible logfmt formatting, rotating file logging setup,
//! and per-instance deterministic `tracing_subscriber::Layer` test log capture (`SaveLogs`).
//!
//! 1:1 port of Go `common/logs.go` using `tracing` + `tracing-subscriber`.

use std::fmt::{self, Write as FmtWrite};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Record};
use tracing::{Event, Id, Level, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::Layer;

use crate::errors::Expecter;
use crate::time::{system_time_to_unix_secs, Clock, RealClock};

/// Per-subsystem tracing target names mirroring Go's `common.*Logger` module tags.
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
pub const DEFAULT_MAX_LOG_SIZE_BYTES: u64 = 100 * 1024 * 1024; // 100 MB
pub const DEFAULT_MAX_BACKUPS: usize = 14;
pub const DEFAULT_MAX_AGE_DAYS: u64 = 14;

/// Errors returned by [`init_logging`].
#[derive(Debug, thiserror::Error)]
pub enum LogInitError {
    #[error("log file I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("failed to install global tracing subscriber: {0}")]
    SetGlobalDefault(String),
}

/// Parses a Go `log15.LvlFromString` level name (case-insensitive, matching
/// `github.com/inconshreveable/log15/logger.go:61-75`).
///
/// Recognizes `"dbug"`, `"debug"`, `"info"`, `"warn"`, `"eror"`, `"error"`, and `"crit"`
/// in any letter case (e.g. `"WARN"`, `"Debug"`, `"ERROR"`). Rejects `"warning"`,
/// `"trace"`, and other unknown strings (returning `None`).
pub fn parse_log_level_strict(level: &str) -> Option<Level> {
    match level.to_lowercase().as_str() {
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
        Level::TRACE => "trce",
        Level::DEBUG => "dbug",
        Level::INFO => "info",
        Level::WARN => "warn",
        Level::ERROR => "eror",
    }
}

/// Formats a UTC `SystemTime` as Go log15's `2006-01-02T15:04:05+0000` timestamp.
///
/// Handles both post-epoch and pre-epoch timestamps cleanly via Howard Hinnant's civil
/// calendar conversion.
pub fn format_log15_utc_timestamp(t: SystemTime) -> String {
    let unix_secs = system_time_to_unix_secs(t);
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Civil date from days since 1970-01-01 (Howard Hinnant algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}+0000")
}

/// Escapes a string value matching pinned Go `log15` `format.go:242` (`escapeString`) verbatim:
/// - `needs_quotes` when any rune satisfies `r <= ' ' || r == '=' || r == '"'`.
/// - `needs_escape` when any rune is `'\\'`, `'"'`, `'\n'`, `'\r'`, or `'\t'`.
/// - Empty string (`""`) has neither flag set and is emitted unquoted (empty).
/// - DEL (`0x7f`) is emitted raw unquoted; other control chars (`<= ' '`) trigger quotes and
///   are emitted raw (except `\n`, `\r`, `\t`, which are escaped as `\n`, `\r`, `\t`).
/// - Backslashes are escaped as `\\` (without outer quotes if `needs_quotes == false`).
pub fn format_log15_value(value: &str) -> String {
    let mut needs_quotes = false;
    let mut needs_escape = false;
    for r in value.chars() {
        if r <= ' ' || r == '=' || r == '"' {
            needs_quotes = true;
        }
        if matches!(r, '\\' | '"' | '\n' | '\r' | '\t') {
            needs_escape = true;
        }
    }
    if !needs_escape && !needs_quotes {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    if needs_quotes {
        out.push('"');
    }
    for r in value.chars() {
        match r {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    if needs_quotes {
        out.push('"');
    }
    out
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
        format_log15_value(msg)
    );
    for (k, v) in fields {
        line.push(' ');
        line.push_str(k);
        line.push('=');
        line.push_str(&format_log15_value(v));
    }
    line.push('\n');
    line
}

/// Returns the log directory `<data_path>/log`, matching Go's `runLogDir`.
pub fn run_log_dir(data_path: &Path) -> PathBuf {
    data_path.join("log")
}

/// Size- and age-rotating log file writer mirroring Go's `lumberjack.Logger` configuration
/// (100 MB rotation, up to 14 backups, up to 14 days retention).
#[derive(Clone)]
pub struct RotatingFileWriter {
    inner: Arc<Mutex<RotatingFileState>>,
}

/// Buffer capacity for [`RotatingFileWriter`] (batches per-line log writes to cut `write(2)` syscalls).
const LOG_BUFFER_CAPACITY: usize = 64 * 1024;
/// Maximum time buffered log lines wait before flushing automatically so `tail -f` stays live.
const LOG_AUTO_FLUSH_INTERVAL: Duration = Duration::from_millis(250);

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
    fn write_bytes(&mut self, buf: &[u8]) -> io::Result<usize> {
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
        let n = f.write(buf)?;
        self.current_size += n as u64;
        if self.last_flush.elapsed() >= LOG_AUTO_FLUSH_INTERVAL {
            f.flush()?;
            self.last_flush = Instant::now();
        }
        Ok(n)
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
        let Some(stem) = self.path.file_stem().and_then(|s| s.to_str()) else {
            return;
        };
        let ext = self.path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let prefix = format!("{stem}-");
        let suffix = if ext.is_empty() {
            String::new()
        } else {
            format!(".{ext}")
        };

        let Ok(entries) = fs::read_dir(parent) else {
            return;
        };
        let now = SystemTime::now();
        let mut backups: Vec<(SystemTime, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with(&prefix) || !name.ends_with(&suffix) {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if !self.max_age.is_zero()
                && now.duration_since(modified).unwrap_or_default() > self.max_age
            {
                let _ = fs::remove_file(&path);
            } else {
                backups.push((modified, path));
            }
        }
        // Keep newest `max_backups`
        backups.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, old) in backups.into_iter().skip(self.max_backups) {
            let _ = fs::remove_file(old);
        }
    }
}

fn backup_path(base: &Path, stamp: u128) -> PathBuf {
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("zenon");
    match base.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => parent.join(format!("{stem}-{stamp}.{ext}")),
        _ => parent.join(format!("{stem}-{stamp}")),
    }
}

/// Guard returned by [`RotatingFileWriter::make_writer`].
pub struct RotatingFileGuard {
    inner: Arc<Mutex<RotatingFileState>>,
}

impl Write for RotatingFileGuard {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.lock().write_bytes(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut st = self.inner.lock();
        if let Some(ref mut f) = st.file {
            f.flush()?;
        }
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for RotatingFileWriter {
    type Writer = RotatingFileGuard;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingFileGuard {
            inner: Arc::clone(&self.inner),
        }
    }
}

// ============================================================================
// Log15 logfmt `tracing_subscriber::Layer` (shared by `init_logging` & `SaveLogs`)
// ============================================================================

#[derive(Default)]
struct LogfmtVisitor {
    message: Option<String>,
    fields: Vec<(String, String)>,
}

impl LogfmtVisitor {
    fn push_field(&mut self, field: &Field, value: String) {
        if field.name() == "message" {
            self.message = Some(value);
        } else {
            self.fields.push((field.name().to_string(), value));
        }
    }
}

impl Visit for LogfmtVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.push_field(field, value.to_string());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push_field(field, value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.push_field(field, value.to_string());
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        self.push_field(field, value.to_string());
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        self.push_field(field, value.to_string());
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        // Matches pinned Go `log15` `format.go`: `strconv.FormatFloat(v, 'f', 3, 64)`.
        if value.is_nan() {
            self.push_field(field, "NaN".to_string());
        } else if value.is_infinite() {
            self.push_field(
                field,
                if value.is_sign_negative() {
                    "-Inf".to_string()
                } else {
                    "+Inf".to_string()
                },
            );
        } else {
            self.push_field(field, format!("{value:.3}"));
        }
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push_field(field, value.to_string());
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.push_field(field, value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.push_field(field, format!("{value:?}"));
    }
}

#[derive(Default)]
struct SpanFields(Vec<(String, String)>);

/// Idempotently populates `SpanFields` on `span` so stacking multiple log15 layers
/// (`LogfmtWriterLayer` + `LogfmtWriterLayer`, or multiple `SaveLogs` layers) on the same
/// `tracing_subscriber::Registry` never panics in `ExtensionsMut::insert`.
fn ensure_span_fields<S>(attrs: &Attributes<'_>, id: &Id, ctx: &Context<'_, S>)
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    if let Some(span) = ctx.span(id) {
        let mut exts = span.extensions_mut();
        if exts.get_mut::<SpanFields>().is_none() {
            let mut visitor = LogfmtVisitor::default();
            attrs.record(&mut visitor);
            exts.insert(SpanFields(visitor.fields));
        }
    }
}

/// Idempotently records updated span fields (upserting by key) so multiple stacked log15
/// layers never duplicate dynamically recorded keys.
fn record_span_fields<S>(id: &Id, values: &Record<'_>, ctx: &Context<'_, S>)
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    if let Some(span) = ctx.span(id) {
        let mut visitor = LogfmtVisitor::default();
        values.record(&mut visitor);
        let mut exts = span.extensions_mut();
        if let Some(sf) = exts.get_mut::<SpanFields>() {
            for (k, v) in visitor.fields {
                if let Some(existing) = sf.0.iter_mut().find(|(ek, _)| *ek == k) {
                    existing.1 = v;
                } else {
                    sf.0.push((k, v));
                }
            }
        } else {
            exts.insert(SpanFields(visitor.fields));
        }
    }
}

fn collect_event_logfmt<S>(clock: &dyn Clock, event: &Event<'_>, ctx: &Context<'_, S>) -> String
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    let mut fields: Vec<(String, String)> = Vec::new();
    if let Some(scope) = ctx.event_scope(event) {
        for span in scope.from_root() {
            if let Some(sf) = span.extensions().get::<SpanFields>() {
                fields.extend(sf.0.iter().cloned());
            }
        }
    }
    let mut visitor = LogfmtVisitor::default();
    event.record(&mut visitor);
    fields.extend(visitor.fields);

    let msg = visitor.message.unwrap_or_default();
    let lvl = log15_level_str(*event.metadata().level());
    format_log15_line(clock.now(), lvl, &msg, &fields)
}

/// `tracing_subscriber::Layer` emitting Go log15 logfmt records to any `MakeWriter`.
///
/// Filters **events only** against `max_level` (never spans), so enclosing spans such as
/// `info_span!(module = "chain", contract = "spork")` are always captured and inherited by
/// higher-severity events (e.g. `error!` in `zenon.error.log`).
pub struct LogfmtWriterLayer<W> {
    clock: Arc<dyn Clock>,
    writer: W,
    max_level: Level,
}

impl<W> LogfmtWriterLayer<W> {
    /// Creates a writer layer accepting all event levels (`Level::TRACE` and above).
    pub fn new(clock: Arc<dyn Clock>, writer: W) -> Self {
        Self::with_level(clock, writer, Level::TRACE)
    }

    /// Creates a writer layer filtering events (not spans) to `max_level` and higher severity.
    pub fn with_level(clock: Arc<dyn Clock>, writer: W, max_level: Level) -> Self {
        Self {
            clock,
            writer,
            max_level,
        }
    }
}

impl<S, W> Layer<S> for LogfmtWriterLayer<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'a> MakeWriter<'a> + 'static,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        ensure_span_fields(attrs, id, &ctx);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        record_span_fields(id, values, &ctx);
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        // Filter events strictly per-layer here (not in `enabled` or `with_filter`), so
        // stacked layers with different thresholds (e.g. `main_layer` + `error_layer`)
        // never block sibling layers or drop lower-severity enclosing spans.
        if *event.metadata().level() > self.max_level {
            return;
        }
        let line = collect_event_logfmt(&*self.clock, event, &ctx);
        let mut w = self.writer.make_writer();
        let _ = w.write_all(line.as_bytes());
        if *event.metadata().level() <= Level::WARN {
            let _ = w.flush();
        }
    }
}

/// Handle returned by [`init_logging`] exposing the active log writers for flushing.
pub struct LogHandle {
    pub main_writer: RotatingFileWriter,
    pub error_writer: RotatingFileWriter,
}

impl LogHandle {
    /// Flushes both the main and error log files.
    pub fn flush(&self) -> io::Result<()> {
        self.main_writer.flush()?;
        self.error_writer.flush()?;
        Ok(())
    }
}

/// Builds the logfmt dual-file subscriber (main log at `log_level_str` and above, error log
/// at `ERROR` and above) without installing it globally.
pub fn build_logging_subscriber(
    data_path: &Path,
    log_level_str: &str,
) -> io::Result<(impl Subscriber + Send + Sync, LogHandle)> {
    let log_dir = run_log_dir(data_path);
    let level = parse_log_level(log_level_str);
    let main_writer = RotatingFileWriter::new(log_dir.join("zenon.log"))?;
    let error_writer = RotatingFileWriter::new(log_dir.join("error").join("zenon.error.log"))?;
    let clock: Arc<dyn Clock> = Arc::new(RealClock);

    // Filter events only (inside LogfmtWriterLayer), never spans, so span context from
    // info_span!/debug_span! is preserved in both zenon.log and zenon.error.log.
    let main_layer = LogfmtWriterLayer::with_level(Arc::clone(&clock), main_writer.clone(), level);
    let error_layer = LogfmtWriterLayer::with_level(clock, error_writer.clone(), Level::ERROR);

    let subscriber = tracing_subscriber::registry()
        .with(main_layer)
        .with(error_layer);

    Ok((
        subscriber,
        LogHandle {
            main_writer,
            error_writer,
        },
    ))
}

/// Initializes rotating logfmt file logging under `<data_path>/log/zenon.log` (at `log_level_str`
/// and above) and `<data_path>/log/error/zenon.error.log` (errors and above).
///
/// Matches Go's `common.InitLogging` logfmt format and returns [`LogInitError::SetGlobalDefault`]
/// if a global tracing subscriber is already installed instead of silently swallowing the error.
pub fn init_logging(data_path: &Path, log_level_str: &str) -> Result<LogHandle, LogInitError> {
    let (subscriber, handle) = build_logging_subscriber(data_path, log_level_str)?;
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|e| LogInitError::SetGlobalDefault(e.to_string()))?;
    Ok(handle)
}

/// Per-instance deterministic `tracing_subscriber::Layer` capturing log15 logfmt records
/// stamped with an injected [`Clock`], mirroring Go's `common.LogSaver` / `common.SaveLogs`.
///
/// Install per-test via `tracing::subscriber::with_default(tracing_subscriber::registry().with(saver.clone()), ...)`
/// so parallel tests remain completely isolated without mutating global logging state.
#[derive(Clone)]
pub struct SaveLogs {
    clock: Arc<dyn Clock>,
    buffer: Arc<Mutex<String>>,
    target_prefix: Option<String>,
}

/// Backwards-compatible alias for [`SaveLogs`].
pub type LogSaver = SaveLogs;

impl SaveLogs {
    /// Creates a new `SaveLogs` layer capturing all targets using `clock` for deterministic timestamps.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            buffer: Arc::new(Mutex::new(String::new())),
            target_prefix: None,
        }
    }

    /// Creates a new `SaveLogs` layer capturing only events whose `target` matches or starts
    /// with `target_prefix` (e.g., `targets::EMBEDDED`).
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

impl<S> Layer<S> for SaveLogs
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        ensure_span_fields(attrs, id, &ctx);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        record_span_fields(id, values, &ctx);
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        if !self.matches_target(event.metadata().target()) {
            return;
        }
        let line = collect_event_logfmt(&*self.clock, event, &ctx);
        self.buffer.lock().push_str(&line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

        // N4: Match pinned Go `log15.LvlFromString` (`logger.go:61-75`) case-insensitive fallback.
        assert_eq!(parse_log_level_strict("WARN"), Some(Level::WARN));
        assert_eq!(parse_log_level_strict("DEBUG"), Some(Level::DEBUG));
        assert_eq!(parse_log_level_strict("Debug"), Some(Level::DEBUG));
        assert_eq!(parse_log_level_strict("DBUG"), Some(Level::DEBUG));
        assert_eq!(parse_log_level_strict("INFO"), Some(Level::INFO));
        assert_eq!(parse_log_level_strict("ERROR"), Some(Level::ERROR));
        assert_eq!(parse_log_level_strict("EROR"), Some(Level::ERROR));
        assert_eq!(parse_log_level_strict("CRIT"), Some(Level::ERROR));

        // Still reject "warning", "trace", empty, and unknown names.
        assert_eq!(parse_log_level_strict("warning"), None);
        assert_eq!(parse_log_level_strict("WARNING"), None);
        assert_eq!(parse_log_level_strict("trace"), None);
        assert_eq!(parse_log_level_strict(""), None);
        assert_eq!(parse_log_level_strict("verbose"), None);

        // Fallback helper maps rejected strings to INFO (matching Go InitLogging).
        assert_eq!(parse_log_level("warning"), Level::INFO);
        assert_eq!(parse_log_level("WARN"), Level::WARN);
        assert_eq!(parse_log_level("DEBUG"), Level::DEBUG);
        assert_eq!(parse_log_level("ERROR"), Level::ERROR);
        assert_eq!(parse_log_level("dbug"), Level::DEBUG);
        assert_eq!(parse_log_level("warn"), Level::WARN);
    }

    #[test]
    fn rotating_file_writer_rotates_and_prunes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zenon.log");
        let writer =
            RotatingFileWriter::with_limits(path.clone(), 32, 2, Duration::from_secs(86_400))
                .unwrap();

        for i in 0..5 {
            let mut g = writer.make_writer();
            writeln!(g, "log-entry-number-{i:04}-padding").unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        writer.flush().unwrap();

        assert!(path.exists());
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        // Active file + at most 2 backups
        assert!(entries.len() <= 3, "got {} files", entries.len());
    }

    #[test]
    fn format_log15_value_matches_go_log15_escape_string() {
        // N3: Exact pinned Go log15 `format.go:242` `escapeString` parity:
        // empty -> unquoted empty
        assert_eq!(format_log15_value(""), "");
        // plain token -> unquoted
        assert_eq!(format_log15_value("hello"), "hello");
        // backslash without quote triggers -> escaped WITHOUT outer quotes
        assert_eq!(format_log15_value(r"a\b"), r"a\\b");
        // backslash with space/equals/quote -> escaped WITH outer quotes
        assert_eq!(format_log15_value("a\\ b"), "\"a\\\\ b\"");
        // newline/cr/tab trigger both quotes and escapes
        assert_eq!(format_log15_value("a\nb\rc\td"), "\"a\\nb\\rc\\td\"");
        // other control chars <= ' ' trigger quotes and remain raw (not \uXXXX)
        assert_eq!(format_log15_value("a\x01b"), "\"a\x01b\"");
        // DEL (0x7f) is > ' ' and remains raw unquoted
        assert_eq!(format_log15_value("a\x7fb"), "a\x7fb");
    }

    #[test]
    fn save_logs_tracing_layer_logfmt_and_quoting() {
        // 2001-09-09T01:46:50+0000 == Unix 1_000_000_010
        let clock = Arc::new(MockClock::from_unix(1_000_000_010));
        let saver = SaveLogs::with_target(clock.clone(), targets::EMBEDDED);
        let exp = saver.expecter();
        let subscriber = tracing_subscriber::registry().with(saver.clone());

        tracing::subscriber::with_default(subscriber, || {
            // Different target should be ignored by target filter.
            tracing::info!(target: targets::CHAIN, "ignored");

            // Matching target with unquoted msg, span fields, float formatting, and exact log15 quoting.
            let span = tracing::info_span!("ctx", module = "embedded", contract = "spork");
            let _enter = span.enter();
            tracing::debug!(
                target: targets::EMBEDDED,
                spork = "&{Name:spork-1 Desc:\"a=b\"}",
                empty = "",
                slash = r"a\b",
                ratio = 1.5_f64,
                "created"
            );
            clock.advance(Duration::from_secs(40));
            tracing::info!(
                target: targets::EMBEDDED,
                height = 5u64,
                "generated embedded-block"
            );
        });

        exp.equals(
            "t=2001-09-09T01:46:50+0000 lvl=dbug msg=created module=embedded contract=spork spork=\"&{Name:spork-1 Desc:\\\"a=b\\\"}\" empty= slash=a\\\\b ratio=1.500\n\
             t=2001-09-09T01:47:30+0000 lvl=info msg=\"generated embedded-block\" module=embedded contract=spork height=5",
        );
    }

    #[test]
    fn stacked_layers_do_not_panic_or_duplicate_span_fields() {
        // N1 regression: two SaveLogs layers on one registry (including dynamic `span.record`)
        // must neither panic in `extensions_mut().insert` nor duplicate recorded keys.
        let clock = Arc::new(MockClock::from_unix(1_000_000_010));
        let saver_a = SaveLogs::with_target(clock.clone(), targets::CHAIN);
        let saver_b = SaveLogs::new(clock);
        let subscriber = tracing_subscriber::registry()
            .with(saver_a.clone())
            .with(saver_b.clone());

        tracing::subscriber::with_default(subscriber, || {
            let span =
                tracing::error_span!("block", module = "chain", height = tracing::field::Empty);
            let _enter = span.enter();
            span.record("height", 42u64);
            tracing::error!(target: targets::CHAIN, "boom");
        });

        let expected = "t=2001-09-09T01:46:50+0000 lvl=eror msg=boom module=chain height=42\n";
        assert_eq!(saver_a.contents(), expected);
        assert_eq!(saver_b.contents(), expected);
    }

    #[test]
    fn build_logging_subscriber_preserves_span_context_and_no_panic_on_error_span() {
        // N1 + N2 regression:
        // 1. `error_span!` on `build_logging_subscriber` (which stacks two `LogfmtWriterLayer`s)
        //    must not panic in `extensions_mut().insert`.
        // 2. `error!` inside `info_span!(module = "chain", contract = "spork")` MUST preserve
        //    `module=chain contract=spork` in BOTH `zenon.log` and `zenon.error.log` even when
        //    main log level is `warn` (higher severity than `info_span!`).
        let dir = tempfile::tempdir().unwrap();
        let (subscriber, handle) = build_logging_subscriber(dir.path(), "warn").unwrap();
        tracing::subscriber::with_default(subscriber, || {
            let info_s = tracing::info_span!(
                "ctx",
                module = "chain",
                contract = "spork",
                extra = tracing::field::Empty
            );
            {
                let _e1 = info_s.enter();
                info_s.record("extra", "recorded");
                tracing::info!(target: targets::CHAIN, "suppressed-info");
                tracing::warn!(target: targets::CHAIN, height = 7u64, "warn-event");
                tracing::error!(target: targets::CHAIN, reason = "bad hash", "rejected");
            }

            let err_s = tracing::error_span!("err_ctx", subsystem = "vm");
            let _e2 = err_s.enter();
            tracing::error!(target: targets::VM, "vm-failure");
        });
        handle.flush().unwrap();

        let main_log = fs::read_to_string(dir.path().join("log/zenon.log")).unwrap();
        let err_log = fs::read_to_string(dir.path().join("log/error/zenon.error.log")).unwrap();

        // Main log (warn+): suppressed info is absent; warn & error both carry full info_span context once.
        assert!(!main_log.contains("suppressed-info"), "{main_log}");
        assert!(
            main_log.contains(
                "lvl=warn msg=warn-event module=chain contract=spork extra=recorded height=7"
            ),
            "{main_log}"
        );
        assert!(
            main_log.contains("lvl=eror msg=rejected module=chain contract=spork extra=recorded reason=\"bad hash\""),
            "{main_log}"
        );
        assert!(
            main_log.contains("lvl=eror msg=vm-failure subsystem=vm"),
            "{main_log}"
        );

        // Error log (error+): warn is absent; error inside info_span preserves full span context!
        assert!(!err_log.contains("suppressed-info"), "{err_log}");
        assert!(!err_log.contains("warn-event"), "{err_log}");
        assert!(
            err_log.contains("lvl=eror msg=rejected module=chain contract=spork extra=recorded reason=\"bad hash\""),
            "{err_log}"
        );
        assert!(
            err_log.contains("lvl=eror msg=vm-failure subsystem=vm"),
            "{err_log}"
        );
    }

    #[test]
    fn build_logging_subscriber_writes_logfmt_to_main_and_error_files() {
        let dir = tempfile::tempdir().unwrap();
        let (subscriber, handle) = build_logging_subscriber(dir.path(), "dbug").unwrap();
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(target: targets::CHAIN, height = 1u64, "synced");
            tracing::error!(target: targets::CHAIN, reason = "bad hash", "rejected");
        });
        handle.flush().unwrap();

        let main_log = fs::read_to_string(dir.path().join("log/zenon.log")).unwrap();
        let err_log = fs::read_to_string(dir.path().join("log/error/zenon.error.log")).unwrap();
        assert!(
            main_log.contains("lvl=dbug msg=synced height=1"),
            "{main_log}"
        );
        assert!(
            main_log.contains("lvl=eror msg=rejected reason=\"bad hash\""),
            "{main_log}"
        );
        assert!(!err_log.contains("lvl=dbug"), "{err_log}");
        assert!(
            err_log.contains("lvl=eror msg=rejected reason=\"bad hash\""),
            "{err_log}"
        );
    }
}
