//! The outer layer of a JSON-RPC payload: finding the value in it, reading the members of a
//! request, and writing a reply. Rules, texts and bytes are those of go-zenon-v1's
//! `internal/rpc/batch.go`.
//!
//! Everything works on raw bytes. A request may hold text that is not UTF-8, and its id is
//! repeated in the reply byte for byte.

use std::ops::Range;

use super::decode::{string, value_end, Members};
use super::errors::RpcCallError;
use super::raw::{
    compact_into, exceeds_max_depth, match_field, scan_value, RawJson, ScanError, NULL,
};
use super::service::Params;

/// Why a payload holds no JSON value.
#[derive(Debug, PartialEq)]
pub(crate) struct NotJson {
    pub(crate) reason: String,
    /// The payload may be the beginning of a value.
    pub(crate) truncated: bool,
}

impl NotJson {
    pub(crate) fn error(&self) -> RpcCallError {
        RpcCallError::parse_error(format!("parse error: {}", self.reason))
    }
}

/// Strips what Unicode calls white space, not only what JSON does (`bytes.TrimSpace`).
fn trim_space(mut raw: &[u8]) -> &[u8] {
    // No white space character is longer than three bytes.
    let space = |part: &[u8]| std::str::from_utf8(part).is_ok_and(|text| text.trim().is_empty());
    let widths = |raw: &[u8]| 1..=raw.len().min(3);
    while let Some(width) = widths(raw).find(|width| space(&raw[..*width])) {
        raw = &raw[width..];
    }
    while let Some(width) = widths(raw).find(|width| space(&raw[raw.len() - width..])) {
        raw = &raw[..raw.len() - width];
    }
    raw
}

/// Whether `payload` holds nothing at all.
pub(crate) fn is_blank(payload: &[u8]) -> bool {
    trim_space(payload).is_empty()
}

/// Finds the first JSON value in `payload`; whatever follows it is ignored
/// (`extractFirstJSONValue`).
pub(crate) fn first_value(payload: &[u8]) -> Result<Range<usize>, NotJson> {
    let trimmed = trim_space(payload);
    let start = trimmed.as_ptr() as usize - payload.as_ptr() as usize;
    if trimmed.is_empty() {
        return Err(NotJson {
            reason: "empty request body".to_owned(),
            truncated: true,
        });
    }
    match scan_value(trimmed, 0) {
        Ok(end) => Ok(start..start + end),
        Err(_) if exceeds_max_depth(trimmed) => Err(NotJson {
            reason: "jsonx: maximum JSON nesting depth exceeded".to_owned(),
            truncated: false,
        }),
        Err(err) => Err(NotJson {
            truncated: err == ScanError::Eof,
            reason: match err {
                _ if matches!(trimmed[0], b'{' | b'[') => "jsonx: invalid JSON syntax".to_owned(),
                ScanError::Eof => "unexpected EOF".to_owned(),
                other => other.to_string(),
            },
        }),
    }
}

/// What a request object asks for.
#[derive(Debug)]
pub(crate) enum Request<'a> {
    /// It has a result or an error, so it answers something; it is not answered itself.
    Reply,
    Invalid {
        id: &'a [u8],
        error: RpcCallError,
    },
    /// Without an id it is a notification.
    Call {
        id: Option<&'a [u8]>,
        method: String,
        params: Params,
    },
}

/// The members of a request object as they stand in the payload. An absent one is empty, but an
/// absent method is `null`.
struct Envelope<'a> {
    id: &'a [u8],
    method: &'a [u8],
    params: &'a [u8],
    result: &'a [u8],
    error: &'a [u8],
}

impl<'a> Envelope<'a> {
    fn new(object: &'a [u8]) -> Self {
        let mut envelope = Self {
            id: &[],
            method: NULL,
            params: &[],
            result: &[],
            error: &[],
        };
        let mut members = Members::new(object, 0);
        while let Some(name) = members.next_name() {
            let start = members.pos;
            members.pos = value_end(object, start);
            let value = &object[start..members.pos];
            match match_field(&name, &["id", "method", "params", "result", "error"]) {
                Some("id") => envelope.id = value,
                Some("method") => envelope.method = value,
                Some("params") => envelope.params = value,
                Some("result") => envelope.result = value,
                Some("error") => envelope.error = value,
                _ => {}
            }
        }
        envelope
    }

    /// The id if it can be repeated in a reply: anything but an object or an array.
    fn valid_id(&self) -> Option<&'a [u8]> {
        (!matches!(self.id.first(), None | Some(b'{' | b'['))).then_some(self.id)
    }

    fn is_reply(&self) -> bool {
        let failed = !self.error.is_empty() && self.error != NULL;
        self.valid_id().is_some() && (!self.result.is_empty() || failed)
    }
}

impl<'a> Request<'a> {
    /// Reads the JSON object `object`, which starts with its brace. The `jsonrpc` member is
    /// ignored.
    pub(crate) fn new(object: &'a [u8]) -> Self {
        let envelope = Envelope::new(object);
        let invalid = |reason: String| Self::Invalid {
            id: envelope.valid_id().unwrap_or(NULL),
            error: RpcCallError::invalid_request(reason),
        };
        let method = match string(envelope.method) {
            Ok(method) => method.unwrap_or_default(),
            Err(err) => return invalid(format!("invalid request: {}", err.message())),
        };
        if method.is_empty() {
            return if envelope.is_reply() {
                Self::Reply
            } else {
                invalid("missing method".to_owned())
            };
        }
        if !envelope.id.is_empty() && envelope.valid_id().is_none() {
            return invalid("invalid request id".to_owned());
        }
        let params = (!envelope.params.is_empty()).then(|| RawJson::from_bytes(envelope.params));
        Self::Call {
            id: envelope.valid_id(),
            method,
            params: Params::new(params),
        }
    }
}

/// The id a batch element is refused with, without reading more of it: `None` if the element is
/// not to be answered.
pub(crate) fn refused_id(element: &[u8]) -> Option<&[u8]> {
    if element[0] != b'{' {
        return Some(NULL);
    }
    let envelope = Envelope::new(element);
    (!envelope.id.is_empty()).then(|| envelope.valid_id().unwrap_or(NULL))
}

fn reply(id: &[u8], member: &str, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + value.len() + 48);
    out.extend_from_slice(br#"{"jsonrpc":"2.0","id":"#);
    compact_into(&mut out, id);
    out.extend_from_slice(format!(",\"{member}\":").as_bytes());
    compact_into(&mut out, value);
    out.push(b'}');
    out
}

/// Writes the answer to the request with this `id`, which is valid JSON.
pub(crate) fn encode_reply(id: &[u8], outcome: &Result<RawJson, RpcCallError>) -> Vec<u8> {
    match outcome {
        Ok(result) => reply(id, "result", result.get().as_bytes()),
        Err(err) => encode_error(id, err),
    }
}

/// Writes the refusal of the request with this `id`, which is valid JSON.
pub(crate) fn encode_error(id: &[u8], err: &RpcCallError) -> Vec<u8> {
    let error = serde_json::to_vec(&err.to_json_error()).unwrap_or_else(|_| NULL.to_vec());
    reply(id, "error", &error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trimming_follows_unicode() {
        for (raw, trimmed) in [
            ("", ""),
            (" \t\r\n\u{b}\u{c}", ""),
            ("\u{85}\u{a0}\u{1680}\u{2003}\u{2028}\u{3000}", ""),
            ("\u{a0} {} \u{2029}", "{}"),
            ("\u{feff}{}", "\u{feff}{}"),
            ("\u{200b}", "\u{200b}"),
        ] {
            assert_eq!(trim_space(raw.as_bytes()), trimmed.as_bytes(), "{raw:?}");
        }
        // Not UTF-8, though the bytes end like white space.
        assert_eq!(trim_space(b" \xa0 "), b"\xa0");
        assert_eq!(trim_space(b"\x80\x83"), b"\x80\x83");
    }

    #[test]
    fn a_payload_cut_off_is_told_from_a_wrong_one() {
        for (payload, truncated) in [
            ("", true),
            ("{", true),
            (r#"{"a":"#, true),
            (r#"["a"#, true),
            ("tru", true),
            ("1e", true),
            ("[1,]", false),
            ("trx", false),
            ("\u{feff}{}", false),
        ] {
            let err = first_value(payload.as_bytes()).unwrap_err();
            assert_eq!(err.truncated, truncated, "{payload:?}");
        }
        let deep = first_value("[".repeat(10_001).as_bytes()).unwrap_err();
        assert!(!deep.truncated);
    }

    #[test]
    fn what_follows_the_first_value_is_ignored() {
        for (payload, value) in [
            ("\u{a0}{} {", "{}"),
            ("[1]x", "[1]"),
            ("01", "0"),
            ("truex", "true"),
        ] {
            assert_eq!(&payload[first_value(payload.as_bytes()).unwrap()], value);
        }
    }
}
