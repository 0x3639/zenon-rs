//! Fast non-cryptographic 64-bit PRNG ([`WyRand`]) seeded from OS entropy (`getrandom::fill`)
//! or an explicit deterministic seed (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §3.3.9).
//!
//! Replaces `rand` for non-cryptographic P2P/RPC jitter and shuffling (`0` `rand` crates).
//! **NEVER** use [`WyRand`] for cryptographic keys, nonces, or signatures — use `getrandom::fill`
//! (`crypto::fill_random_bytes`) for all cryptographic randomness.

#![forbid(unsafe_code)]

/// Fast 64-bit WyRand non-cryptographic PRNG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WyRand {
    state: u64,
}

impl WyRand {
    /// Seeds a new [`WyRand`] from OS entropy (`getrandom::fill`).
    #[must_use]
    pub fn from_entropy() -> Self {
        let mut buf = [0u8; 8];
        getrandom::fill(&mut buf).expect("OS CSPRNG unavailable for WyRand seed");
        let seed = u64::from_le_bytes(buf);
        Self::from_seed(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    /// Creates a deterministic [`WyRand`] from an explicit 64-bit seed.
    #[inline]
    #[must_use]
    pub const fn from_seed(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Returns the next uniformly distributed 64-bit word.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0xa076_1d64_78bd_642f);
        let t = u128::from(self.state).wrapping_mul(u128::from(self.state ^ 0xe703_7ed1_a0b4_28db));
        ((t >> 64) ^ t) as u64
    }

    /// Returns the next uniformly distributed 32-bit word.
    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Returns an unbiased integer in `0..bound` (Lemire rejection sampling).
    ///
    /// # Panics
    /// Panics if `bound == 0`.
    #[inline]
    pub fn next_usize(&mut self, bound: usize) -> usize {
        assert!(bound > 0, "WyRand::next_usize requires bound > 0");
        self.range_u64(0, (bound - 1) as u64) as usize
    }

    /// Returns an unbiased integer uniformly distributed in `low..=high_inclusive`.
    ///
    /// # Panics
    /// Panics if `low > high_inclusive`.
    pub fn range_u64(&mut self, low: u64, high_inclusive: u64) -> u64 {
        assert!(
            low <= high_inclusive,
            "WyRand::range_u64: low ({low}) > high ({high_inclusive})"
        );
        let span = high_inclusive - low;
        if span == 0 {
            return low;
        }
        if span == u64::MAX {
            return self.next_u64();
        }
        let range = span + 1;
        let threshold = range.wrapping_neg() % range;
        loop {
            let v = self.next_u64();
            let prod = u128::from(v) * u128::from(range);
            if (prod as u64) >= threshold {
                return low + ((prod >> 64) as u64);
            }
        }
    }

    /// Fills `dst` with pseudorandom bytes.
    pub fn fill_bytes(&mut self, dst: &mut [u8]) {
        let (chunks, rem) = dst.as_chunks_mut::<8>();
        for chunk in chunks {
            *chunk = self.next_u64().to_le_bytes();
        }
        if !rem.is_empty() {
            let word = self.next_u64().to_le_bytes();
            rem.copy_from_slice(&word[..rem.len()]);
        }
    }

    /// Unbiased Fisher–Yates in-place shuffle of `slice`.
    pub fn shuffle<T>(&mut self, slice: &mut [T]) {
        let len = slice.len();
        if len <= 1 {
            return;
        }
        for i in (1..len).rev() {
            let j = self.next_usize(i + 1);
            slice.swap(i, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_seed_and_entropy_seed() {
        let mut a = WyRand::from_seed(12345);
        let mut b = WyRand::from_seed(12345);
        for _ in 0..32 {
            assert_eq!(a.next_u64(), b.next_u64());
        }

        let mut e1 = WyRand::from_entropy();
        let mut e2 = WyRand::from_entropy();
        assert_ne!(e1.next_u64(), e2.next_u64());

        let mut items: Vec<u32> = (0..16).collect();
        a.shuffle(&mut items);
        items.sort_unstable();
        assert_eq!(items, (0..16).collect::<Vec<u32>>());
    }
}
