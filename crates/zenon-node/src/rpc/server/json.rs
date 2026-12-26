//! JSON-RPC 2.0 message framing, batch parsing, argument helpers, and stream codec.
//!
//! 1:1 port of Go `rpc/server/json.go`.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::BoxFuture;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex as AsyncMutex;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex as SyncMutex;

use crate::rpc::server::errors::{JsonError, RpcCallError};
use crate::rpc::server::raw::{
    array_elements, first_json_value, go_compact, match_field, object_members, unquote, RawJson,
};
use crate::rpc::server::types::{CodecReadError, JsonWriter, ServerCodec};

pub const VSN: &str = "2.0";
pub const SERVICE_METHOD_SEPARATOR: &str = ".";
pub const SUBSCRIBE_METHOD_SUFFIX: &str = ".subscribe";
pub const UNSUBSCRIBE_METHOD_SUFFIX: &str = ".unsubscribe";
pub const NOTIFICATION_METHOD_SUFFIX: &str = ".subscription";

/// Default timeout bounding a single codec write when no deadline is set.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum number of calls allowed in a single JSON-RPC batch.
pub const MAX_BATCH_REQUESTS: usize = 1000;

/// Maximum accumulated response payload bytes for a single JSON-RPC batch.
pub const MAX_BATCH_RESPONSE_BYTES: usize = 25 * 1000 * 1000;

/// Creates a `RawValue` representing JSON `null`.
pub fn raw_null() -> RawJson {
    RawJson::null()
}

/// Custom deserializer that distinguishes an absent field (`None`) from an explicit
/// JSON `null` (`Some(RawValue("null"))`), matching Go `json.RawMessage` semantics.
fn deserialize_some_raw<'de, D>(deserializer: D) -> Result<Option<Box<RawValue>>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Box::<RawValue>::deserialize(deserializer)?;
    Ok(Some(raw))
}

/// Wire payload of `<namespace>.subscription` notification `params` (client side).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubscriptionResult {
    #[serde(rename = "subscription")]
    pub id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_some_raw"
    )]
    pub result: Option<Box<RawValue>>,
}

/// A JSON-RPC 2.0 request, notification, successful response, or error response.
///
/// `id`, `params`, and `result` are kept verbatim (Go `json.RawMessage`), so ids such as
/// `123456789012345678901234567890`, `1e2`, or `"\ud800"` are echoed byte-for-byte.
#[derive(Debug, Clone, Default)]
pub struct JsonRpcMessage {
    pub version: String,
    pub id: Option<RawJson>,
    pub method: String,
    pub params: Option<RawJson>,
    pub error: Option<JsonError>,
    pub result: Option<RawJson>,
}

impl JsonRpcMessage {
    pub fn is_notification(&self) -> bool {
        self.id.is_none() && !self.method.is_empty()
    }

    pub fn is_call(&self) -> bool {
        self.has_valid_id() && !self.method.is_empty()
    }

    pub fn is_response(&self) -> bool {
        self.has_valid_id()
            && self.method.is_empty()
            && self.params.is_none()
            && (self.result.is_some() || self.error.is_some())
    }

    pub fn has_valid_id(&self) -> bool {
        match self.id.as_ref() {
            Some(raw) => {
                let s = raw.get();
                !s.is_empty() && !s.starts_with('{') && !s.starts_with('[')
            }
            None => false,
        }
    }

    pub fn is_subscribe(&self) -> bool {
        self.method.ends_with(SUBSCRIBE_METHOD_SUFFIX)
    }

    pub fn is_unsubscribe(&self) -> bool {
        self.method.ends_with(UNSUBSCRIBE_METHOD_SUFFIX)
    }

    pub fn namespace(&self) -> &str {
        match self.method.rfind(SERVICE_METHOD_SEPARATOR) {
            Some(idx) => &self.method[..idx],
            None => "",
        }
    }

    pub fn id_str(&self) -> &str {
        self.id.as_ref().map(RawJson::get).unwrap_or("")
    }

    /// Byte size of the result or error payload used for `MAX_BATCH_RESPONSE_BYTES` accounting.
    pub fn payload_size(&self) -> usize {
        let mut size = self.result.as_ref().map(|r| r.get().len()).unwrap_or(0);
        if let Some(err) = &self.error {
            if let Ok(enc) = serde_json::to_vec(err) {
                size += enc.len();
            }
        }
        size
    }

    pub fn error_response(&self, err: &RpcCallError) -> Self {
        let mut resp = error_message(err);
        resp.id = self.id.clone();
        resp
    }

    pub fn response(&self, result: &impl Serialize) -> Self {
        match RawJson::from_serialize(result) {
            Ok(enc) => self.raw_response(enc),
            Err(err) => self.error_response(&RpcCallError::default_code(err.to_string())),
        }
    }

    /// Answers with an already encoded result.
    pub fn raw_response(&self, result: RawJson) -> Self {
        Self {
            version: VSN.to_owned(),
            id: self.id.clone(),
            result: Some(result),
            ..Self::default()
        }
    }

    /// Encodes the message exactly like Go `json.Marshal(*jsonrpcMessage)`: field order
    /// `jsonrpc`, `id`, `method`, `params`, `error`, `result`, `omitempty` semantics,
    /// raw fields embedded verbatim (compacted, HTML-escaped).
    pub fn encode(&self) -> String {
        let mut out = String::with_capacity(64);
        out.push('{');
        let mut first = true;
        let mut field = |out: &mut String, name: &str, value: &str| {
            if !first {
                out.push(',');
            }
            first = false;
            out.push('"');
            out.push_str(name);
            out.push_str("\":");
            out.push_str(value);
        };
        if !self.version.is_empty() {
            field(&mut out, "jsonrpc", &json_quote(&self.version));
        }
        if let Some(id) = &self.id {
            field(&mut out, "id", id.get());
        }
        if !self.method.is_empty() {
            field(&mut out, "method", &json_quote(&self.method));
        }
        if let Some(params) = &self.params {
            field(&mut out, "params", params.get());
        }
        if let Some(err) = &self.error {
            let enc = serde_json::to_string(err).unwrap_or_else(|_| "null".to_owned());
            field(&mut out, "error", &enc);
        }
        if let Some(result) = &self.result {
            field(&mut out, "result", result.get());
        }
        out.push('}');
        go_compact(&out)
    }
}

/// Encodes a JSON string literal for `s`.
pub(crate) fn json_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned())
}

/// Encodes a batch reply (JSON array of messages) like Go `json.Marshal([]*jsonrpcMessage)`.
pub fn encode_batch(msgs: &[JsonRpcMessage]) -> String {
    let mut out = String::from("[");
    for (i, m) in msgs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&m.encode());
    }
    out.push(']');
    out
}

impl fmt::Display for JsonRpcMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

impl Serialize for JsonRpcMessage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let raw = RawValue::from_string(self.encode()).map_err(serde::ser::Error::custom)?;
        raw.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for JsonRpcMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        Ok(decode_message(raw.get()))
    }
}

/// Builds a JSON-RPC 2.0 error message with `id: null`.
pub fn error_message(err: &RpcCallError) -> JsonRpcMessage {
    JsonRpcMessage {
        version: VSN.to_owned(),
        id: Some(raw_null()),
        error: Some(err.to_json_error()),
        ..JsonRpcMessage::default()
    }
}

/// Returns `true` when the first non-whitespace byte is `'['`.
pub fn is_batch(raw: &[u8]) -> bool {
    for &c in raw {
        if matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
            continue;
        }
        return c == b'[';
    }
    false
}

const MESSAGE_FIELDS: [&str; 6] = ["jsonrpc", "id", "method", "params", "error", "result"];

/// Decodes one validated JSON value into a [`JsonRpcMessage`] exactly like Go
/// `json.Unmarshal(raw, &jsonrpcMessage{})`:
/// - keys match struct tags exactly, else case-insensitively (Unicode simple folding);
/// - later duplicate keys overwrite earlier ones;
/// - a member whose JSON type does not fit its field leaves that field unchanged while
///   the remaining members are still decoded (so a valid `"id"` survives
///   `{"id":1,"method":123}`);
/// - non-object input yields the zero message.
pub(crate) fn decode_message(raw: &str) -> JsonRpcMessage {
    let mut msg = JsonRpcMessage::default();
    for (key_lit, value) in object_members(raw) {
        let key = unquote(key_lit);
        let Some(field) = match_field(&key, &MESSAGE_FIELDS) else {
            continue;
        };
        match field {
            "jsonrpc" => {
                if value.starts_with('"') {
                    msg.version = unquote(value);
                }
            }
            "method" => {
                if value.starts_with('"') {
                    msg.method = unquote(value);
                }
            }
            "id" => msg.id = Some(RawJson::from_validated(value)),
            "params" => msg.params = Some(RawJson::from_validated(value)),
            "result" => msg.result = Some(RawJson::from_validated(value)),
            "error" => {
                if value == "null" {
                    msg.error = None;
                } else if value.starts_with('{') {
                    let mut err = msg.error.take().unwrap_or_else(|| JsonError::new(0, ""));
                    decode_json_error_into(value, &mut err);
                    msg.error = Some(err);
                }
            }
            _ => {}
        }
    }
    msg
}

fn decode_json_error_into(raw: &str, err: &mut JsonError) {
    for (key_lit, value) in object_members(raw) {
        let key = unquote(key_lit);
        match match_field(&key, &["code", "message", "data"]) {
            Some("code") => {
                if let Ok(code) = value.parse::<i64>() {
                    err.code = code as i32;
                }
            }
            Some("message") => {
                if value.starts_with('"') {
                    err.message = unquote(value);
                }
            }
            Some("data") => {
                err.data = if value == "null" {
                    None
                } else {
                    serde_json::from_str(value).ok()
                };
            }
            _ => {}
        }
    }
}

/// Parses raw JSON bytes as either a single JSON-RPC message or a batch.
///
/// Validation is iterative (Go's 10,000-level nesting ceiling, no recursion limit), the
/// first JSON value is used and trailing bytes are ignored (Go `json.Decoder` semantics),
/// and `MAX_BATCH_REQUESTS` is enforced before elements past the limit are decoded.
/// Non-object elements (e.g. `null`, primitives) decode to `JsonRpcMessage::default()`.
pub fn parse_message(raw: &[u8]) -> Result<(Vec<JsonRpcMessage>, bool), CodecReadError> {
    let text = String::from_utf8_lossy(raw);
    let value = match first_json_value(text.as_bytes()) {
        Ok(Some(v)) => v,
        Ok(None) => {
            return Err(CodecReadError::Syntax(
                "unexpected end of JSON input".to_owned(),
            ))
        }
        Err(e) => return Err(CodecReadError::Syntax(e)),
    };
    // `value` is a sub-slice of `text` on char boundaries (JSON structural bytes are ASCII).
    let start = value.as_ptr() as usize - text.as_ptr() as usize;
    let value_str = &text[start..start + value.len()];

    if !is_batch(value) {
        return Ok((vec![decode_message(value_str)], false));
    }
    let ranges =
        array_elements(value, MAX_BATCH_REQUESTS).map_err(|()| CodecReadError::BatchTooLarge)?;
    let msgs = ranges
        .into_iter()
        .map(|(s, e)| decode_message(&value_str[s..e]))
        .collect();
    Ok((msgs, true))
}

/// Extracts the subscription name from the first element of a positional params array
/// (Go `parseSubscriptionName`).
pub fn parse_subscription_name(raw_args: Option<&RawJson>) -> Result<String, String> {
    let Some(raw) = raw_args else {
        return Err("non-array args".to_owned());
    };
    let text = raw.get();
    if !text.starts_with('[') {
        return Err("non-array args".to_owned());
    }
    let ranges =
        array_elements(text.as_bytes(), usize::MAX).map_err(|()| "non-array args".to_owned())?;
    match ranges.first() {
        Some(&(s, e)) if text[s..e].starts_with('"') => Ok(unquote(&text[s..e])),
        _ => Err("expected subscription name as first argument".to_owned()),
    }
}

/// Splits `params` into raw positional arguments matching Go's `parsePositionalArguments`:
/// - Absent or `null` params => no arguments.
/// - Non-array params => `"non-array args"`.
/// - Array params => each element kept verbatim (no depth-limited re-parse) for typed
///   per-index decoding.
pub fn parse_positional_params(raw_args: Option<&RawJson>) -> Result<Vec<RawJson>, RpcCallError> {
    let Some(raw) = raw_args else {
        return Ok(Vec::new());
    };
    let text = raw.get();
    if text == "null" {
        return Ok(Vec::new());
    }
    if !text.starts_with('[') {
        return Err(RpcCallError::invalid_params("non-array args"));
    }
    let ranges = array_elements(text.as_bytes(), usize::MAX)
        .map_err(|()| RpcCallError::invalid_params("non-array args"))?;
    Ok(ranges
        .into_iter()
        .map(|(s, e)| RawJson::from_validated(&text[s..e]))
        .collect())
}

/// Maximum byte length of a single JSON value read by `StreamCodec` (32 MiB, matching WS limit).
pub const MAX_STREAM_MESSAGE_SIZE: usize = 32 * 1024 * 1024;

/// Reads the next complete JSON value from an async buffered reader (supporting both
/// newline-delimited and concatenated JSON values, matching Go's `json.Decoder`),
/// bounded to [`MAX_STREAM_MESSAGE_SIZE`] bytes.
pub async fn read_next_json_value<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<Vec<u8>, CodecReadError> {
    read_next_json_value_with_limit(reader, MAX_STREAM_MESSAGE_SIZE).await
}

/// Reads the next complete JSON value from an async buffered reader with an explicit
/// maximum byte limit to prevent unbounded memory growth on malformed/unterminated frames.
pub async fn read_next_json_value_with_limit<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    max_bytes: usize,
) -> Result<Vec<u8>, CodecReadError> {
    let mut buf = Vec::new();
    let mut in_string = false;
    let mut escape = false;
    let mut depth: usize = 0;
    let mut started = false;
    let mut primitive = false;

    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| CodecReadError::Io(e.to_string()))?;
        if available.is_empty() {
            if !started {
                return Err(CodecReadError::Eof);
            }
            if primitive {
                return Ok(buf);
            }
            return Err(CodecReadError::Syntax("unexpected EOF".to_owned()));
        }

        let mut consumed = 0;
        let mut done = false;
        let mut exceeded = false;
        for &b in available {
            consumed += 1;
            if !started {
                if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                    continue;
                }
                if buf.len() >= max_bytes {
                    exceeded = true;
                    break;
                }
                started = true;
                buf.push(b);
                match b {
                    b'{' | b'[' => {
                        depth = 1;
                    }
                    b'"' => {
                        in_string = true;
                    }
                    b't' | b'f' | b'n' | b'-' | b'0'..=b'9' => {
                        primitive = true;
                    }
                    _ => {
                        reader.consume(consumed);
                        return Err(CodecReadError::Syntax(format!(
                            "invalid character '{}' looking for beginning of value",
                            b as char
                        )));
                    }
                }
                continue;
            }

            if primitive {
                if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'{' | b'[' | b'"') {
                    // Don't consume delimiter of next value unless whitespace.
                    if matches!(b, b'{' | b'[' | b'"') {
                        consumed -= 1;
                    }
                    done = true;
                    break;
                }
                if buf.len() >= max_bytes {
                    exceeded = true;
                    break;
                }
                buf.push(b);
                continue;
            }

            if buf.len() >= max_bytes {
                exceeded = true;
                break;
            }
            buf.push(b);
            if in_string {
                if escape {
                    escape = false;
                } else if b == b'\\' {
                    escape = true;
                } else if b == b'"' {
                    in_string = false;
                    if depth == 0 {
                        done = true;
                        break;
                    }
                }
            } else {
                match b {
                    b'"' => in_string = true,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            done = true;
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        reader.consume(consumed);
        if exceeded {
            return Err(CodecReadError::Io(format!(
                "message exceeds maximum size of {max_bytes} bytes"
            )));
        }
        if done {
            return Ok(buf);
        }
    }
}

/// Stream-based JSON-RPC `ServerCodec` (used for InProc, TCP, and Stdio transports).
pub struct StreamCodec<R, W> {
    remote: String,
    reader: AsyncMutex<BufReader<R>>,
    writer: Arc<AsyncMutex<Option<W>>>,
    close_token: CancellationToken,
    conn_closed: AtomicBool,
    fail_err: SyncMutex<Option<RpcCallError>>,
    write_timeout: Duration,
    on_close: SyncMutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl<R, W> StreamCodec<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    pub fn new(reader: R, writer: W, remote: impl Into<String>) -> Arc<Self> {
        Self::with_timeout(reader, writer, remote, DEFAULT_WRITE_TIMEOUT)
    }

    pub fn with_timeout(
        reader: R,
        writer: W,
        remote: impl Into<String>,
        write_timeout: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            remote: remote.into(),
            reader: AsyncMutex::new(BufReader::new(reader)),
            writer: Arc::new(AsyncMutex::new(Some(writer))),
            close_token: CancellationToken::new(),
            conn_closed: AtomicBool::new(false),
            fail_err: SyncMutex::new(None),
            write_timeout,
            on_close: SyncMutex::new(None),
        })
    }

    /// Sets an optional hook executed once on close (used by tests to simulate
    /// re-entrant or gated connection close).
    pub fn set_on_close<F: FnOnce() + Send + 'static>(&self, f: F) {
        *self.on_close.lock() = Some(Box::new(f));
    }

    pub fn failed(&self) -> Option<RpcCallError> {
        self.fail_err.lock().clone()
    }
}

impl<R, W> JsonWriter for StreamCodec<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    fn write_json(
        &self,
        cancel: CancellationToken,
        timeout: Option<Duration>,
        encoded: String,
    ) -> BoxFuture<'_, Result<(), RpcCallError>> {
        Box::pin(async move {
            if let Some(err) = self.failed() {
                return Err(err);
            }
            // Newline-terminated like Go's stream encoder.
            let mut bytes = encoded.into_bytes();
            bytes.push(b'\n');

            let dur = timeout.unwrap_or(self.write_timeout);
            let write_res = tokio::select! {
                _ = cancel.cancelled() => Err(RpcCallError::Transport("context canceled".to_owned())),
                _ = self.close_token.cancelled() => Err(RpcCallError::Transport("connection closed".to_owned())),
                res = tokio::time::timeout(dur, async {
                    let mut guard = self.writer.lock().await;
                    let Some(w) = guard.as_mut() else {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::BrokenPipe,
                            "connection closed",
                        ));
                    };
                    w.write_all(&bytes).await?;
                    w.flush().await
                }) => match res {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(e)) => Err(RpcCallError::Transport(e.to_string())),
                    Err(_) => Err(RpcCallError::Transport("i/o timeout".to_owned())),
                }
            };
            if let Err(ref err) = write_res {
                self.abort(err.clone());
            }
            write_res
        })
    }

    fn closed(&self) -> CancellationToken {
        self.close_token.clone()
    }

    fn remote_addr(&self) -> String {
        self.remote.clone()
    }

    fn abort(&self, err: RpcCallError) {
        {
            let mut guard = self.fail_err.lock();
            if guard.is_some() {
                return;
            }
            *guard = Some(err);
        }
        self.close();
    }
}

impl<R, W> ServerCodec for StreamCodec<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    fn read_batch(&self) -> BoxFuture<'_, Result<(Vec<JsonRpcMessage>, bool), CodecReadError>> {
        Box::pin(async move {
            let raw = tokio::select! {
                _ = self.close_token.cancelled() => return Err(CodecReadError::Eof),
                res = async {
                    let mut r = self.reader.lock().await;
                    read_next_json_value(&mut r).await
                } => res?,
            };
            parse_message(&raw)
        })
    }

    fn close(&self) {
        self.close_token.cancel();
        if self.conn_closed.swap(true, Ordering::AcqRel) {
            return;
        }
        // Shut down and drop the write half so `tokio::io::split(DuplexStream)` and TCP
        // streams immediately signal EOF to the peer even while `reader` is still held.
        let writer = Arc::clone(&self.writer);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut guard = writer.lock().await;
                if let Some(mut w) = guard.take() {
                    let _ = tokio::time::timeout(Duration::from_secs(1), w.shutdown()).await;
                }
            });
        } else if let Ok(mut guard) = self.writer.try_lock() {
            drop(guard.take());
        }
        let hook = self.on_close.lock().take();
        if let Some(f) = hook {
            f();
        }
    }
}
