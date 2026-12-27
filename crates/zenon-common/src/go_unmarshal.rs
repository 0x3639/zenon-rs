//! `encoding/json` decoding (Go 1.26) that reports mistakes in Go's own words.
//!
//! [`check_depth`] checks the syntax and the nesting of the whole document first, so nothing after
//! it can meet malformed JSON. [`Unmarshal`] then fills plain structs: a value of the wrong type is
//! remembered and decoding goes on, a repeated key merges into what is there, and keys match with
//! Unicode case folding.

use std::fmt;
use std::str::FromStr;

use crate::go_json::{
    match_go_field, scan_one_json_value_to_depth, GoJsonError, GoSliceBuf, JsonCursor,
};

/// `jsonx.CheckDepth`: exactly one well-formed value, at most `max_depth` deep. Returns it
/// without the surrounding whitespace. The first problem in document order is reported.
pub fn check_depth(data: &[u8], max_depth: usize) -> Result<&[u8], JsonError> {
    let value = scan_one_json_value_to_depth(data, max_depth).map_err(|err| match err {
        GoJsonError::DepthExceeded => "jsonx: maximum JSON nesting depth exceeded".into(),
        _ => JsonError::syntax(),
    })?;
    let start = data.len() - data.trim_ascii_start().len();
    let mut rest = JsonCursor::new(&data[start + value.len()..]);
    // For the scanner a leading zero is a whole number, for `jsonx` it is a mistake.
    if matches!(value, b"0" | b"-0") && rest.peek().is_some_and(|b| b.is_ascii_digit()) {
        return Err(JsonError::syntax());
    }
    rest.skip_ws();
    match rest.peek() {
        Some(_) => Err("jsonx: trailing tokens after top-level JSON value".into()),
        None => Ok(value),
    }
}

/// An error on its way up through the Go decoders.
pub enum JsonError {
    /// `*json.UnmarshalTypeError`: every `encoding/json` decoder it passes adds where it was.
    Type {
        value: String,
        target: &'static str,
        /// Struct type name (empty for an anonymous one) and dotted key path.
        field: Option<(&'static str, String)>,
    },
    Other(String),
}

pub type Decoded = Result<(), JsonError>;

impl JsonError {
    fn syntax() -> Self {
        "jsonx: invalid JSON syntax".into()
    }
}

impl From<&str> for JsonError {
    fn from(text: &str) -> Self {
        Self::Other(text.to_owned())
    }
}

/// Only for scanner errors, which [`check_depth`] has ruled out for the decoders.
impl From<GoJsonError> for JsonError {
    fn from(_: GoJsonError) -> Self {
        Self::syntax()
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Type {
                value,
                target,
                field: Some((name, path)),
            } => write!(
                f,
                "json: cannot unmarshal {value} into Go struct field {name}.{path} of type {target}"
            ),
            Self::Type { value, target, .. } => write!(
                f,
                "json: cannot unmarshal {value} into Go value of type {target}"
            ),
            Self::Other(text) => f.write_str(text),
        }
    }
}

/// Calls `f` with each value of the array, or each key and value of the object, in `raw`.
pub fn for_each_member<'a>(raw: &'a [u8], mut f: impl FnMut(&str, &'a [u8]) -> Decoded) -> Decoded {
    let mut cursor = JsonCursor::new(raw);
    let is_object = cursor.peek() == Some(b'{');
    cursor.advance();
    cursor.skip_ws();
    while !matches!(cursor.peek(), Some(b'}' | b']')) {
        let mut key = String::new();
        if is_object {
            key = cursor.parse_string()?;
            cursor.skip_ws();
            cursor.expect_byte(b':')?;
            cursor.skip_ws();
        }
        let start = cursor.pos();
        cursor.skip_value()?;
        f(&key, &raw[start..cursor.pos()])?;
        cursor.skip_ws();
        if cursor.peek() == Some(b',') {
            cursor.advance();
            cursor.skip_ws();
        }
    }
    Ok(())
}

/// A Go slice, where `None` is nil.
pub type Slice<T> = Option<GoSliceBuf<T>>;

/// State of one Go `json.Unmarshal` call.
#[derive(Default)]
pub struct Unmarshal {
    struct_name: Option<&'static str>,
    path: Vec<&'static str>,
    /// First value of the wrong type, reported if nothing stops decoding before the end.
    saved: Option<JsonError>,
}

impl Unmarshal {
    /// `json.Unmarshal(raw, dst)`, with `decode` for the type of `dst`.
    pub fn run<'a, T>(
        raw: &'a [u8],
        dst: &mut T,
        decode: impl FnOnce(&mut Self, &'a [u8], &mut T) -> Decoded,
    ) -> Decoded {
        let mut d = Self::default();
        decode(&mut d, raw, dst).map_err(|err| d.add_context(err))?;
        d.saved.map_or(Ok(()), Err)
    }

    fn add_context(&self, err: JsonError) -> JsonError {
        match (err, self.struct_name) {
            (
                JsonError::Type {
                    value,
                    target,
                    field,
                },
                Some(name),
            ) => {
                let mut path = self.path.join(".");
                if let Some((_, inner)) = field {
                    path = format!("{path}.{inner}");
                }
                JsonError::Type {
                    value,
                    target,
                    field: Some((name, path)),
                }
            }
            (err, _) => err,
        }
    }

    fn save_type_error(&mut self, value: String, target: &'static str) {
        if self.saved.is_none() {
            self.saved = Some(self.add_context(JsonError::Type {
                value,
                target,
                field: None,
            }));
        }
    }

    /// Records that `raw` cannot be a `target`; `null` never is a mistake.
    fn mismatch(&mut self, raw: &[u8], target: &'static str) -> Decoded {
        let value = match raw.first() {
            Some(b'n') => return Ok(()),
            Some(b'"') => "string",
            Some(b't' | b'f') => "bool",
            Some(b'[') => "array",
            Some(b'{') => "object",
            _ => "number",
        };
        self.save_type_error(value.to_owned(), target);
        Ok(())
    }

    pub fn integer<T: FromStr>(
        &mut self,
        raw: &[u8],
        dst: &mut T,
        target: &'static str,
    ) -> Decoded {
        if !matches!(raw.first(), Some(b'-' | b'0'..=b'9')) {
            return self.mismatch(raw, target);
        }
        let digits = String::from_utf8_lossy(raw);
        match digits.parse() {
            Ok(value) => *dst = value,
            Err(_) => self.save_type_error(format!("number {digits}"), target),
        }
        Ok(())
    }

    pub fn string(&mut self, raw: &[u8], dst: &mut impl From<String>) -> Decoded {
        if raw.first() != Some(&b'"') {
            return self.mismatch(raw, "string");
        }
        *dst = JsonCursor::new(raw).parse_string()?.into();
        Ok(())
    }

    pub fn boolean(&mut self, raw: &[u8], dst: &mut bool) -> Decoded {
        match raw {
            b"true" => *dst = true,
            b"false" => *dst = false,
            _ => return self.mismatch(raw, "bool"),
        }
        Ok(())
    }

    /// A struct with these `fields`. `name` is its type name, empty for an anonymous struct.
    pub fn fields<'a>(
        &mut self,
        raw: &'a [u8],
        name: &'static str,
        target: &'static str,
        fields: &[&'static str],
        mut decode: impl FnMut(&mut Self, &'static str, &'a [u8]) -> Decoded,
    ) -> Decoded {
        if raw.first() != Some(&b'{') {
            return self.mismatch(raw, target);
        }
        for_each_member(raw, |key, value| {
            let Some(index) = match_go_field(key, fields) else {
                return Ok(());
            };
            let outer = self.struct_name.replace(name);
            self.path.push(fields[index]);
            // After an error the position stays, for `add_context` in `run`.
            decode(self, fields[index], value)?;
            self.path.pop();
            self.struct_name = outer;
            Ok(())
        })
    }

    /// A `*T`: `null` clears it and anything else decodes into what it points to.
    pub fn pointer<T: Default>(
        &mut self,
        raw: &[u8],
        dst: &mut Option<T>,
        decode: impl FnOnce(&mut Self, &[u8], &mut T) -> Decoded,
    ) -> Decoded {
        if raw == b"null" {
            *dst = None;
            return Ok(());
        }
        decode(self, raw, dst.get_or_insert_with(T::default))
    }

    /// A `[]*T`, decoded over the elements an earlier occurrence of the key left behind.
    pub fn slice<T: Default>(
        &mut self,
        raw: &[u8],
        dst: &mut Slice<T>,
        target: &'static str,
        mut decode: impl FnMut(&mut Self, &[u8], &mut T) -> Decoded,
    ) -> Decoded {
        self.elements(raw, dst, target, |d, raw, slot| {
            d.pointer(raw, slot, &mut decode)
        })
    }

    /// A `[]string`, decoded over the old elements too: `null` keeps the one in its place.
    pub fn strings(&mut self, raw: &[u8], dst: &mut Slice<String>) -> Decoded {
        self.elements(raw, dst, "[]string", |d, raw, slot| {
            d.string(raw, slot.get_or_insert_default())
        })
    }

    fn elements<T>(
        &mut self,
        raw: &[u8],
        dst: &mut Slice<T>,
        target: &'static str,
        mut decode: impl FnMut(&mut Self, &[u8], &mut Option<T>) -> Decoded,
    ) -> Decoded {
        match raw.first() {
            Some(b'n') => *dst = None,
            Some(b'[') => {
                let slice = dst.get_or_insert_with(GoSliceBuf::default);
                let mut len = 0;
                for_each_member(raw, |_, value| {
                    let slot = slice.slot_mut(len);
                    len += 1;
                    decode(self, value, slot)
                })?;
                slice.set_len(len);
                if len == 0 {
                    slice.clear();
                }
            }
            _ => return self.mismatch(raw, target),
        }
        Ok(())
    }
}
