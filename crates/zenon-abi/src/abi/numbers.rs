//! ABI word-size constants, 256-bit integer encoding (`u256`), and padding helpers.
//!
//! 1:1 port of Go `vm/abi/numbers.go` plus `go-ethereum/common` left/right padding semantics.

use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::Zero;
use zenon_common::math::BIG_P256;

/// Number of bytes in an ABI word (`32`).
pub const WORD_SIZE: usize = 32;

/// Encodes `n` as one 256-bit ABI word: the value reduced modulo `2^256` (two's complement for
/// negative `n`) and left-padded with zero bytes to [`WORD_SIZE`] bytes.
///
/// Never mutates `n`, matching Go `abi.U256`.
pub fn u256(n: &BigInt) -> [u8; WORD_SIZE] {
    let reduced = n.mod_floor(&BIG_P256);
    let padded = padded_big_bytes(&reduced, WORD_SIZE);
    let mut out = [0u8; WORD_SIZE];
    out.copy_from_slice(&padded);
    out
}

/// Encodes `bigint`'s unsigned magnitude as a big-endian byte vector left-padded with zero bytes
/// to `n` bytes. If `bigint` already needs `n` or more bytes, it is returned unpadded.
///
/// Matches Go `abi.PaddedBigBytes`.
pub fn padded_big_bytes(bigint: &BigInt, n: usize) -> Vec<u8> {
    if bigint.is_zero() {
        return vec![0u8; n];
    }
    let (_, raw) = bigint.to_bytes_be();
    if raw.len() >= n {
        return raw;
    }
    let mut ret = vec![0u8; n];
    ret[n - raw.len()..].copy_from_slice(&raw);
    ret
}

/// Left-pads `slice` with zero bytes to length `l`. If `slice.len() >= l`, returns `slice` unchanged.
///
/// Matches `go-ethereum/common.LeftPadBytes`.
pub fn left_pad_bytes(slice: &[u8], l: usize) -> Vec<u8> {
    if l <= slice.len() {
        return slice.to_vec();
    }
    let mut padded = vec![0u8; l];
    padded[l - slice.len()..].copy_from_slice(slice);
    padded
}

/// Right-pads `slice` with zero bytes to length `l`. If `slice.len() >= l`, returns `slice` unchanged.
///
/// Matches `go-ethereum/common.RightPadBytes`.
pub fn right_pad_bytes(slice: &[u8], l: usize) -> Vec<u8> {
    if l <= slice.len() {
        return slice.to_vec();
    }
    let mut padded = vec![0u8; l];
    padded[..slice.len()].copy_from_slice(slice);
    padded
}
