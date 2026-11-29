//! Split of an account block's base plasma between fusion and proof of work.
//!
//! 1:1 port of Go `common/types/base_plasma.go`.

use serde::{Deserialize, Serialize};

/// Splits a block's base plasma into the part paid by fused plasma and the part paid by PoW.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BasePlasma {
    pub fusion: u64,
    pub pow: u64,
}

impl BasePlasma {
    /// Creates a `BasePlasma` with the given `fusion` and `pow` components.
    pub const fn new(fusion: u64, pow: u64) -> Self {
        Self { fusion, pow }
    }

    /// Adds `other`'s fusion and PoW parts to `self` in place using modular wrapping addition
    /// (matching Go `uint64` arithmetic).
    pub fn add(&mut self, other: BasePlasma) {
        self.fusion = self.fusion.wrapping_add(other.fusion);
        self.pow = self.pow.wrapping_add(other.pow);
    }

    /// Returns the sum of the fusion and PoW parts using modular wrapping addition
    /// (matching Go `uint64` arithmetic).
    pub const fn total(&self) -> u64 {
        self.fusion.wrapping_add(self.pow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_plasma_add_and_total() {
        let mut bp = BasePlasma::new(21_000, 10_000);
        assert_eq!(bp.total(), 31_000);
        bp.add(BasePlasma::new(4_000, 5_000));
        assert_eq!(bp, BasePlasma::new(25_000, 15_000));
        assert_eq!(bp.total(), 40_000);
    }

    #[test]
    fn base_plasma_pascal_case_json() {
        let bp = BasePlasma::new(21_000, 10_000);
        let json = serde_json::to_string(&bp).unwrap();
        assert_eq!(json, r#"{"Fusion":21000,"Pow":10000}"#);
        let decoded: BasePlasma = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, bp);
    }

    #[test]
    fn base_plasma_wrapping_add_and_total() {
        let mut bp = BasePlasma::new(u64::MAX, u64::MAX - 1);
        assert_eq!(bp.total(), u64::MAX - 2);
        bp.add(BasePlasma::new(2, 3));
        assert_eq!(bp, BasePlasma::new(1, 1));
        assert_eq!(bp.total(), 2);
    }
}
