//! Decoding of JSON parameters by Go's rules and with go-zenon-v1's error texts
//! (`internal/rpc/types.go`, on top of Go 1.26's `encoding/json`).
//!
//! Every function takes values that have passed [`scan_value`]; `raw` starts at the value's
//! first byte. `null` leaves a Go variable as it is, which `Ok(None)` stands for.

use zenon_common::encoding::base64::decode_base64;
use zenon_common::types::{Address, Hash, TypeError, ZenonTokenStandard, HASH_SIZE};

use super::errors::RpcCallError;
use super::raw::{scan_string, scan_value, skip_ws, unquote, Elements};
use super::service::Args;

/// Longest client text repeated in an error message (`maxEchoBytes`).
const MAX_ECHO_BYTES: usize = 128;

/// Longest text that is read as an address or a token standard (`DecodeBech32WithVersion`).
const MAX_BECH32_BYTES: usize = 90;

/// The most bytes that a string literal spends on one byte of its text.
const MAX_ESCAPE_BYTES: usize = "\\u0030".len();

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
pub enum DecodeError {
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

    /// Puts `context` before the text of an error that is not about the JSON type.
    pub(crate) fn about(self, context: &str) -> Self {
        match self {
            Self::Text(text) => Self::Text(format!("{context}: {text}")),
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

    /// The next member's name, or `None` past the closing brace. Of one too long to be known,
    /// only a beginning.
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
        let name = text_within(&self.raw[self.pos..end], MAX_ECHO_BYTES);
        self.pos = skip_ws(self.raw, end); // the colon
        self.pos = skip_ws(self.raw, self.pos + 1);
        Some(name)
    }
}

pub(crate) fn string(raw: &[u8]) -> Result<Option<String>, DecodeError> {
    string_by(raw, |literal| unquote(literal))
}

/// Like [`string`], for a text of which no more than [`MAX_ECHO_BYTES`] matter: a name to look up
/// and to repeat in an error message. Of a longer one, this is a beginning that is longer too.
pub(crate) fn name(raw: &[u8]) -> Result<Option<String>, DecodeError> {
    string_by(raw, |literal| text_within(literal, MAX_ECHO_BYTES))
}

fn string_by(
    raw: &[u8],
    unquote: impl FnOnce(&[u8]) -> String,
) -> Result<Option<String>, DecodeError> {
    match raw.first() {
        Some(b'n') => Ok(None),
        Some(b'"') => Ok(Some(unquote(raw))),
        _ => Err(DecodeError::kind(raw)),
    }
}

/// The text of a string literal if it has at most `longest` bytes. Otherwise a part of it, which
/// has more than `longest` bytes too and is the same up to there. It costs no more to refuse a
/// text for its length than to read the longest one that is accepted.
fn text_within(literal: &[u8], longest: usize) -> String {
    let enough = 1 + (longest + 1) * MAX_ESCAPE_BYTES;
    if literal.len() <= enough {
        return unquote(literal);
    }
    let mut end = 1;
    while end < enough {
        end += match &literal[end..] {
            [b'\\', b'u', ..] => MAX_ESCAPE_BYTES,
            [b'\\', ..] => 2,
            _ => 1,
        };
    }
    unquote([&literal[..end], b"\"".as_slice()].concat())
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
fn byte_array(raw: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let mut first_error = FirstTypeError::default();
    let bytes = Elements::new(raw).map(|(start, end)| {
        let mut byte = 0;
        first_error.set("", &mut byte, unsigned(&raw[start..end], u8::MAX.into()));
        byte as u8
    });
    let bytes = bytes.collect();
    first_error.into_result().map(|()| bytes)
}

/// Reads bytes given in base64 or as an array of numbers (`B64Bytes`).
pub(crate) fn bytes(raw: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let decoded = if raw[0] == b'[' {
        byte_array(raw)
    } else {
        match string(raw) {
            Ok(None) => return Ok(Vec::new()),
            Ok(Some(text)) => return decode_base64(&text).map_err(DecodeError::text),
            Err(err) => Err(err),
        }
    };
    decoded.map_err(|err| DecodeError::Text(format!("invalid base64 value: {}", err.message())))
}

/// The offset just past the value at `pos`.
pub(crate) fn value_end(raw: &[u8], pos: usize) -> usize {
    // The value is known to be valid, so the fallback, which ends every loop, is never taken.
    scan_value(raw, pos).unwrap_or(raw.len())
}

/// Like [`string`], for the text of a hash. Of one that is refused for its length, only a beginning.
fn hash_text(raw: &[u8]) -> Result<Option<String>, DecodeError> {
    string_by(raw, |literal| text_within(literal, 2 * HASH_SIZE))
}

/// Like [`hash_text`], for the text of an address or a token standard.
pub(crate) fn bech32_text(raw: &[u8]) -> Result<Option<String>, DecodeError> {
    string_by(raw, |literal| text_within(literal, MAX_BECH32_BYTES))
}

fn parsed<T>(
    text: Option<String>,
    parse: impl FnOnce(&str) -> Result<T, TypeError>,
) -> Result<Option<T>, DecodeError> {
    text.map(|text| parse(&text))
        .transpose()
        .map_err(DecodeError::text)
}

pub(crate) fn hash(raw: &[u8]) -> Result<Option<Hash>, DecodeError> {
    parsed(hash_text(raw)?, Hash::from_hex)
}

/// The first `max` elements of an array and the number of all its elements. No more than `max`
/// are ever held.
fn first_elements(raw: &[u8], max: usize) -> (Vec<(usize, usize)>, usize) {
    let mut elements = Elements::new(raw);
    let kept: Vec<_> = elements.by_ref().take(max).collect();
    let count = kept.len() + elements.count();
    (kept, count)
}

/// A list of at most `max` hashes (`decodeHashListArg`); a `null` entry is the zero hash. All
/// entries are counted for the error message, before any is decoded.
fn hash_list(raw: &[u8], max: usize) -> Result<Vec<Hash>, DecodeError> {
    match raw.first() {
        Some(b'[') => {}
        Some(b'n') => return Ok(Vec::new()),
        _ => return Err(DecodeError::kind(raw)),
    }
    let (kept, count) = first_elements(raw, max);
    if count > max {
        return Err(DecodeError::Rpc(RpcCallError::default_code(format!(
            "hashes count {count} exceeds max {max}"
        ))));
    }
    let entries = kept.into_iter().enumerate();
    entries
        .map(|(i, (start, end))| {
            hash(&raw[start..end])
                .map(Option::unwrap_or_default)
                .map_err(|err| err.about(&format!("invalid hash at index {i}")))
        })
        .collect()
}

pub(crate) fn address(raw: &[u8]) -> Result<Option<Address>, DecodeError> {
    parsed(bech32_text(raw)?, Address::parse)
}

pub(crate) fn token_standard(raw: &[u8]) -> Result<Option<ZenonTokenStandard>, DecodeError> {
    parsed(bech32_text(raw)?, ZenonTokenStandard::parse)
}

/// Decodes argument `index` as a list of at most `max` hashes.
pub(crate) fn decode_hash_list(
    args: &Args,
    index: usize,
    max: usize,
) -> Result<Vec<Hash>, RpcCallError> {
    let raw = args.get(index).unwrap_or("null");
    hash_list(raw.as_bytes(), max).map_err(|err| err.into_argument_error(index))
}

/// A type that a positional argument can have.
pub trait FromArg: Default {
    /// Decodes the JSON value `raw`; `None` for `null`.
    fn from_arg(raw: &[u8]) -> Result<Option<Self>, DecodeError>;
}

impl FromArg for u32 {
    fn from_arg(raw: &[u8]) -> Result<Option<Self>, DecodeError> {
        number(raw, |digits| digits.parse().ok())
    }
}

impl FromArg for u64 {
    fn from_arg(raw: &[u8]) -> Result<Option<Self>, DecodeError> {
        number(raw, |digits| digits.parse().ok())
    }
}

impl FromArg for i64 {
    fn from_arg(raw: &[u8]) -> Result<Option<Self>, DecodeError> {
        number(raw, |digits| digits.parse().ok())
    }
}

impl FromArg for String {
    fn from_arg(raw: &[u8]) -> Result<Option<Self>, DecodeError> {
        string(raw)
    }
}

/// The name or the id of a subscription. No known one is longer than [`MAX_ECHO_BYTES`], so a
/// longer one is decoded no further than an error message repeats it.
#[derive(Debug, Default)]
pub(crate) struct Name(pub(crate) String);

impl FromArg for Name {
    fn from_arg(raw: &[u8]) -> Result<Option<Self>, DecodeError> {
        Ok(name(raw)?.map(Self))
    }
}

impl FromArg for Address {
    fn from_arg(raw: &[u8]) -> Result<Option<Self>, DecodeError> {
        address(raw).map_err(|err| err.about("invalid address"))
    }
}

impl FromArg for Hash {
    fn from_arg(raw: &[u8]) -> Result<Option<Self>, DecodeError> {
        hash(raw).map_err(|err| err.about("invalid hash"))
    }
}

impl FromArg for ZenonTokenStandard {
    fn from_arg(raw: &[u8]) -> Result<Option<Self>, DecodeError> {
        token_standard(raw).map_err(|err| err.about("invalid token standard"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::server::raw::RawJson;
    use crate::rpc::server::service::{decode_params, Params};

    fn params(raw: &str) -> Params {
        Params::new(Some(RawJson::from_validated(raw)))
    }

    /// Port of Go `TestDecodeParams*` (`decode_params_test.go`).
    #[test]
    fn params_are_taken_apart_within_the_accepted_count() {
        let taken = |raw: &str, min, max| {
            decode_params(&params(raw), min, max)
                .map(|args| {
                    let all = (0..args.len()).filter_map(|i| args.get(i));
                    all.map(str::to_owned).collect::<Vec<_>>()
                })
                .map_err(|err| (err.code(), err.message()))
        };
        let refused = |text: &str| Err((-32602, text.to_owned()));

        assert!(decode_params(&Params::default(), 0, 0).unwrap().is_empty());
        assert!(taken("null", 0, 0).unwrap().is_empty());
        assert!(taken("[ ]", 0, 0).unwrap().is_empty());
        assert_eq!(
            taken(r#"[ 1 , "a,]" ,{"b":[2,3]},[4,[5]], null ]"#, 5, 5).unwrap(),
            ["1", r#""a,]""#, r#"{"b":[2,3]}"#, "[4,[5]]", "null"]
        );
        assert_eq!(taken("[1]", 1, 2).unwrap(), ["1"]);

        for raw in [r#"{"a":1}"#, r#""x""#, "5", "true"] {
            let want = refused("invalid params: expected JSON array");
            assert_eq!(taken(raw, 0, 2), want, "{raw}");
        }
        for raw in ["null", "[]", "[1]"] {
            let want = refused("too few arguments, want at least 2");
            assert_eq!(taken(raw, 2, 3), want, "{raw}");
        }
        let want = refused("too many arguments, want at most 1");
        assert_eq!(taken("[1,2]", 1, 1), want);
        let want = refused("too many arguments, want at most 0");
        assert_eq!(taken("[null]", 0, 0), want);
    }

    /// What follows the first surplus argument is not JSON here, so reading on would show: the
    /// array would seem to end there.
    #[test]
    fn params_are_not_read_past_the_first_surplus_argument() {
        for max in 0..6 {
            let raw = format!("[{}?", "0,".repeat(max));
            let err = decode_params(&params(&raw), 0, max).unwrap_err();
            let want = format!("too many arguments, want at most {max}");
            assert_eq!(err.message(), want);
        }
    }

    #[test]
    fn a_hash_list_is_counted_without_being_held() {
        let list = format!("[{}7]", "7,".repeat(999_999));
        let (kept, count) = first_elements(list.as_bytes(), 1024);
        assert_eq!((kept.len(), count), (1024, 1_000_000));
        assert!(kept.capacity() <= 2048, "{}", kept.capacity());
        assert_eq!(
            hash_list(list.as_bytes(), 1024).unwrap_err().message(),
            "hashes count 1000000 exceeds max 1024"
        );
    }

    /// Port of Go `TestDecodeHashListArg*` (`hash_list_test.go`). The refusals are compared in
    /// `rpc_v1_parity.rs`.
    #[test]
    fn a_hash_list_keeps_order_and_reads_null_as_the_zero_hash() {
        let hashes: Vec<Hash> = (0..1024u32).map(|i| Hash::new(&i.to_be_bytes())).collect();
        let mut entries: Vec<String> = hashes.iter().map(|h| format!("\"{h}\"")).collect();
        let mut want = hashes.clone();
        entries[7] = "null".to_owned();
        want[7] = Hash::ZERO;
        entries[9] = entries[9].to_uppercase();
        let escaped: String = hashes[1023]
            .to_string()
            .bytes()
            .map(|digit| format!("\\u{digit:04x}"))
            .collect();
        entries[1023] = format!("\"{escaped}\"");
        assert_eq!(entries[1023].len(), 64 * 6 + 2);
        let list = format!("[ {} ]", entries.join(" , "));
        assert_eq!(hash_list(list.as_bytes(), 1024).unwrap(), want);
    }

    /// However a text is written, `text_within` tells the same about it as the whole text does.
    #[test]
    fn no_more_of_a_text_is_decoded_than_matters() {
        let written = [
            ("s", "s"),
            ("\\n", "\n"),
            ("\\\\", "\\"),
            ("\\\"", "\""),
            ("\\u0073", "s"),
            ("\\u20ac", "€"),
            ("€", "€"),
            ("😀", "😀"),
            ("\\ud83d\\ude00", "😀"),
            ("\\ud83d", "\u{FFFD}"),
        ];
        for (unit, character) in written {
            for longest in [34, 64, 90, 128] {
                for pad in 0..6 {
                    for count in [0, 1, longest / 6, longest - 6, longest, longest + 1, 20_000] {
                        let whole = "a".repeat(pad) + &character.repeat(count);
                        let literal = format!("\"{}{}\"", "a".repeat(pad), unit.repeat(count));
                        let read = text_within(literal.as_bytes(), longest);
                        let what = format!("{pad} and {count} of {unit}, at most {longest}");
                        if whole.len() <= longest {
                            assert_eq!(read, whole, "{what}");
                            continue;
                        }
                        assert!(read.len() > longest, "{what}: {}", read.len());
                        assert!(read.len() <= (longest + 2) * 6, "{what}: {}", read.len());
                        let same = whole.bytes().zip(read.bytes()).take_while(|(a, b)| a == b);
                        assert!(same.count() >= longest, "{what}: {read}");
                        assert!(longest < 128 || echo(&read) == echo(&whole), "{what}");
                    }
                }
            }
        }
    }

    /// What is compared, looked up or repeated goes through `text_within`.
    #[test]
    fn long_arguments_are_refused_as_their_beginnings_are() {
        let long = format!("\"{}\"", "\\u0073".repeat(1 << 20));
        let Name(read) = Name::from_arg(long.as_bytes()).unwrap().unwrap();
        assert!((129..1000).contains(&read.len()), "{}", read.len());

        let read = bech32_text(long.as_bytes()).unwrap().unwrap();
        assert!((91..700).contains(&read.len()), "{}", read.len());

        let object = format!("{{{long}:1,\"id\":2}}");
        let mut members = Members::new(object.as_bytes(), 0);
        let read = members.next_name().unwrap();
        assert!((129..1000).contains(&read.len()), "{}", read.len());
        members.pos = value_end(object.as_bytes(), members.pos);
        assert_eq!(members.next_name().unwrap(), "id");
    }

    /// Port of Go `TestTruncateForEcho*` (`echo_bound_test.go`).
    #[test]
    fn echoed_text_is_cut_between_characters() {
        let longest = "embedded.bridge.getAllWrapTokenRequestsByToAddressNetworkClassAndChainId";
        for text in ["", longest, &"m".repeat(128), &"é".repeat(64)] {
            assert_eq!(echo(text), text);
        }
        assert_eq!(echo(&"a".repeat(129)), "a".repeat(128) + "...");
        for (character, width) in [('é', 2), ('€', 3), ('😀', 4)] {
            for pad in 128 - width - 1..=129 {
                let head = "a".repeat(pad);
                let text = format!("{head}{character}bbbbbbbb");
                let kept: String = if pad + width > 128 {
                    head[..pad.min(128)].to_owned()
                } else {
                    text[..128].to_owned()
                };
                assert_eq!(echo(&text), kept + "...", "{character} at {pad}");
            }
        }
    }
}
