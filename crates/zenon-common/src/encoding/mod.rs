//! Zero-dependency byte encodings: branchless hexadecimal (`hex`) and Go `StdEncoding` Base64 (`base64`).

#![forbid(unsafe_code)]

pub mod base64;
pub mod hex;

pub use base64::{
    decode_base64, decode_base64_go_std, encode_base64, encode_base64_std, Base64Error,
};
pub use hex::{
    decode_hex, decode_hex_exact, decode_hex_prefixed, encode_hex, encode_hex_prefixed,
    encode_hex_stack, is_hex, is_hex_char, HexError,
};
