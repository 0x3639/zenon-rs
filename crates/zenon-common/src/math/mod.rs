//! Stack-allocated fixed-width consensus arithmetic (`Uint<N>`, `Int<N>`) and wire-exact
//! signed integers (`WireInt`).
//!
//! Replaces `num_bigint::BigInt`, `num_integer`, and `num_traits` across the workspace
//! (`docs/NUMERIC_BOUNDS.md` B5).

#![forbid(unsafe_code)]

pub mod int;
pub mod uint;
pub mod wire_int;

pub use int::{Int, I256, I512};
pub use uint::{ParseIntError, Uint, U256, U512, U768};
pub use wire_int::WireInt;

/// `0` as [`U256`].
pub const U256_ZERO: U256 = U256::ZERO;
/// `1` as [`U256`].
pub const U256_ONE: U256 = U256::ONE;
/// `2^255` (`common.BigP255`).
pub const U256_P255: U256 = U256::P255;
/// `2^255 - 1` (`common.BigP255m1`, maximum token supply).
pub const U256_P255_M1: U256 = U256::P255_M1;
/// `2^256 - 1` (`common.BigP256m1`).
pub const U256_MAX: U256 = U256::MAX;
/// `2^256` (`common.BigP256`).
pub const U512_P256: U512 = U512::P256;

/// Returns the smaller of `x` and `y` (`common.MinInt64`).
#[inline]
#[must_use]
pub const fn min_i64(x: i64, y: i64) -> i64 {
    if x < y {
        x
    } else {
        y
    }
}

/// Returns the larger of `x` and `y` (`common.MaxInt64`).
#[inline]
#[must_use]
pub const fn max_i64(x: i64, y: i64) -> i64 {
    if x > y {
        x
    } else {
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_max_i64_cases() {
        assert_eq!(min_i64(-5, 3), -5);
        assert_eq!(min_i64(3, -5), -5);
        assert_eq!(max_i64(-5, 3), 3);
        assert_eq!(max_i64(3, -5), 3);
        assert_eq!(min_i64(7, 7), 7);
        assert_eq!(max_i64(7, 7), 7);
        assert_eq!(min_i64(i64::MIN, i64::MAX), i64::MIN);
        assert_eq!(max_i64(i64::MIN, i64::MAX), i64::MAX);
    }
}
