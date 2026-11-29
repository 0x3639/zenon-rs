//! Frequently used `BigInt` constants and signed/Euclidean arithmetic helpers.
//!
//! 1:1 port of Go `common/math.go` plus explicit `Quo` vs Euclidean `Div` helpers per `PORTING.md` §4.

use std::sync::LazyLock;

use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{Signed, Zero};

pub static BIG_0: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(0));
pub static BIG_1: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(1));
pub static BIG_2: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(2));
pub static BIG_32: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(32));
pub static BIG_64: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(64));
pub static BIG_100: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(100));
pub static BIG_255: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(255));
pub static BIG_256: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(256));

/// `2^255`
pub static BIG_P255: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(1u8) << 255usize);
/// `2^255 - 1` (maximum signed 256-bit integer value)
pub static BIG_P255_M1: LazyLock<BigInt> = LazyLock::new(|| &*BIG_P255 - &*BIG_1);
/// `2^256`
pub static BIG_P256: LazyLock<BigInt> = LazyLock::new(|| BigInt::from(1u8) << 256usize);
/// `2^256 - 1` (maximum unsigned 256-bit integer value)
pub static BIG_P256_M1: LazyLock<BigInt> = LazyLock::new(|| &*BIG_P256 - &*BIG_1);

/// Returns the smaller of `x` and `y`.
#[inline]
pub const fn min_i64(x: i64, y: i64) -> i64 {
    if x < y {
        x
    } else {
        y
    }
}

/// Returns the larger of `x` and `y`.
#[inline]
pub const fn max_i64(x: i64, y: i64) -> i64 {
    if x > y {
        x
    } else {
        y
    }
}

/// Truncated division toward zero, matching Go's `(*big.Int).Quo(x, y)`.
#[inline]
pub fn big_quo(x: &BigInt, y: &BigInt) -> BigInt {
    x / y
}

/// Euclidean division matching Go's `(*big.Int).Div(x, y)` (where remainder `0 <= r < |y|`).
///
/// For `y > 0`, this is [`Integer::div_floor`]. For `y < 0`, Euclidean division rounds
/// upward so `x = q * y + r` with `0 <= r < |y|`.
pub fn big_div_euclidean(x: &BigInt, y: &BigInt) -> BigInt {
    assert!(!y.is_zero(), "division by zero");
    if y.is_positive() {
        x.div_floor(y)
    } else {
        // For y < 0: x = q*y + r with 0 <= r < -y.
        // Using truncated (q_t, r_t): if r_t < 0, r_t - y >= 0 and q = q_t + 1.
        let (q, r) = x.div_rem(y);
        if r.is_negative() {
            q + BigInt::from(1)
        } else {
            q
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_powers_of_two() {
        assert_eq!(*BIG_0, BigInt::ZERO);
        assert_eq!(*BIG_1, BigInt::from(1));
        assert_eq!(*BIG_2, BigInt::from(2));
        assert_eq!(*BIG_32, BigInt::from(32));
        assert_eq!(*BIG_64, BigInt::from(64));
        assert_eq!(*BIG_100, BigInt::from(100));
        assert_eq!(*BIG_255, BigInt::from(255));
        assert_eq!(*BIG_256, BigInt::from(256));
        assert_eq!(
            BIG_P255_M1.to_string(),
            "57896044618658097711785492504343953926634992332820282019728792003956564819967"
        );
        assert_eq!(
            BIG_P256_M1.to_string(),
            "115792089237316195423570985008687907853269984665640564039457584007913129639935"
        );
        assert_eq!(
            BIG_P256.to_string(),
            "115792089237316195423570985008687907853269984665640564039457584007913129639936"
        );
    }

    #[test]
    fn min_max_i64_cases() {
        assert_eq!(min_i64(-5, 3), -5);
        assert_eq!(max_i64(-5, 3), 3);
        assert_eq!(min_i64(7, 7), 7);
        assert_eq!(max_i64(7, 7), 7);
    }

    #[test]
    fn quo_vs_euclidean_div() {
        // Negative dividend with positive divisor: Go Quo(-7, 3) == -2, Go Div(-7, 3) == -3
        let neg7 = BigInt::from(-7);
        let pos3 = BigInt::from(3);
        assert_eq!(big_quo(&neg7, &pos3), BigInt::from(-2));
        assert_eq!(big_div_euclidean(&neg7, &pos3), BigInt::from(-3));

        // Exact multiple: both equal -2
        let neg6 = BigInt::from(-6);
        assert_eq!(big_quo(&neg6, &pos3), BigInt::from(-2));
        assert_eq!(big_div_euclidean(&neg6, &pos3), BigInt::from(-2));

        // Negative divisor: Go Div(-7, -3) == 3 because -7 = 3*(-3) + 2, 0 <= 2 < 3
        let neg3 = BigInt::from(-3);
        assert_eq!(big_div_euclidean(&neg7, &neg3), BigInt::from(3));
        assert_eq!(big_div_euclidean(&BigInt::from(7), &neg3), BigInt::from(-2));
    }
}
