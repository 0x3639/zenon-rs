//! Coded JSON-RPC errors (`RpcError`, `CodedError`, `ErrorWithCode`), declarative
//! [`define_error!`] macro (replacing `thiserror`), panic stack logging (`recover_stack`),
//! and snapshot test utilities (`Expecter`, `expect_*`).

#![forbid(unsafe_code)]

use std::any::Any;
use std::backtrace::Backtrace;
use std::fmt;
use std::io;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::ser::{CharEscape, Formatter, PrettyFormatter};

use crate::encoding::hex;

/// Declarative zero-proc-macro error enum generator replacing `thiserror::Error`.
///
/// Supports unit variants, single/multi-field tuple variants (with named bindings for
/// format strings), struct variants, and `#[from]` / `#[source]` error-chaining attributes.
///
/// # Example
/// ```
/// use std::error::Error;
/// zenon_common::define_error! {
///     #[derive(Debug)]
///     pub enum MyError {
///         Empty => "input is empty",
///         InvalidLen(got: usize) => "invalid length: {got}",
///         Mismatch { expected: usize, got: usize } => "expected {expected}, got {got}",
///         #[from]
///         Io(err: std::io::Error) => "i/o failure: {err}",
///     }
/// }
/// assert_eq!(MyError::Empty.to_string(), "input is empty");
/// assert_eq!(MyError::InvalidLen(3).to_string(), "invalid length: 3");
/// assert_eq!(
///     MyError::Mismatch { expected: 4, got: 2 }.to_string(),
///     "expected 4, got 2"
/// );
/// let io_err: MyError = std::io::Error::new(std::io::ErrorKind::Other, "disk").into();
/// assert!(io_err.source().is_some());
/// ```
#[macro_export]
macro_rules! define_error {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $( $body:tt )*
        }
    ) => {
        $crate::define_error!(@munch
            header: [ $(#[$meta])* $vis enum $name ],
            name: $name,
            fmt: f,
            variants: [],
            display: [],
            sources: [],
            froms: [],
            rest: [ $( $body )* ]
        );
    };

    // Base case: emit enum, Display, Error (with source()), and From impls.
    (@munch
        header: [ $(#[$meta:meta])* $vis:vis enum $name:ident ],
        name: $ename:ident,
        fmt: $f:ident,
        variants: [ $( $vitem:tt )* ],
        display: [ $( $darm:tt )* ],
        sources: [ $( $sarm:tt )* ],
        froms: [ $( $fimpl:item )* ],
        rest: []
    ) => {
        $(#[$meta])*
        $vis enum $name {
            $( $vitem )*
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, $f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                match self {
                    $( $darm )*
                }
            }
        }

        impl ::std::error::Error for $name {
            fn source(&self) -> ::std::option::Option<&(dyn ::std::error::Error + 'static)> {
                #[allow(unreachable_patterns)]
                match self {
                    $( $sarm )*
                    _ => ::std::option::Option::None,
                }
            }
        }

        $( $fimpl )*
    };

    // `#[from]` single-field tuple variant (generates both `From<$tty>` and `Error::source()`).
    (@munch
        header: [ $($hdr:tt)* ],
        name: $ename:ident,
        fmt: $f:ident,
        variants: [ $($vars:tt)* ],
        display: [ $($disp:tt)* ],
        sources: [ $($srcs:tt)* ],
        froms: [ $($froms:item)* ],
        rest: [
            $(#[doc = $doc:expr])*
            #[from]
            $variant:ident ( $tbind:ident : $tty:ty $(,)? ) => $fmt:literal
            $( , $($tail:tt)* )?
        ]
    ) => {
        $crate::define_error!(@munch
            header: [ $($hdr)* ],
            name: $ename,
            fmt: $f,
            variants: [ $($vars)* $(#[doc = $doc])* $variant ( $tty ), ],
            display: [ $($disp)* $ename::$variant ( $tbind ) => { write!($f, $fmt) } ],
            sources: [ $($srcs)* $ename::$variant ( $tbind ) => ::std::option::Option::Some($tbind), ],
            froms: [
                $($froms)*
                impl ::std::convert::From<$tty> for $ename {
                    #[inline]
                    fn from(err: $tty) -> Self {
                        Self::$variant(err)
                    }
                }
            ],
            rest: [ $( $($tail)* )? ]
        );
    };

    // `#[source]` single-field tuple variant (preserves `Error::source()` without `From`).
    (@munch
        header: [ $($hdr:tt)* ],
        name: $ename:ident,
        fmt: $f:ident,
        variants: [ $($vars:tt)* ],
        display: [ $($disp:tt)* ],
        sources: [ $($srcs:tt)* ],
        froms: [ $($froms:item)* ],
        rest: [
            $(#[doc = $doc:expr])*
            #[source]
            $variant:ident ( $tbind:ident : $tty:ty $(,)? ) => $fmt:literal
            $( , $($tail:tt)* )?
        ]
    ) => {
        $crate::define_error!(@munch
            header: [ $($hdr)* ],
            name: $ename,
            fmt: $f,
            variants: [ $($vars)* $(#[doc = $doc])* $variant ( $tty ), ],
            display: [ $($disp)* $ename::$variant ( $tbind ) => { write!($f, $fmt) } ],
            sources: [ $($srcs)* $ename::$variant ( $tbind ) => ::std::option::Option::Some($tbind), ],
            froms: [ $($froms)* ],
            rest: [ $( $($tail)* )? ]
        );
    };

    // Regular tuple variant.
    (@munch
        header: [ $($hdr:tt)* ],
        name: $ename:ident,
        fmt: $f:ident,
        variants: [ $($vars:tt)* ],
        display: [ $($disp:tt)* ],
        sources: [ $($srcs:tt)* ],
        froms: [ $($froms:item)* ],
        rest: [
            $(#[doc = $doc:expr])*
            $variant:ident ( $( $tbind:ident : $tty:ty ),+ $(,)? ) => $fmt:literal
            $( , $($tail:tt)* )?
        ]
    ) => {
        $crate::define_error!(@munch
            header: [ $($hdr)* ],
            name: $ename,
            fmt: $f,
            variants: [ $($vars)* $(#[doc = $doc])* $variant ( $( $tty ),+ ), ],
            display: [ $($disp)* $ename::$variant ( $( $tbind ),+ ) => { write!($f, $fmt) } ],
            sources: [ $($srcs)* ],
            froms: [ $($froms)* ],
            rest: [ $( $($tail)* )? ]
        );
    };

    // Struct variant.
    (@munch
        header: [ $($hdr:tt)* ],
        name: $ename:ident,
        fmt: $f:ident,
        variants: [ $($vars:tt)* ],
        display: [ $($disp:tt)* ],
        sources: [ $($srcs:tt)* ],
        froms: [ $($froms:item)* ],
        rest: [
            $(#[doc = $doc:expr])*
            $variant:ident { $( $sbind:ident : $sty:ty ),+ $(,)? } => $fmt:literal
            $( , $($tail:tt)* )?
        ]
    ) => {
        $crate::define_error!(@munch
            header: [ $($hdr)* ],
            name: $ename,
            fmt: $f,
            variants: [ $($vars)* $(#[doc = $doc])* $variant { $( $sbind : $sty ),+ }, ],
            display: [ $($disp)* $ename::$variant { $( $sbind ),+ } => { write!($f, $fmt) } ],
            sources: [ $($srcs)* ],
            froms: [ $($froms)* ],
            rest: [ $( $($tail)* )? ]
        );
    };

    // Unit variant.
    (@munch
        header: [ $($hdr:tt)* ],
        name: $ename:ident,
        fmt: $f:ident,
        variants: [ $($vars:tt)* ],
        display: [ $($disp:tt)* ],
        sources: [ $($srcs:tt)* ],
        froms: [ $($froms:item)* ],
        rest: [
            $(#[doc = $doc:expr])*
            $variant:ident => $fmt:literal
            $( , $($tail:tt)* )?
        ]
    ) => {
        $crate::define_error!(@munch
            header: [ $($hdr)* ],
            name: $ename,
            fmt: $f,
            variants: [ $($vars)* $(#[doc = $doc])* $variant, ],
            display: [ $($disp)* $ename::$variant => { write!($f, $fmt) } ],
            sources: [ $($srcs)* ],
            froms: [ $($froms)* ],
            rest: [ $( $($tail)* )? ]
        );
    };
}

/// JSON-RPC / subsystem coded error interface decoupled from `rpc/server` (`PORTING.md` §1).
///
/// Mirrors Go's `rpc/server.Error` (`ErrorCode() int`).
pub trait RpcError: std::error::Error + Send + Sync {
    /// Returns the numeric JSON-RPC error code.
    fn error_code(&self) -> i32;
}

/// Alias for [`RpcError`] used across v2 subsystems (`§3.3.8`).
pub use RpcError as CodedError;

/// Sentinel error carrying a stable numeric JSON-RPC error code alongside its message.
///
/// Matches Go's `common.ErrorWCode` / `common.NewErrorWCode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorWithCode {
    code: i32,
    message: String,
}

impl ErrorWithCode {
    /// Creates a new coded error with `code` and `message`.
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Returns a specialized copy with the same error code and message `"{self};{detail}"`.
    pub fn add_detail(&self, detail: impl fmt::Display) -> Self {
        Self {
            code: self.code,
            message: format!("{};{}", self.message, detail),
        }
    }

    /// Returns the error message string.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ErrorWithCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ErrorWithCode {}

impl RpcError for ErrorWithCode {
    fn error_code(&self) -> i32 {
        self.code
    }
}

/// Convenience constructor mirroring Go's `common.NewErrorWCode`.
pub fn new_error_with_code(code: i32, err_str: impl Into<String>) -> ErrorWithCode {
    ErrorWithCode::new(code, err_str)
}

/// Formats a panic payload into a readable string (mirroring Go `RecoverStack`'s type switch).
pub fn format_panic_payload(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

/// Logs a captured panic payload together with a stack backtrace via [`crate::logs`],
/// matching Go's `common.RecoverStack` diagnostic side effect.
pub fn log_panic_payload(payload: &(dyn Any + Send)) {
    let err_msg = format_panic_payload(payload);
    let bt = Backtrace::force_capture();
    crate::logs::emit(
        crate::logs::Level::ERROR,
        "zenon::common",
        "panic",
        &[("err", &err_msg), ("withstack", &bt.to_string())],
    );
}

/// Executes `f`, logging any panic with a captured stack backtrace before re-panicking with
/// the original payload (never swallowing panics).
///
/// Direct Rust equivalent of Go's `defer common.RecoverStack()`.
pub fn recover_stack<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(val) => val,
        Err(payload) => {
            log_panic_payload(&*payload);
            resume_unwind(payload);
        }
    }
}

/// Panics if `result` is `Err` (logging the panic stack via [`recover_stack`]), mirroring
/// Go's `common.DealWithErr`.
///
/// Retained strictly through Phase 3; retired in Phase 4 under `docs/DEAL_WITH_ERR_LEDGER.md`.
#[track_caller]
pub fn deal_with_err<T, E: fmt::Debug>(result: Result<T, E>) -> T {
    recover_stack(|| match result {
        Ok(v) => v,
        Err(e) => panic!("fatal error: {e:?}"),
    })
}

/// Strips leading and trailing `'\n'` characters, matching Go's `trimEol`.
pub fn trim_eol(mut s: &str) -> &str {
    while let Some(rest) = s.strip_prefix('\n') {
        s = rest;
    }
    while let Some(rest) = s.strip_suffix('\n') {
        s = rest;
    }
    s
}

const HASH_PLACEHOLDER: &str = "XXXHASHXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX";
const SIGNATURE_PLACEHOLDER: &str =
    "XXXSIGNATUREXINXBASEX64XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX";

#[inline]
fn is_lower_hex(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

#[inline]
fn is_base64_char(b: u8) -> bool {
    matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/')
}

/// Replaces every non-overlapping 64-char lowercase hex run (`[0-9a-f]{64}`) with a fixed
/// 64-char placeholder and then every 88-char base64 signature (`[A-Za-z0-9+/]{86}==`)
/// with a fixed 88-char placeholder.
///
/// Exact behavioral port of Go's `common.HideHashes`.
pub fn hide_hashes(input: &str) -> String {
    let pass1 = replace_lower_hex_64(input);
    replace_base64_sig_88(&pass1)
}

fn replace_lower_hex_64(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 64 <= bytes.len() && bytes[i..i + 64].iter().all(|&b| is_lower_hex(b)) {
            out.push_str(HASH_PLACEHOLDER);
            i += 64;
        } else {
            let ch = s[i..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn replace_base64_sig_88(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 88 <= bytes.len()
            && bytes[i + 86] == b'='
            && bytes[i + 87] == b'='
            && bytes[i..i + 86].iter().all(|&b| is_base64_char(b))
        {
            out.push_str(SIGNATURE_PLACEHOLDER);
            i += 88;
        } else {
            let ch = s[i..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// `serde_json` formatter matching Go's `encoding/json.MarshalIndent(v, "", "\t")`, including
/// Go's default HTML-safe string escaping (`<` -> `\u003c`, `>` -> `\u003e`, `&` -> `\u0026`,
/// U+2028 -> `\u2028`, U+2029 -> `\u2029`).
struct GoHtmlPrettyFormatter<'a>(PrettyFormatter<'a>);

impl Formatter for GoHtmlPrettyFormatter<'_> {
    fn write_null<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.write_null(writer)
    }
    fn write_bool<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: bool) -> io::Result<()> {
        self.0.write_bool(writer, value)
    }
    fn write_i8<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i8) -> io::Result<()> {
        self.0.write_i8(writer, value)
    }
    fn write_i16<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i16) -> io::Result<()> {
        self.0.write_i16(writer, value)
    }
    fn write_i32<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i32) -> io::Result<()> {
        self.0.write_i32(writer, value)
    }
    fn write_i64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i64) -> io::Result<()> {
        self.0.write_i64(writer, value)
    }
    fn write_i128<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i128) -> io::Result<()> {
        self.0.write_i128(writer, value)
    }
    fn write_u8<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u8) -> io::Result<()> {
        self.0.write_u8(writer, value)
    }
    fn write_u16<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u16) -> io::Result<()> {
        self.0.write_u16(writer, value)
    }
    fn write_u32<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u32) -> io::Result<()> {
        self.0.write_u32(writer, value)
    }
    fn write_u64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u64) -> io::Result<()> {
        self.0.write_u64(writer, value)
    }
    fn write_u128<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u128) -> io::Result<()> {
        self.0.write_u128(writer, value)
    }
    fn write_f32<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f32) -> io::Result<()> {
        self.0.write_f32(writer, value)
    }
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        self.0.write_f64(writer, value)
    }
    fn write_number_str<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        value: &str,
    ) -> io::Result<()> {
        self.0.write_number_str(writer, value)
    }
    fn begin_string<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_string(writer)
    }
    fn end_string<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_string(writer)
    }
    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut start = 0;
        for (idx, ch) in fragment.char_indices() {
            let escaped = match ch {
                '<' => "\\u003c",
                '>' => "\\u003e",
                '&' => "\\u0026",
                '\u{2028}' => "\\u2028",
                '\u{2029}' => "\\u2029",
                _ => continue,
            };
            if idx > start {
                writer.write_all(&fragment.as_bytes()[start..idx])?;
            }
            writer.write_all(escaped.as_bytes())?;
            start = idx + ch.len_utf8();
        }
        if start < fragment.len() {
            writer.write_all(&fragment.as_bytes()[start..])?;
        }
        Ok(())
    }
    fn write_char_escape<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        char_escape: CharEscape,
    ) -> io::Result<()> {
        self.0.write_char_escape(writer, char_escape)
    }
    fn begin_array<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_array(writer)
    }
    fn end_array<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_array(writer)
    }
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_array_value(writer, first)
    }
    fn end_array_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_array_value(writer)
    }
    fn begin_object<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_object(writer)
    }
    fn end_object<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object(writer)
    }
    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_object_key(writer, first)
    }
    fn end_object_key<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object_key(writer)
    }
    fn begin_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_object_value(writer)
    }
    fn end_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object_value(writer)
    }
    fn write_raw_fragment<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        self.0.write_raw_fragment(writer, fragment)
    }
}

/// Formats `value` as tab-indented JSON with Go's HTML-safe string escaping (`\u003c`,
/// `\u003e`, `\u0026`), matching Go's `json.MarshalIndent(v, "", "\t")`.
pub fn to_tab_indented_json<T: Serialize>(value: &T) -> Result<String, serde_json::Error> {
    let mut buf = Vec::new();
    let formatter = GoHtmlPrettyFormatter(PrettyFormatter::with_indent(b"\t"));
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    value.serialize(&mut ser)?;
    Ok(String::from_utf8(buf).expect("serde_json emits valid UTF-8"))
}

/// Fails immediately if `res` is `Err`, returning the `Ok` value (`common.FailIfErr`).
#[track_caller]
pub fn fail_if_err<T, E: fmt::Display>(res: Result<T, E>) -> T {
    match res {
        Ok(v) => v,
        Err(e) => panic!("'{e}'"),
    }
}

/// Fails unless `current == expected` (`common.ExpectError`).
#[track_caller]
pub fn expect_error<E: PartialEq + fmt::Display>(current: &E, expected: &E) {
    if current != expected {
        expect_string(&current.to_string(), &expected.to_string());
    }
}

/// Fails if `value` is `false` (`common.ExpectTrue`).
#[track_caller]
pub fn expect_true(value: bool) {
    if !value {
        expect_string("False", "True");
    }
}

/// Fails unless `current == expected` (`common.ExpectUint64`).
#[track_caller]
pub fn expect_u64(current: u64, expected: u64) {
    if current != expected {
        expect_string(&current.to_string(), &expected.to_string());
    }
}

/// Fails unless `current` and `expected` are numerically equal (`common.ExpectAmount`).
#[track_caller]
pub fn expect_amount<T: PartialEq + fmt::Display>(current: &T, expected: &T) {
    if current != expected {
        expect_string(&current.to_string(), &expected.to_string());
    }
}

/// Fails unless `current` and `expected` have the same `Display` representation after
/// stripping leading and trailing newlines (`common.Expect`).
#[track_caller]
pub fn expect<T: fmt::Display, U: fmt::Display>(current: T, expected: U) {
    expect_string(&current.to_string(), &expected.to_string());
}

/// Asserts that `current` equals `expected` after stripping leading/trailing newlines
/// (`common.ExpectString`).
#[track_caller]
pub fn expect_string(current: &str, expected: &str) {
    let cur = trim_eol(current);
    let exp = trim_eol(expected);
    assert_eq!(
        cur, exp,
        "\n<<<<<<< Expected\n{exp}\n=======\n{cur}\n>>>>>>> Received\n"
    );
}

/// Asserts that `current` encodes to the expected `0x`-prefixed lowercase hex string
/// (`common.ExpectBytes`).
#[track_caller]
pub fn expect_bytes(current: &[u8], expected_hex_0x: &str) {
    let got = format!("0x{}", hex::encode_hex(current));
    expect_string(&got, expected_hex_0x);
}

/// Asserts that `current` serialized as tab-indented JSON equals `expected` (`common.ExpectJson`).
#[track_caller]
pub fn expect_json<T: Serialize>(current: &T, expected: &str) {
    let got = to_tab_indented_json(current).expect("JSON serialization failed");
    expect_string(&got, expected);
}

type SubJsonFn = Box<dyn FnOnce(&str) -> Result<String, String>>;

/// Snapshot-test builder mirroring Go's `common.Expecter`.
pub struct Expecter {
    hide_hash: bool,
    sub_json: Option<SubJsonFn>,
    received: Option<String>,
    received_err: Option<String>,
    late_caller: Option<Box<dyn FnOnce() -> Result<String, String>>>,
}

impl Expecter {
    /// Starts an expectation on a string value produced without error.
    pub fn string(received: impl Into<String>) -> Self {
        Self {
            hide_hash: false,
            sub_json: None,
            received: Some(received.into()),
            received_err: None,
            late_caller: None,
        }
    }

    /// Starts an expectation on a tab-indented JSON rendering with an optional inherited error.
    pub fn json<T: Serialize, E: fmt::Display>(value: &T, inherited_error: Option<E>) -> Self {
        let rendered = to_tab_indented_json(value).expect("JSON serialization failed");
        Self {
            hide_hash: false,
            sub_json: None,
            received: Some(rendered),
            received_err: inherited_error.map(|e| e.to_string()),
            late_caller: None,
        }
    }

    /// Starts an expectation whose value is resolved lazily when `equals` or `expect_error` runs.
    pub fn late_caller<F>(f: F) -> Self
    where
        F: FnOnce() -> Result<String, String> + 'static,
    {
        Self {
            hide_hash: false,
            sub_json: None,
            received: None,
            received_err: None,
            late_caller: Some(Box::new(f)),
        }
    }

    /// Enables hash and signature masking before comparing (`Expecter.HideHashes`).
    pub fn hide_hashes(mut self) -> Self {
        self.hide_hash = true;
        self
    }

    /// Narrows the comparison to a projection of the received JSON by deserializing into `T`
    /// and re-marshaling as tab-indented JSON (`Expecter.SubJson`).
    pub fn sub_json<T: DeserializeOwned + Serialize>(mut self) -> Self {
        self.sub_json = Some(Box::new(|raw: &str| {
            if raw == "null" {
                return Ok(raw.to_string());
            }
            let projected: T = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            to_tab_indented_json(&projected).map_err(|e| e.to_string())
        }));
        self
    }

    /// Resolves the received value, applies `sub_json` and `hide_hashes` (in Go's exact order),
    /// and asserts equality with `expected`.
    #[track_caller]
    pub fn equals(self, expected: &str) {
        let hide_hash = self.hide_hash;
        let sub_json = self.sub_json;
        let (mut received, err) = resolve_parts(self.received, self.received_err, self.late_caller);
        if let Some(e) = err {
            panic!("got error '{e}' when expecting a clean execution");
        }
        if let Some(project) = sub_json {
            received = fail_if_err(project(&received));
        }
        if hide_hash {
            received = hide_hashes(&received);
        }
        expect_string(&received, expected);
    }

    /// Resolves the received value and asserts that the produced error matches `expected`.
    #[track_caller]
    pub fn expect_error(self, expected: Option<&str>) {
        let (_, err) = resolve_parts(self.received, self.received_err, self.late_caller);
        let got = err.as_deref().unwrap_or("<nil>");
        let want = expected.unwrap_or("<nil>");
        expect_string(got, want);
    }
}

fn resolve_parts(
    received: Option<String>,
    received_err: Option<String>,
    late_caller: Option<Box<dyn FnOnce() -> Result<String, String>>>,
) -> (String, Option<String>) {
    if let Some(f) = late_caller {
        match f() {
            Ok(s) => (s, None),
            Err(e) => (String::new(), Some(e)),
        }
    } else {
        (received.unwrap_or_default(), received_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::U256;
    use serde::Deserialize;

    define_error! {
        #[derive(Debug)]
        enum DemoErr {
            Unit => "unit error",
            Tuple(v: u32) => "bad value: {v}",
            Struct { expected: usize, got: usize } => "expected {expected}, got {got}",
            #[from]
            Io(err: io::Error) => "io failure: {err}",
            #[source]
            Wrapped(err: Box<io::Error>) => "wrapped: {err}",
        }
    }

    #[test]
    fn define_error_macro_formats_all_variant_kinds() {
        use std::error::Error as _;

        assert_eq!(DemoErr::Unit.to_string(), "unit error");
        assert!(DemoErr::Unit.source().is_none());
        assert_eq!(DemoErr::Tuple(7).to_string(), "bad value: 7");
        assert_eq!(
            DemoErr::Struct {
                expected: 32,
                got: 5
            }
            .to_string(),
            "expected 32, got 5"
        );
        let io_err: DemoErr = io::Error::other("disk full").into();
        assert_eq!(io_err.to_string(), "io failure: disk full");
        assert_eq!(io_err.source().unwrap().to_string(), "disk full");

        let wrapped = DemoErr::Wrapped(Box::new(io::Error::other("broken pipe")));
        assert_eq!(wrapped.to_string(), "wrapped: broken pipe");
        assert_eq!(wrapped.source().unwrap().to_string(), "broken pipe");
    }

    #[test]
    fn error_with_code_add_detail_preserves_base_and_code() {
        let base = new_error_with_code(-32000, "invalid request");
        assert_eq!(base.error_code(), -32000);
        assert_eq!(base.to_string(), "invalid request");

        let detailed = base.add_detail("missing field");
        assert_eq!(detailed.error_code(), -32000);
        assert_eq!(detailed.to_string(), "invalid request;missing field");
        assert_eq!(base.to_string(), "invalid request");
        assert_ne!(base, detailed);
    }

    #[test]
    fn hide_hashes_replaces_hex_and_signatures() {
        let hash = "b3b95f922322ac147c4d06d8ec41cf661db6ecd9340920682b6871981768a05f";
        let sig = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/ABCDEFGHIJKLMNOPQRSTUV==";
        assert_eq!(hash.len(), 64);
        assert_eq!(sig.len(), 88);
        let input = format!("hash={hash} sig={sig} short=deadbeef");
        let masked = hide_hashes(&input);
        assert_eq!(
            masked,
            format!("hash={HASH_PLACEHOLDER} sig={SIGNATURE_PLACEHOLDER} short=deadbeef")
        );
    }

    #[test]
    fn expecter_string_late_caller_sub_json_and_html_escape() {
        Expecter::string("\nhello\n").equals("hello");
        Expecter::late_caller(|| Ok("world".to_string())).equals("\nworld\n");
        Expecter::late_caller(|| Err("boom".to_string())).expect_error(Some("boom"));
        Expecter::string("ok").expect_error(None);

        #[derive(Serialize)]
        struct Full {
            keep: String,
            drop_me: u64,
        }
        #[derive(Serialize, Deserialize)]
        struct Sub {
            keep: String,
        }
        let full = Full {
            keep: "<a&b>".to_string(),
            drop_me: 99,
        };
        Expecter::json(&full, Option::<String>::None)
            .sub_json::<Sub>()
            .equals("{\n\t\"keep\": \"\\u003ca\\u0026b\\u003e\"\n}");

        expect_true(true);
        expect_u64(42, 42);
        expect_amount(&U256::from(1000u64), &U256::from(1000u64));
        expect("abc", "\nabc\n");
        let e1 = new_error_with_code(1, "same");
        let e2 = new_error_with_code(1, "same");
        expect_error(&e1, &e2);
        assert_eq!(fail_if_err(Ok::<_, &str>(7)), 7);
    }

    #[test]
    fn recover_stack_rethrows_original_payload() {
        let res = catch_unwind(|| {
            recover_stack(|| {
                panic!("boom-from-recover-stack");
            });
        });
        let payload = res.expect_err("recover_stack must never swallow panics");
        assert_eq!(format_panic_payload(&*payload), "boom-from-recover-stack");
    }
}
