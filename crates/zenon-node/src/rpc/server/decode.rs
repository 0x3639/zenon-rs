//! Decoding of JSON parameters by Go's rules and with go-zenon-v1's error texts
//! (`internal/rpc/types.go`, on top of Go 1.26's `encoding/json`).
//!
//! Every function takes values that have passed [`scan_value`]; `raw` starts at the value's
//! first byte. `null` leaves a Go variable as it is, which `Ok(None)` stands for.

use zenon_common::types::{Address, Hash, TypeError, ZenonTokenStandard};

use super::errors::RpcCallError;
use super::raw::{scan_string, scan_value, skip_ws, unquote};

/// Longest client text repeated in an error message (`maxEchoBytes`).
const MAX_ECHO_BYTES: usize = 128;

/// Shortens client text for an error message: whole characters within [`MAX_ECHO_BYTES`],
/// followed by `...` if anything is missing (`truncateForEcho`).
pub(crate) fn echo(text: &str) -> String {
    if text.len() <= MAX_ECHO_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_ECHO_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// Why a value was refused.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum DecodeError {
    /// `*json.UnmarshalTypeError`: a value of another kind, or a number that does not fit.
    Type { value: String, field: String },
    /// Any other error, as its text.
    Text(String),
    /// `*RPCError`: passed to the client unchanged.
    Rpc(RpcCallError),
}

impl DecodeError {
    pub(crate) fn text(err: impl ToString) -> Self {
        Self::Text(err.to_string())
    }

    /// The error for a value of `raw`'s kind where another kind is wanted.
    pub(crate) fn kind(raw: &[u8]) -> Self {
        let kind = match raw.first() {
            Some(b'"') => "string",
            Some(b'[') => "array",
            Some(b'{') => "object",
            Some(b't' | b'f') => "bool",
            _ => "number",
        };
        Self::Type {
            value: kind.to_owned(),
            field: String::new(),
        }
    }

    /// Names the struct field the value was meant for; only type errors carry it.
    pub(crate) fn in_field(self, name: &str) -> Self {
        match self {
            Self::Type { value, field } if field.is_empty() => Self::Type {
                value,
                field: name.to_owned(),
            },
            Self::Type { value, field } => Self::Type {
                value,
                field: format!("{name}.{field}"),
            },
            other => other,
        }
    }

    /// The message go-zenon-v1 makes of the error (`sanitizeJSONErr`).
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Type { value, field } if field.is_empty() => {
                format!("cannot unmarshal {value} into expected type")
            }
            Self::Type { value, field } => format!("cannot unmarshal {value} into field {field}"),
            Self::Text(text) => text.clone(),
            Self::Rpc(err) => err.message(),
        }
    }

    /// The error of the call whose argument `index` was refused.
    pub(crate) fn into_argument_error(self, index: usize) -> RpcCallError {
        match self {
            Self::Rpc(err) => err,
            other => RpcCallError::invalid_params(format!(
                "invalid argument {index}: {}",
                other.message()
            )),
        }
    }
}

/// The first type error of a struct. Go's decoder keeps it and goes on, so an error that stops
/// the decoder, wherever it comes, is reported instead.
#[derive(Default)]
pub(crate) struct FirstTypeError(Option<DecodeError>);

impl FirstTypeError {
    /// Stores a decoded member, or keeps the error.
    pub(crate) fn set<T>(
        &mut self,
        field: &str,
        target: &mut T,
        value: Result<Option<T>, DecodeError>,
    ) {
        match value {
            Ok(Some(value)) => *target = value,
            Ok(None) => {}
            Err(err) => self.keep(field, err),
        }
    }

    pub(crate) fn keep(&mut self, field: &str, err: DecodeError) {
        self.0.get_or_insert_with(|| err.in_field(field));
    }

    pub(crate) fn into_result(self) -> Result<(), DecodeError> {
        self.0.map_or(Ok(()), Err)
    }
}

/// The members of a JSON object, one after the other.
pub(crate) struct Members<'a> {
    raw: &'a [u8],
    /// Offset of the value of the member just named. The caller moves it past that value.
    pub(crate) pos: usize,
}

impl<'a> Members<'a> {
    /// Starts at the opening brace `raw[pos]`.
    pub(crate) fn new(raw: &'a [u8], pos: usize) -> Self {
        Self { raw, pos }
    }

    /// The next member's name, or `None` past the closing brace.
    pub(crate) fn next_name(&mut self) -> Option<String> {
        // The byte is the opening brace, a comma, or the closing brace.
        self.pos = skip_ws(self.raw, self.pos);
        if self.raw.get(self.pos) != Some(&b'}') {
            self.pos = skip_ws(self.raw, self.pos + 1);
        }
        if self.raw.get(self.pos) != Some(&b'"') {
            self.pos += 1;
            return None;
        }
        let end = scan_string(self.raw, self.pos).ok()?;
        let name = unquote(&self.raw[self.pos..end]);
        self.pos = skip_ws(self.raw, end); // the colon
        self.pos = skip_ws(self.raw, self.pos + 1);
        Some(name)
    }
}

pub(crate) fn string(raw: &[u8]) -> Result<Option<String>, DecodeError> {
    match raw.first() {
        Some(b'n') => Ok(None),
        Some(b'"') => Ok(Some(unquote(raw))),
        _ => Err(DecodeError::kind(raw)),
    }
}

/// An unsigned integer of at most `max`.
pub(crate) fn unsigned(raw: &[u8], max: u64) -> Result<Option<u64>, DecodeError> {
    number(raw, |digits| digits.parse().ok().filter(|v| *v <= max))
}

fn number<T>(raw: &[u8], parse: impl Fn(&str) -> Option<T>) -> Result<Option<T>, DecodeError> {
    match raw.first() {
        Some(b'n') => Ok(None),
        Some(b'-' | b'0'..=b'9') => {
            let literal = std::str::from_utf8(raw).unwrap_or_default();
            parse(literal).map(Some).ok_or_else(|| DecodeError::Type {
                value: echo(&format!("number {literal}")),
                field: String::new(),
            })
        }
        _ => Err(DecodeError::kind(raw)),
    }
}

/// A `[]byte` written as an array of numbers.
pub(crate) fn byte_array(raw: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let mut bytes = Vec::new();
    let mut first_error = FirstTypeError::default();
    let mut pos = skip_ws(raw, 1);
    while raw.get(pos).is_some_and(|b| *b != b']') {
        let end = value_end(raw, pos);
        let mut byte = 0;
        first_error.set("", &mut byte, unsigned(&raw[pos..end], u8::MAX.into()));
        bytes.push(byte as u8);
        pos = skip_ws(raw, end);
        if raw.get(pos) == Some(&b',') {
            pos = skip_ws(raw, pos + 1);
        }
    }
    first_error.into_result().map(|()| bytes)
}

/// The offset just past the value at `pos`.
pub(crate) fn value_end(raw: &[u8], pos: usize) -> usize {
    // The value is known to be valid, so the fallback, which ends every loop, is never taken.
    scan_value(raw, pos).unwrap_or(raw.len())
}

fn parsed<T>(
    raw: &[u8],
    parse: impl FnOnce(&str) -> Result<T, TypeError>,
) -> Result<Option<T>, DecodeError> {
    string(raw)?
        .map(|text| parse(&text))
        .transpose()
        .map_err(DecodeError::text)
}

pub(crate) fn hash(raw: &[u8]) -> Result<Option<Hash>, DecodeError> {
    parsed(raw, Hash::from_hex)
}

pub(crate) fn address(raw: &[u8]) -> Result<Option<Address>, DecodeError> {
    parsed(raw, Address::parse)
}

pub(crate) fn token_standard(raw: &[u8]) -> Result<Option<ZenonTokenStandard>, DecodeError> {
    parsed(raw, ZenonTokenStandard::parse)
}
