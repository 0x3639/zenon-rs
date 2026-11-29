//! Bech32 codec matching Go `btcsuite/btcd/btcutil@v1.1.3/bech32` + `common/types/address.go`.
//!
//! Matches `go-zenon/dev` 1:1 (`PORTING.md` §2.4):
//! - **Encode** ALWAYS emits original BIP-173 **Bech32** (`bech32::Bech32`).
//! - **Decode** accepts BOTH BIP-173 **Bech32** and BIP-350 **Bech32m** checksums (discarding
//!   the checksum version, matching `btcsuite/btcd/btcutil@v1.1.3` `bech32.Decode`) while
//!   rejecting invalid checksums, mixed case, invalid alphabet, and strings > 90 chars.
//! - Replicates Go's exact `bech32.ConvertBits(..., 5, 8, true)` (`pad = true`) behavior.

use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32, Bech32m, Fe32, Hrp};

use super::TypeError;

/// Exact port of `btcsuite/btcd/btcutil/bech32.ConvertBits`.
pub(crate) fn convert_bits(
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
/// Go `btcsuite/btcd/btcutil@v1.1.3` `bech32.Decode` (which accepts both Bech32 and Bech32m
/// checksums and discards the version while rejecting bad checksums, mixed case, and strings
/// over 90 chars).
pub(crate) fn parse_bech32(input: &str) -> Result<(String, Vec<u8>), TypeError> {
    let checked = match CheckedHrpstring::new::<Bech32>(input) {
        Ok(c) => c,
        Err(bech32_err) => CheckedHrpstring::new::<Bech32m>(input)
            .map_err(|_| TypeError::Bech32(bech32_err.to_string()))?,
    };

    let hrp = checked.hrp().to_lowercase();
    let five_bits: Vec<u8> = checked
        .data_part_ascii_no_checksum()
        .iter()
        .map(|&b| {
            Fe32::from_char(b as char)
                .expect("CheckedHrpstring guarantees valid bech32 charset")
                .to_u8()
        })
        .collect();

    let payload = convert_bits(&five_bits, 5, 8, true)?;
    Ok((hrp, payload))
}

/// Formats `payload` under `hrp` as a lowercase BIP-173 Bech32 string.
pub(crate) fn format_bech32(hrp: &str, payload: &[u8]) -> Result<String, TypeError> {
    let parsed_hrp = Hrp::parse(hrp).map_err(|e| TypeError::Bech32(e.to_string()))?;
    bech32::encode::<Bech32>(parsed_hrp, payload).map_err(|e| TypeError::Bech32(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_bech32_and_bech32m_on_decode_and_always_encodes_bech32() {
        let hrp = Hrp::parse("z").unwrap();
        let bech32m_str = bech32::encode::<Bech32m>(hrp, &[0u8; 20]).unwrap();
        let bech32_str = format_bech32("z", &[0u8; 20]).unwrap();
        assert_eq!(bech32_str, "z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f");
        assert_ne!(bech32m_str, bech32_str);

        // Both Bech32 and Bech32m decode to the identical 20-byte payload (matching Go btcutil@v1.1.3).
        let (hrp1, bytes1) = parse_bech32(&bech32_str).unwrap();
        let (hrp2, bytes2) = parse_bech32(&bech32m_str).unwrap();
        assert_eq!(hrp1, "z");
        assert_eq!(hrp2, "z");
        assert_eq!(bytes1, vec![0u8; 20]);
        assert_eq!(bytes2, vec![0u8; 20]);

        // Re-encoding always emits canonical BIP-173 Bech32.
        assert_eq!(format_bech32(&hrp2, &bytes2).unwrap(), bech32_str);

        // Corrupted checksum is still rejected.
        assert!(parse_bech32("z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2q").is_err());
    }
}
