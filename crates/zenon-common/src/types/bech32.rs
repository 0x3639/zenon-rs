//! Pure-Rust `#![forbid(unsafe_code)]` BIP-173 Bech32 / BIP-350 Bech32m codec
//! matching Go `btcsuite/btcd/btcutil@v1.1.3/bech32` + `common/types/address.go` (T4).
//!
//! Replaces the `bech32` crate:
//! - **Encode** ALWAYS emits original BIP-173 **Bech32** (`BECH32_CONST = 1`).
//! - **Decode** accepts BOTH BIP-173 **Bech32** (`1`) AND BIP-350 **Bech32m** (`0x2bc830a3`)
//!   checksums while rejecting mixed case, length `< 8` or `> 90`, non-ASCII `< 33` or `> 126`,
//!   missing separator, and bad checksums.
//! - Replicates Go's exact `bech32.ConvertBits(..., 5, 8, true)` (`pad = true`) behavior!

#![forbid(unsafe_code)]

use super::TypeError;

const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const BECH32_CONST: u32 = 1;
const BECH32M_CONST: u32 = 0x2bc8_30a3;
const GEN: [u32; 5] = [
    0x3b6a_57b2,
    0x2650_8e6d,
    0x1ea1_19fa,
    0x3d42_33dd,
    0x2a14_62b3,
];

const CHARSET_REV: [i8; 128] = {
    let mut lut = [-1i8; 128];
    let mut i = 0usize;
    while i < 32 {
        lut[CHARSET[i] as usize] = i as i8;
        i += 1;
    }
    lut
};

fn polymod(values: &[u8]) -> u32 {
    let mut chk: u32 = 1;
    for &v in values {
        let top = (chk >> 25) as u8;
        chk = ((chk & 0x01ff_ffff) << 5) ^ u32::from(v);
        for (i, &g) in GEN.iter().enumerate() {
            if ((top >> i) & 1) != 0 {
                chk ^= g;
            }
        }
    }
    chk
}

fn hrp_expand(hrp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(hrp.len() * 2 + 1);
    for &b in hrp {
        out.push(b >> 5);
    }
    out.push(0);
    for &b in hrp {
        out.push(b & 31);
    }
    out
}

fn verify_checksum(hrp_lower: &[u8], data: &[u8]) -> u32 {
    let mut values = hrp_expand(hrp_lower);
    values.extend_from_slice(data);
    polymod(&values)
}

fn create_checksum(hrp_lower: &[u8], data: &[u8], target_const: u32) -> [u8; 6] {
    let mut values = hrp_expand(hrp_lower);
    values.extend_from_slice(data);
    values.extend_from_slice(&[0u8; 6]);
    let pm = polymod(&values) ^ target_const;
    let mut out = [0u8; 6];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = ((pm >> (5 * (5 - i))) & 31) as u8;
    }
    out
}

/// Bit-group conversion matching `btcsuite/btcd/btcutil/bech32.ConvertBits` for valid inputs.
///
/// Unlike Go's `ConvertBits` (which silently masks out-of-range symbols with `& maxFrom`),
/// this implementation validates `val <= max_from` and returns `Err` on out-of-range values
/// (matching the formal Bend `arith_abi` model). All internal callers either pass validated
/// 5-bit Bech32 symbols (`0..32`) or raw `u8` bytes (`from_bits = 8`).
pub fn convert_bits(
    data: &[u8],
    from_bits: u32,
    to_bits: u32,
    pad: bool,
) -> Result<Vec<u8>, TypeError> {
    if !(1..=8).contains(&from_bits) || !(1..=8).contains(&to_bits) {
        return Err(TypeError::Bech32(
            "only bit groups between 1 and 8 allowed".to_string(),
        ));
    }

    let mut ret = Vec::with_capacity((data.len() * from_bits as usize).div_ceil(to_bits as usize));
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let maxv: u32 = (1u32 << to_bits) - 1;
    let max_from: u8 = ((1u32 << from_bits) - 1) as u8;

    for &val in data {
        if val > max_from {
            return Err(TypeError::Bech32(format!(
                "invalid data range: data[{val}] exceeds {from_bits}-bit max"
            )));
        }
        acc = (acc << from_bits) | u32::from(val);
        bits += from_bits;
        while bits >= to_bits {
            bits -= to_bits;
            ret.push(((acc >> bits) & maxv) as u8);
        }
    }

    if pad {
        if bits > 0 {
            ret.push(((acc << (to_bits - bits)) & maxv) as u8);
        }
    } else if bits >= from_bits || ((acc << (to_bits - bits)) & maxv) != 0 {
        return Err(TypeError::Bech32("non-zero padding".to_string()));
    }

    Ok(ret)
}

/// Parses a Bech32 (or Bech32m) string into `(lowercase_hrp, payload_bytes)`, matching
/// Go `btcsuite/btcd/btcutil@v1.1.3` `bech32.Decode` + `ConvertBits(5, 8, pad = true)`.
/// The error texts are go-zenon-v1's (`internal/crypto/bech32.go`): RPC clients see them. Like a Go
/// string, `input` need not be UTF-8.
pub fn parse_bech32(input: impl AsRef<[u8]>) -> Result<(String, Vec<u8>), TypeError> {
    let invalid_character = || TypeError::Bech32("crypto: invalid bech32 character".to_string());
    let bytes = input.as_ref();
    if bytes.len() < 8 || bytes.len() > 90 {
        return Err(TypeError::Bech32(
            "crypto: invalid bech32 string length".to_string(),
        ));
    }

    let mut has_lower = false;
    let mut has_upper = false;
    for &b in bytes {
        if !(33..=126).contains(&b) {
            return Err(invalid_character());
        }
        if b.is_ascii_lowercase() {
            has_lower = true;
        } else if b.is_ascii_uppercase() {
            has_upper = true;
        }
    }
    if has_lower && has_upper {
        return Err(TypeError::Bech32(
            "crypto: mixed case in bech32 string".to_string(),
        ));
    }

    let sep = bytes.iter().rposition(|&b| b == b'1').unwrap_or(0);
    if sep < 1 || sep + 7 > bytes.len() {
        return Err(TypeError::Bech32(
            "crypto: invalid bech32 human-readable part".to_string(),
        ));
    }

    let hrp_lower: Vec<u8> = bytes[..sep].iter().map(u8::to_ascii_lowercase).collect();
    let data_part = &bytes[sep + 1..];
    let mut data = Vec::with_capacity(data_part.len());
    for &b in data_part {
        let lower = b.to_ascii_lowercase();
        let val = if (lower as usize) < 128 {
            CHARSET_REV[lower as usize]
        } else {
            -1
        };
        if val < 0 {
            return Err(invalid_character());
        }
        data.push(val as u8);
    }

    let chk = verify_checksum(&hrp_lower, &data);
    if chk != BECH32_CONST && chk != BECH32M_CONST {
        return Err(TypeError::Bech32(
            "crypto: invalid bech32 checksum".to_string(),
        ));
    }

    let payload = convert_bits(&data[..data.len() - 6], 5, 8, true)?;
    let hrp_str = String::from_utf8(hrp_lower).expect("validated ASCII HRP");
    Ok((hrp_str, payload))
}

/// Formats `payload` under `hrp` as a lowercase BIP-173 Bech32 string (`BECH32_CONST = 1`).
pub fn format_bech32(hrp: &str, payload: &[u8]) -> Result<String, TypeError> {
    format_bech32_with_const(hrp, payload, BECH32_CONST)
}

fn format_bech32_with_const(
    hrp: &str,
    payload: &[u8],
    target_const: u32,
) -> Result<String, TypeError> {
    if hrp.is_empty() {
        return Err(TypeError::Bech32("empty HRP".to_string()));
    }
    let mut hrp_lower = Vec::with_capacity(hrp.len());
    for &b in hrp.as_bytes() {
        if !(33..=126).contains(&b) {
            return Err(TypeError::Bech32(format!("invalid HRP byte: 0x{b:02x}")));
        }
        hrp_lower.push(b.to_ascii_lowercase());
    }
    let five_bits = convert_bits(payload, 8, 5, true)?;
    let checksum = create_checksum(&hrp_lower, &five_bits, target_const);

    let total_len = hrp_lower.len() + 1 + five_bits.len() + 6;
    if total_len > 90 {
        return Err(TypeError::Bech32(format!(
            "bech32 output length {total_len} exceeds 90"
        )));
    }
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&hrp_lower);
    out.push(b'1');
    for &d in &five_bits {
        out.push(CHARSET[d as usize]);
    }
    for &c in &checksum {
        out.push(CHARSET[c as usize]);
    }
    Ok(String::from_utf8(out).expect("bech32 alphabet is valid ASCII"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_testkit::{check_prop_with, prop_assert_eq, PropConfig};

    #[test]
    fn accepts_bech32_and_bech32m_on_decode_and_always_encodes_bech32() {
        let bech32m_str = format_bech32_with_const("z", &[0u8; 20], BECH32M_CONST).unwrap();
        let bech32_str = format_bech32("z", &[0u8; 20]).unwrap();
        assert_eq!(bech32_str, "z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f");
        assert_ne!(bech32m_str, bech32_str);

        let (hrp1, bytes1) = parse_bech32(&bech32_str).unwrap();
        let (hrp2, bytes2) = parse_bech32(&bech32m_str).unwrap();
        assert_eq!(hrp1, "z");
        assert_eq!(hrp2, "z");
        assert_eq!(bytes1, vec![0u8; 20]);
        assert_eq!(bytes2, vec![0u8; 20]);

        // Re-encoding always emits canonical BIP-173 Bech32.
        assert_eq!(format_bech32(&hrp2, &bytes2).unwrap(), bech32_str);

        // Uppercase accepted & normalized; mixed case rejected; bad checksum rejected.
        let (hrp_up, bytes_up) = parse_bech32(bech32_str.to_ascii_uppercase()).unwrap();
        assert_eq!(hrp_up, "z");
        assert_eq!(bytes_up, vec![0u8; 20]);
        assert!(parse_bech32("Z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f").is_err());
        assert!(parse_bech32("z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2q").is_err());
    }

    #[test]
    fn convert_bits_pad_true_accepts_31_and_15_symbol_payloads() {
        // 31 five-bit symbols = 155 bits -> 19 full bytes + 3 leftover bits padded with 5 zeros = 20 bytes!
        let five_31 = vec![0u8; 31];
        let chk = create_checksum(b"z", &five_31, BECH32_CONST);
        let mut s = String::from("z1");
        for &d in five_31.iter().chain(chk.iter()) {
            s.push(CHARSET[d as usize] as char);
        }
        let (hrp, bytes) = parse_bech32(&s).unwrap();
        assert_eq!(hrp, "z");
        assert_eq!(bytes.len(), 20);
        assert_eq!(bytes, vec![0u8; 20]);

        // 15 five-bit symbols = 75 bits -> 9 full bytes + 3 leftover bits padded with 5 zeros = 10 bytes!
        let five_15 = vec![0u8; 15];
        let chk_zts = create_checksum(b"zts", &five_15, BECH32_CONST);
        let mut s_zts = String::from("zts1");
        for &d in five_15.iter().chain(chk_zts.iter()) {
            s_zts.push(CHARSET[d as usize] as char);
        }
        let (hrp_zts, bytes_zts) = parse_bech32(&s_zts).unwrap();
        assert_eq!(hrp_zts, "zts");
        assert_eq!(bytes_zts.len(), 10);
    }

    #[test]
    fn enforces_bip173_max_length_90_vs_91_boundary() {
        // Length 90: hrp "z" (1) + '1' (1) + 82 data symbols + 6 checksum = 90 -> MUST accept.
        let five_82 = vec![0u8; 82];
        let chk_90 = create_checksum(b"z", &five_82, BECH32_CONST);
        let mut s90 = String::from("z1");
        for &d in five_82.iter().chain(chk_90.iter()) {
            s90.push(CHARSET[d as usize] as char);
        }
        assert_eq!(s90.len(), 90);
        let (hrp90, bytes90) = parse_bech32(&s90).expect("90-char bech32 must be accepted");
        assert_eq!(hrp90, "z");
        assert_eq!(bytes90.len(), 52);

        // Length 91: hrp "z" (1) + '1' (1) + 83 data symbols + 6 checksum = 91 -> MUST reject.
        let five_83 = vec![0u8; 83];
        let chk_91 = create_checksum(b"z", &five_83, BECH32_CONST);
        let mut s91 = String::from("z1");
        for &d in five_83.iter().chain(chk_91.iter()) {
            s91.push(CHARSET[d as usize] as char);
        }
        assert_eq!(s91.len(), 91);
        assert!(
            parse_bech32(&s91).is_err(),
            "91-char bech32 must be rejected"
        );
    }

    #[test]
    fn property_bech32_roundtrip_20b_and_10b() {
        check_prop_with(
            "bech32_roundtrip",
            PropConfig::with_seed(0xbe32_0001).cases(256),
            |g| {
                let addr_bytes = g.fixed_bytes::<20>();
                let enc = format_bech32("z", &addr_bytes).map_err(|e| e.to_string())?;
                let (hrp, dec) = parse_bech32(&enc).map_err(|e| e.to_string())?;
                prop_assert_eq!(hrp, "z");
                prop_assert_eq!(dec.as_slice(), &addr_bytes[..]);

                let zts_bytes = g.fixed_bytes::<10>();
                let enc_zts = format_bech32("zts", &zts_bytes).map_err(|e| e.to_string())?;
                let (hrp_z, dec_z) = parse_bech32(&enc_zts).map_err(|e| e.to_string())?;
                prop_assert_eq!(hrp_z, "zts");
                prop_assert_eq!(dec_z.as_slice(), &zts_bytes[..]);
                Ok(())
            },
        );
    }
}
