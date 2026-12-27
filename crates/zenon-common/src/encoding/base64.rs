//! Go `encoding/base64.StdEncoding` compatible Base64 encoder and decoder (Trap T5).
//!
//! Exact Go parity rules:
//! - Standard RFC 4648 alphabet (`A-Z`, `a-z`, `0-9`, `+`, `/`, `=`).
//! - Single-pass decode skips `\r` (`0x0d`) and `\n` (`0x0a`) anywhere in the input.
//! - Remaining non-CRLF symbol length MUST be a multiple of 4 (`=` only in the final 1 or 2
//!   slots of the final quantum).
//! - **Permissive non-zero trailing pad bits** (matching Go `base64.StdEncoding`, which does NOT
//!   enforce `Strict()`): non-zero unused low bits in `xx==` (4 bits) or `xxx=` (2 bits) are
//!   ignored rather than rejected.

#![forbid(unsafe_code)]

use std::fmt;

/// Offset in the input at which decoding failed (`encoding/base64.CorruptInputError`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base64Error(pub usize);

impl fmt::Display for Base64Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "illegal base64 data at input byte {}", self.0)
    }
}

impl std::error::Error for Base64Error {}

const B64_ENC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

const B64_INVALID: u8 = 0xff;
const B64_PAD: u8 = 0xfe;

const B64_DEC_LUT: [u8; 256] = {
    let mut lut = [B64_INVALID; 256];
    let mut i = 0usize;
    while i < 64 {
        lut[B64_ENC[i] as usize] = i as u8;
        i += 1;
    }
    lut[b'=' as usize] = B64_PAD;
    lut
};

/// Encodes `data` as standard padded Base64 (`encoding/base64.StdEncoding.EncodeToString`).
#[must_use]
pub fn encode_base64(data: &[u8]) -> String {
    if data.is_empty() {
        return String::new();
    }
    let out_len = data.len().div_ceil(3) * 4;
    let mut out = Vec::with_capacity(out_len);
    let (chunks, rem) = data.as_chunks::<3>();
    for c in chunks {
        let n = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
        out.push(B64_ENC[((n >> 18) & 0x3f) as usize]);
        out.push(B64_ENC[((n >> 12) & 0x3f) as usize]);
        out.push(B64_ENC[((n >> 6) & 0x3f) as usize]);
        out.push(B64_ENC[(n & 0x3f) as usize]);
    }
    match rem {
        [] => {}
        [b0] => {
            let n = u32::from(*b0) << 16;
            out.push(B64_ENC[((n >> 18) & 0x3f) as usize]);
            out.push(B64_ENC[((n >> 12) & 0x3f) as usize]);
            out.push(b'=');
            out.push(b'=');
        }
        [b0, b1] => {
            let n = (u32::from(*b0) << 16) | (u32::from(*b1) << 8);
            out.push(B64_ENC[((n >> 18) & 0x3f) as usize]);
            out.push(B64_ENC[((n >> 12) & 0x3f) as usize]);
            out.push(B64_ENC[((n >> 6) & 0x3f) as usize]);
            out.push(b'=');
        }
        _ => unreachable!(),
    }
    String::from_utf8(out).expect("B64_ENC produces valid ASCII/UTF-8")
}

/// Alias matching existing call sites (`encode_base64_std`).
#[inline]
#[must_use]
pub fn encode_base64_std(data: &[u8]) -> String {
    encode_base64(data)
}

/// Single-pass Go `encoding/base64.StdEncoding.DecodeString` decoder:
/// skips `\r` and `\n` anywhere, enforces canonical `=`/`==` padding, and ignores non-zero
/// trailing unused pad bits (Trap T5). Failures carry the offset Go's `decodeQuantum` reports.
pub fn decode_base64(s: &str) -> Result<Vec<u8>, Base64Error> {
    let src = s.as_bytes();
    let mut out = Vec::with_capacity((src.len() / 4) * 3);
    let skip_newlines = |mut at: usize| {
        while matches!(src.get(at), Some(b'\r' | b'\n')) {
            at += 1;
        }
        at
    };
    let mut q = [0u8; 4];
    let mut q_len = 0usize;
    let mut at = 0usize;
    while let Some(&b) = src.get(at) {
        at += 1;
        if b == b'\r' || b == b'\n' {
            continue;
        }
        match B64_DEC_LUT[b as usize] {
            B64_PAD if q_len >= 2 => {
                if q_len == 2 {
                    at = skip_newlines(at);
                    match src.get(at) {
                        None => return Err(Base64Error(src.len())),
                        Some(b'=') => at += 1,
                        Some(_) => return Err(Base64Error(at - 1)),
                    }
                }
                at = skip_newlines(at);
                if at < src.len() {
                    return Err(Base64Error(at));
                }
                // Non-zero unused low bits are intentionally permitted.
                out.push((q[0] << 2) | (q[1] >> 4));
                if q_len == 3 {
                    out.push((q[1] << 4) | (q[2] >> 2));
                }
                return Ok(out);
            }
            B64_PAD | B64_INVALID => return Err(Base64Error(at - 1)),
            v => {
                q[q_len] = v;
                q_len += 1;
                if q_len == 4 {
                    out.push((q[0] << 2) | (q[1] >> 4));
                    out.push((q[1] << 4) | (q[2] >> 2));
                    out.push((q[2] << 6) | q[3]);
                    q_len = 0;
                }
            }
        }
    }
    if q_len != 0 {
        return Err(Base64Error(src.len() - q_len));
    }
    Ok(out)
}

/// Alias matching existing call sites (`decode_base64_go_std`).
#[inline]
pub fn decode_base64_go_std(s: &str) -> Result<Vec<u8>, Base64Error> {
    decode_base64(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_testkit::{check_prop, prop_assert_eq};

    #[test]
    fn rfc4648_vectors_and_go_quirks() {
        // RFC 4648 §10 test vectors
        for (plain, b64) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode_base64(plain), b64);
            assert_eq!(decode_base64(b64), Ok(plain.to_vec()));
        }

        // Trap T5: \r and \n skipped anywhere, including inside/after padding!
        assert_eq!(
            decode_base64("\r\nZm\n9v\rYm\r\nFy\n"),
            Ok(b"foobar".to_vec())
        );
        assert_eq!(decode_base64("Zg=\r\n=\n"), Ok(b"f".to_vec()));

        // Trap T5: Permissive non-zero trailing pad bits!
        // Canonical for [0x00] is "AA=="; "AB==" has low bit 0x01 set in 2nd char.
        assert_eq!(decode_base64("AB=="), Ok(vec![0x00]));
        assert_eq!(decode_base64("AP=="), Ok(vec![0x00]));
        // Canonical for [0x00, 0x00] is "AAA="; "AAB=" has low bit 0x01 set in 3rd char.
        assert_eq!(decode_base64("AAB="), Ok(vec![0x00, 0x00]));
        assert_eq!(decode_base64("AAD="), Ok(vec![0x00, 0x00]));

        // Illegal cases MUST still fail, at the offset Go reports!
        for (bad, offset) in [
            ("Zg", 0),
            ("Zg=", 3),
            ("=AAA", 0),
            ("A=AA", 1),
            ("AA=A", 2),
            ("AA=\nA", 3),
            ("Zg==Zg==", 4),
            ("Zm9!", 3),
            ("Zm 9v", 2), // a space is NOT ignored by Go StdEncoding
        ] {
            assert_eq!(decode_base64(bad), Err(Base64Error(offset)), "{bad:?}");
        }
        assert_eq!(
            Base64Error(7).to_string(),
            "illegal base64 data at input byte 7"
        );
    }

    #[test]
    fn prop_base64_roundtrip_with_crlf_injection() {
        check_prop("prop_base64_roundtrip_and_crlf", |g| {
            let data = g.bytes(0..=128);
            let enc = encode_base64(&data);
            prop_assert_eq!(decode_base64(&enc), Ok(data.clone()));

            // Inject arbitrary \r / \n into valid base64 and verify identical decode
            let mut with_crlf = String::with_capacity(enc.len() + 16);
            for ch in enc.chars() {
                if g.bool() {
                    with_crlf.push(if g.bool() { '\n' } else { '\r' });
                }
                with_crlf.push(ch);
            }
            prop_assert_eq!(decode_base64(&with_crlf), Ok(data));
            Ok(())
        });
    }
}
