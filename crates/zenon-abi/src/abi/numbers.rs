//! ABI word-size constants, 256-bit integer encoding (`u256`), and padding helpers.
//!
//! 1:1 port of Go `vm/abi/numbers.go` plus `go-ethereum/common` left/right padding semantics.

use zenon_common::math::I512;

/// Number of bytes in an ABI word (`32`).
pub const WORD_SIZE: usize = 32;

/// Encodes `n` as one 256-bit ABI word: `n mod 2^256` (two's complement for negative `n`)
/// left-padded with zero bytes to [`WORD_SIZE`] bytes.
///
/// Sole authorized mod-`2^256` wrap boundary (`docs/NUMERIC_BOUNDS.md` B5). Never mutates `n`,
/// matching Go `abi.U256`.
#[inline]
#[must_use]
pub const fn u256(n: I512) -> [u8; WORD_SIZE] {
    n.to_u256_twos_complement()
}

/// Encodes `bigint`'s unsigned magnitude as a big-endian byte vector left-padded with zero bytes
/// to `n` bytes. If `bigint` already needs `n` or more bytes, it is returned unpadded.
///
/// Matches Go `abi.PaddedBigBytes`.
#[must_use]
pub fn padded_big_bytes(bigint: &I512, n: usize) -> Vec<u8> {
    if bigint.is_zero() {
        return vec![0u8; n];
    }
    let mut scratch = [0u8; 64];
    let raw = bigint.mag.to_minimal_be(&mut scratch);
    left_pad_bytes(raw, n)
}

/// Left-pads `slice` with zero bytes to length `l`. If `slice.len() >= l`, returns `slice` unchanged.
#[must_use]
pub fn left_pad_bytes(slice: &[u8], l: usize) -> Vec<u8> {
    if l <= slice.len() {
        return slice.to_vec();
    }
    let mut padded = vec![0u8; l];
    padded[l - slice.len()..].copy_from_slice(slice);
    padded
}

/// Right-pads `slice` with zero bytes to length `l`. If `slice.len() >= l`, returns `slice` unchanged.
#[must_use]
pub fn right_pad_bytes(slice: &[u8], l: usize) -> Vec<u8> {
    if l <= slice.len() {
        return slice.to_vec();
    }
    let mut padded = vec![0u8; l];
    padded[..slice.len()].copy_from_slice(slice);
    padded
}
