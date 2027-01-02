//! Zero-dependency deterministic property testing harness for `zenon-rs`.
//!
//! `zenon-testkit` sits at Layer `-1` of the workspace DAG with **zero external
//! dependencies and zero internal dependencies**, allowing every workspace crate
//! (including `zenon-common`) to depend on it strictly under `[dev-dependencies]`.
//!
//! # Architecture
//!
//! - [`WyRand`]: fast, deterministic 64-bit PRNG seeded via `ZENON_PROP_SEED` or
//!   an explicit [`PropConfig`].
//! - [`Tape`] & [`Gen`]: Hypothesis/Conjecture-style choice-tape generator. Every
//!   generated value is recorded as a flat sequence of `u64` choices where smaller
//!   choices correspond to simpler values.
//! - Automatic shrinking: on failure, [`try_check_prop`] / [`check_prop`] shrinks
//!   the failing choice tape via suffix truncation, recorded-span delta deletion,
//!   greedy window deletion, span zeroing, element-wise binary search minimization,
//!   and pairwise canonicalization, reporting the exact seed and shrunk tape for
//!   one-command reproduction.

#![forbid(unsafe_code)]

use std::any::Any;
use std::env;
use std::fmt;
use std::ops::RangeInclusive;
use std::panic::{self, AssertUnwindSafe};

/// Default deterministic seed (`"Zenon_v2"` in ASCII) used when `ZENON_PROP_SEED`
/// is unset.
pub const DEFAULT_SEED: u64 = 0x5a65_6e6f_6e5f_7632;

/// Default number of property cases executed per property check.
pub const DEFAULT_CASES: usize = 256;

/// Default upper bound on shrink evaluations per failing property.
pub const DEFAULT_MAX_SHRINK_STEPS: usize = 4_096;

/// Environment variable selecting the 64-bit PRNG seed (decimal or `0x`-hex).
pub const ENV_PROP_SEED: &str = "ZENON_PROP_SEED";

/// Environment variable overriding the number of property cases.
pub const ENV_PROP_CASES: &str = "ZENON_PROP_CASES";

/// Environment variable supplying an explicit comma-separated choice tape to replay.
pub const ENV_PROP_TAPE: &str = "ZENON_PROP_TAPE";

/// Non-panicking assertion macro for property closures returning `Result<(), String>`.
///
/// Returning `Err(String)` avoids Rust's default panic hook stderr output during
/// hundreds of shrinking iterations while preserving full shrinking and failure
/// diagnostics.
#[macro_export]
macro_rules! prop_assert {
    ($cond:expr $(,)?) => {
        if !($cond) {
            return Err(format!("assertion failed: `{}`", stringify!($cond)));
        }
    };
    ($cond:expr, $($arg:tt)+) => {
        if !($cond) {
            return Err(format!($($arg)+));
        }
    };
}

/// Non-panicking equality assertion macro for property closures returning `Result<(), String>`.
#[macro_export]
macro_rules! prop_assert_eq {
    ($left:expr, $right:expr $(,)?) => {
        match (&$left, &$right) {
            (left_val, right_val) => {
                if !(*left_val == *right_val) {
                    return Err(format!(
                        "assertion `left == right` failed\n  left: {:?}\n right: {:?}",
                        left_val, right_val
                    ));
                }
            }
        }
    };
    ($left:expr, $right:expr, $($arg:tt)+) => {
        match (&$left, &$right) {
            (left_val, right_val) => {
                if !(*left_val == *right_val) {
                    return Err(format!(
                        "assertion `left == right` failed: {}\n  left: {:?}\n right: {:?}",
                        format_args!($($arg)+),
                        left_val,
                        right_val
                    ));
                }
            }
        }
    };
}

/// Non-panicking inequality assertion macro for property closures returning `Result<(), String>`.
#[macro_export]
macro_rules! prop_assert_ne {
    ($left:expr, $right:expr $(,)?) => {
        match (&$left, &$right) {
            (left_val, right_val) => {
                if *left_val == *right_val {
                    return Err(format!(
                        "assertion `left != right` failed\n  left: {:?}\n right: {:?}",
                        left_val, right_val
                    ));
                }
            }
        }
    };
    ($left:expr, $right:expr, $($arg:tt)+) => {
        match (&$left, &$right) {
            (left_val, right_val) => {
                if *left_val == *right_val {
                    return Err(format!(
                        "assertion `left != right` failed: {}\n  left: {:?}\n right: {:?}",
                        format_args!($($arg)+),
                        left_val,
                        right_val
                    ));
                }
            }
        }
    };
}

/// Fast, deterministic 64-bit WyRand PRNG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WyRand {
    state: u64,
}

impl WyRand {
    /// Creates a new `WyRand` stream initialized with `seed`.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Reads the seed from `ZENON_PROP_SEED` (decimal or `0x`-hex), falling back to
    /// [`DEFAULT_SEED`] when unset.
    #[must_use]
    pub fn seed_from_env() -> u64 {
        match env::var(ENV_PROP_SEED) {
            Ok(raw) => parse_u64_str(&raw).unwrap_or_else(|err| {
                panic!("invalid {ENV_PROP_SEED}={raw:?}: {err}");
            }),
            Err(_) => DEFAULT_SEED,
        }
    }

    /// Returns the internal 64-bit state.
    #[must_use]
    pub const fn state(&self) -> u64 {
        self.state
    }

    /// Advances the generator and returns the next 64-bit word.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0xa076_1d64_78bd_642f);
        let t = u128::from(self.state).wrapping_mul(u128::from(self.state ^ 0xe703_7ed1_a0b4_28db));
        ((t >> 64) ^ t) as u64
    }

    /// Returns the next 32-bit word.
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Returns the next 16-bit word.
    pub fn next_u16(&mut self) -> u16 {
        (self.next_u64() >> 48) as u16
    }

    /// Returns the next byte.
    pub fn next_u8(&mut self) -> u8 {
        (self.next_u64() >> 56) as u8
    }

    /// Returns a uniformly distributed boolean.
    pub fn next_bool(&mut self) -> bool {
        (self.next_u64() >> 63) != 0
    }

    /// Returns an unbiased integer uniformly distributed in `low..=high_inclusive`.
    ///
    /// # Panics
    /// Panics if `low > high_inclusive`.
    pub fn range_u64(&mut self, low: u64, high_inclusive: u64) -> u64 {
        assert!(
            low <= high_inclusive,
            "invalid range: low ({low}) > high ({high_inclusive})"
        );
        let span = high_inclusive - low;
        if span == 0 {
            return low;
        }
        if span == u64::MAX {
            return self.next_u64();
        }
        let range = span + 1;
        // Unbiased Lemire rejection sampling.
        let threshold = range.wrapping_neg() % range;
        loop {
            let v = self.next_u64();
            let prod = u128::from(v) * u128::from(range);
            if (prod as u64) >= threshold {
                return low + ((prod >> 64) as u64);
            }
        }
    }

    /// Fills `buf` with deterministic pseudorandom bytes.
    pub fn fill_bytes(&mut self, buf: &mut [u8]) {
        let (chunks, rem) = buf.as_chunks_mut::<8>();
        for chunk in chunks {
            *chunk = self.next_u64().to_le_bytes();
        }
        if !rem.is_empty() {
            let bytes = self.next_u64().to_le_bytes();
            rem.copy_from_slice(&bytes[..rem.len()]);
        }
    }
}

/// Parses a `u64` from decimal or `0x`/`0X`-prefixed hexadecimal (allowing `_` separators).
pub fn parse_u64_str(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim().replace('_', "");
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).map_err(|e| e.to_string())
    } else {
        trimmed.parse::<u64>().map_err(|e| e.to_string())
    }
}

/// A flat sequence of `u64` choices representing a deterministic generator execution.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Tape {
    choices: Vec<u64>,
}

impl Tape {
    /// Wraps a raw vector of `u64` choices as a [`Tape`].
    #[must_use]
    pub fn new(choices: Vec<u64>) -> Self {
        Self { choices }
    }

    /// Borrows the underlying choice slice.
    #[must_use]
    pub fn choices(&self) -> &[u64] {
        &self.choices
    }

    /// Consumes the tape and returns the underlying vector.
    #[must_use]
    pub fn into_choices(self) -> Vec<u64> {
        self.choices
    }

    /// Returns the number of recorded choices.
    #[must_use]
    pub fn len(&self) -> usize {
        self.choices.len()
    }

    /// Returns `true` if the tape contains no choices.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.choices.is_empty()
    }

    /// Encodes the tape as compact comma-separated `0x`-hex values for CLI/env replay.
    #[must_use]
    pub fn to_hex_csv(&self) -> String {
        let mut out = String::new();
        for (idx, val) in self.choices.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&format!("0x{val:x}"));
        }
        out
    }

    /// Decodes a tape from a comma-separated list of decimal or `0x`-hex `u64` values.
    pub fn from_hex_csv(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Self {
                choices: Vec::new(),
            });
        }
        let mut choices = Vec::new();
        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            choices.push(parse_u64_str(part)?);
        }
        Ok(Self { choices })
    }

    /// Replays this tape through a generator closure to materialize the exact input value.
    pub fn replay<'a, T>(&'a self, f: impl FnOnce(&mut Gen<'a>) -> T) -> T {
        let mut gen = Gen::from_tape(&self.choices);
        f(&mut gen)
    }
}

impl fmt::Display for Tape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}]", self.to_hex_csv())
    }
}

/// Configuration for [`check_prop_with`] and [`try_check_prop`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropConfig {
    /// Root 64-bit PRNG seed.
    pub seed: u64,
    /// Number of generated random cases to test before declaring success.
    pub cases: usize,
    /// Maximum number of shrink evaluations attempted after finding a failure.
    pub max_shrink_steps: usize,
    /// Optional explicit tape to replay before running random cases.
    pub replay_tape: Option<Tape>,
}

impl Default for PropConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl PropConfig {
    /// Builds a configuration reading `ZENON_PROP_SEED`, `ZENON_PROP_CASES`, and
    /// `ZENON_PROP_TAPE` from the environment when present.
    #[must_use]
    pub fn from_env() -> Self {
        let seed = WyRand::seed_from_env();
        let cases = match env::var(ENV_PROP_CASES) {
            Ok(raw) => raw.trim().parse::<usize>().unwrap_or_else(|err| {
                panic!("invalid {ENV_PROP_CASES}={raw:?}: {err}");
            }),
            Err(_) => DEFAULT_CASES,
        };
        let replay_tape = match env::var(ENV_PROP_TAPE) {
            Ok(raw) => Some(Tape::from_hex_csv(&raw).unwrap_or_else(|err| {
                panic!("invalid {ENV_PROP_TAPE}={raw:?}: {err}");
            })),
            Err(_) => None,
        };
        Self {
            seed,
            cases,
            max_shrink_steps: DEFAULT_MAX_SHRINK_STEPS,
            replay_tape,
        }
    }

    /// Creates a configuration with an explicit seed, ignoring environment variables.
    #[must_use]
    pub const fn with_seed(seed: u64) -> Self {
        Self {
            seed,
            cases: DEFAULT_CASES,
            max_shrink_steps: DEFAULT_MAX_SHRINK_STEPS,
            replay_tape: None,
        }
    }

    /// Sets the number of random cases to execute.
    #[must_use]
    pub const fn cases(mut self, cases: usize) -> Self {
        self.cases = cases;
        self
    }

    /// Sets the maximum number of shrink evaluations.
    #[must_use]
    pub const fn max_shrink_steps(mut self, max_shrink_steps: usize) -> Self {
        self.max_shrink_steps = max_shrink_steps;
        self
    }

    /// Sets an explicit tape to replay first.
    #[must_use]
    pub fn replay_tape(mut self, tape: Tape) -> Self {
        self.replay_tape = Some(tape);
        self
    }
}

/// Detailed diagnostic returned when a property test fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropFailure {
    /// Human-readable property name.
    pub name: String,
    /// Root seed used for this property run.
    pub seed: u64,
    /// Zero-based case index where the failure first occurred.
    pub case_index: usize,
    /// Choice tape from the initial failing case before shrinking.
    pub original_tape: Tape,
    /// Minimal choice tape produced after shrinking.
    pub shrunk_tape: Tape,
    /// Number of candidate evaluations performed during shrinking.
    pub shrink_steps: usize,
    /// Error or panic message observed on the shrunk counterexample.
    pub message: String,
}

impl fmt::Display for PropFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "property `{}` failed on case #{} (seed=0x{:016x}, shrink_steps={})",
            self.name, self.case_index, self.seed, self.shrink_steps
        )?;
        writeln!(f, "  reason: {}", self.message)?;
        writeln!(
            f,
            "  tape: {} choices -> shrunk to {} choices: {}",
            self.original_tape.len(),
            self.shrunk_tape.len(),
            self.shrunk_tape
        )?;
        writeln!(
            f,
            "  reproduce seed: {ENV_PROP_SEED}=0x{:016x} cargo test {}",
            self.seed, self.name
        )?;
        write!(
            f,
            "  reproduce tape: {ENV_PROP_TAPE}={} cargo test {}",
            self.shrunk_tape.to_hex_csv(),
            self.name
        )
    }
}

/// Return type supported by [`check_prop`], [`check_prop_with`], and [`try_check_prop`].
///
/// Implemented for `()` (fails on panic), `bool` (`false` fails), and
/// `Result<(), String>` (`Err(msg)` fails without triggering Rust's panic hook).
pub trait PropOutcome {
    /// Converts the closure's return value into `Ok(())` (pass) or `Err(reason)` (fail).
    fn into_result(self) -> Result<(), String>;
}

impl PropOutcome for () {
    fn into_result(self) -> Result<(), String> {
        Ok(())
    }
}

impl PropOutcome for bool {
    fn into_result(self) -> Result<(), String> {
        if self {
            Ok(())
        } else {
            Err("property returned false".to_owned())
        }
    }
}

impl PropOutcome for Result<(), String> {
    fn into_result(self) -> Result<(), String> {
        self
    }
}

enum GenMode<'a> {
    Record { rng: WyRand, tape: Vec<u64> },
    Replay { tape: &'a [u64], cursor: usize },
}

/// Choice-tape generator supporting both random recording and deterministic replay.
///
/// Every generator method satisfies the **round-trip identity invariant**: values
/// generated in recording mode reproduce identically when the recorded [`Tape`] is
/// replayed, and smaller `u64` choices map monotonically to simpler Rust values.
pub struct Gen<'a> {
    mode: GenMode<'a>,
    spans: Vec<(usize, usize)>,
}

const BOUNDARY_U64: &[u64] = &[
    0,
    1,
    2,
    u8::MAX as u64,
    u16::MAX as u64,
    u32::MAX as u64,
    (1u64 << 63) - 1,
    1u64 << 63,
    u64::MAX - 2,
    u64::MAX - 1,
    u64::MAX,
];

const BOUNDARY_I64: &[i64] = &[
    0,
    1,
    -1,
    2,
    -2,
    i32::MIN as i64,
    i32::MAX as i64,
    i64::MIN,
    i64::MIN + 1,
    i64::MAX - 1,
    i64::MAX,
];

const BOUNDARY_U128: &[u128] = &[
    0,
    1,
    2,
    ((1u64 << 63) - 1) as u128,
    (1u64 << 63) as u128,
    (u64::MAX - 2) as u128,
    (u64::MAX - 1) as u128,
    u64::MAX as u128,
    1u128 << 64,
    (1u128 << 64) + 1,
    (1u128 << 127) - 1,
    1u128 << 127,
    u128::MAX - 2,
    u128::MAX - 1,
    u128::MAX,
];

const BOUNDARY_U32: &[u32] = &[
    0,
    1,
    2,
    u8::MAX as u32,
    u16::MAX as u32,
    (1u32 << 31) - 1,
    1u32 << 31,
    u32::MAX - 2,
    u32::MAX - 1,
    u32::MAX,
];

const BOUNDARY_U16: &[u16] = &[
    0,
    1,
    2,
    u8::MAX as u16,
    (1u16 << 15) - 1,
    1u16 << 15,
    u16::MAX - 2,
    u16::MAX - 1,
    u16::MAX,
];

const BOUNDARY_U8: &[u8] = &[0, 1, 2, 127, 128, 253, 254, 255];

impl<'a> Gen<'a> {
    /// Creates a recording generator backed by a fresh [`WyRand`] seeded with `seed`.
    #[must_use]
    pub fn from_seed(seed: u64) -> Gen<'static> {
        Gen {
            mode: GenMode::Record {
                rng: WyRand::new(seed),
                tape: Vec::new(),
            },
            spans: Vec::new(),
        }
    }

    /// Creates a replay generator reading choices from `tape` (padding past the end with `0`).
    #[must_use]
    pub fn from_tape(tape: &'a [u64]) -> Self {
        Self {
            mode: GenMode::Replay { tape, cursor: 0 },
            spans: Vec::new(),
        }
    }

    /// Returns the number of choices consumed so far.
    #[must_use]
    pub fn consumed(&self) -> usize {
        match &self.mode {
            GenMode::Record { tape, .. } => tape.len(),
            GenMode::Replay { cursor, .. } => *cursor,
        }
    }

    /// Consumes a recording generator and returns its recorded [`Tape`] and spans.
    #[must_use]
    pub fn into_tape(self) -> Tape {
        match self.mode {
            GenMode::Record { tape, .. } => Tape::new(tape),
            GenMode::Replay { tape, cursor } => Tape::new(tape[..cursor.min(tape.len())].to_vec()),
        }
    }

    fn into_parts(self) -> (Tape, usize, Vec<(usize, usize)>) {
        match self.mode {
            GenMode::Record { tape, .. } => {
                let len = tape.len();
                (Tape::new(tape), len, self.spans)
            }
            GenMode::Replay { tape, cursor } => {
                let used = cursor.min(tape.len());
                (Tape::new(tape[..used].to_vec()), cursor, self.spans)
            }
        }
    }

    /// Records a custom shrinkable span around a composite draw so the shrinker can
    /// delete or zero the entire sub-structure atomically.
    pub fn span<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let start = self.consumed();
        let value = f(self);
        let end = self.consumed();
        if end > start {
            self.spans.push((start, end));
        }
        value
    }

    /// Draws a choice using `draw_fn` in record mode, or reads and clamps in replay mode.
    fn choice_with(&mut self, max_inclusive: u64, draw_fn: impl FnOnce(&mut WyRand) -> u64) -> u64 {
        match &mut self.mode {
            GenMode::Record { rng, tape } => {
                let v = draw_fn(rng).min(max_inclusive);
                tape.push(v);
                v
            }
            GenMode::Replay { tape, cursor } => {
                let raw = tape.get(*cursor).copied().unwrap_or(0);
                *cursor += 1;
                raw.min(max_inclusive)
            }
        }
    }

    /// Draws an unbiased full-width `u64` choice.
    pub fn raw_u64(&mut self) -> u64 {
        self.choice_with(u64::MAX, WyRand::next_u64)
    }

    /// Generates a boolean (`false` is the shrunk minimal value).
    pub fn bool(&mut self) -> bool {
        self.choice_with(1, |rng| u64::from(rng.next_bool())) != 0
    }

    /// Generates a `u8` (with light boundary bias).
    pub fn u8(&mut self) -> u8 {
        self.choice_with(u64::from(u8::MAX), |rng| {
            let bucket = rng.next_u8() & 0x0f;
            if bucket < 2 {
                u64::from(BOUNDARY_U8[rng.range_u64(0, (BOUNDARY_U8.len() - 1) as u64) as usize])
            } else {
                u64::from(rng.next_u8())
            }
        }) as u8
    }

    /// Generates a `u16` (with light boundary bias).
    pub fn u16(&mut self) -> u16 {
        self.choice_with(u64::from(u16::MAX), |rng| {
            let bucket = rng.next_u8() & 0x0f;
            if bucket < 2 {
                u64::from(BOUNDARY_U16[rng.range_u64(0, (BOUNDARY_U16.len() - 1) as u64) as usize])
            } else {
                u64::from(rng.next_u16())
            }
        }) as u16
    }

    /// Generates a `u32` (with light boundary bias).
    pub fn u32(&mut self) -> u32 {
        self.choice_with(u64::from(u32::MAX), |rng| {
            let bucket = rng.next_u8() & 0x0f;
            if bucket < 2 {
                u64::from(BOUNDARY_U32[rng.range_u64(0, (BOUNDARY_U32.len() - 1) as u64) as usize])
            } else {
                u64::from(rng.next_u32())
            }
        }) as u32
    }

    /// Generates a `u64` (with light boundary bias).
    pub fn u64(&mut self) -> u64 {
        self.choice_with(u64::MAX, |rng| {
            let bucket = rng.next_u8() & 0x0f;
            if bucket < 2 {
                BOUNDARY_U64[rng.range_u64(0, (BOUNDARY_U64.len() - 1) as u64) as usize]
            } else if bucket < 4 {
                rng.range_u64(0, 1024)
            } else {
                rng.next_u64()
            }
        })
    }

    /// Generates a signed `i64`, ZigZag-encoded on the choice tape so shrinking
    /// moves smoothly toward `0` (`0, -1, 1, -2, 2, ...`).
    pub fn i64(&mut self) -> i64 {
        let encoded = self.choice_with(u64::MAX, |rng| {
            let bucket = rng.next_u8() & 0x0f;
            let val = if bucket < 2 {
                BOUNDARY_I64[rng.range_u64(0, (BOUNDARY_I64.len() - 1) as u64) as usize]
            } else if bucket < 4 {
                (rng.range_u64(0, 2048) as i64) - 1024
            } else {
                rng.next_u64() as i64
            };
            zigzag_encode(val)
        });
        zigzag_decode(encoded)
    }

    /// Generates a `u128` encoded as `(hi, lo)` on the tape so shrinking minimizes
    /// high limbs to `0` first and then shrinks the low limb.
    pub fn u128(&mut self) -> u128 {
        self.span(|g| {
            let (hi, lo) = match &mut g.mode {
                GenMode::Record { rng, tape } => {
                    let bucket = rng.next_u8() & 0x0f;
                    let val = if bucket < 2 {
                        BOUNDARY_U128[rng.range_u64(0, (BOUNDARY_U128.len() - 1) as u64) as usize]
                    } else if bucket < 4 {
                        u128::from(rng.next_u64())
                    } else {
                        (u128::from(rng.next_u64()) << 64) | u128::from(rng.next_u64())
                    };
                    let hi = (val >> 64) as u64;
                    let lo = val as u64;
                    tape.push(hi);
                    tape.push(lo);
                    (hi, lo)
                }
                GenMode::Replay { tape, cursor } => {
                    let hi = tape.get(*cursor).copied().unwrap_or(0);
                    *cursor += 1;
                    let lo = tape.get(*cursor).copied().unwrap_or(0);
                    *cursor += 1;
                    (hi, lo)
                }
            };
            (u128::from(hi) << 64) | u128::from(lo)
        })
    }

    /// Generates a `u64` heavily weighted toward protocol/arithmetic boundary values:
    /// `0, 1, 2, u8::MAX, u16::MAX, u32::MAX, 2^63-1, 2^63, 2^64-3, 2^64-2, 2^64-1`.
    pub fn boundary_u64(&mut self) -> u64 {
        self.choice_with(u64::MAX, |rng| match rng.next_u8() % 8 {
            0..=3 => BOUNDARY_U64[rng.range_u64(0, (BOUNDARY_U64.len() - 1) as u64) as usize],
            4 | 5 => rng.range_u64(0, 1024),
            _ => rng.next_u64(),
        })
    }

    /// Generates a signed `i64` heavily weighted toward signed boundary values
    /// (`0, ±1, ±2, i32::MIN/MAX, i64::MIN, i64::MIN+1, i64::MAX-1, i64::MAX`).
    pub fn boundary_i64(&mut self) -> i64 {
        let encoded = self.choice_with(u64::MAX, |rng| {
            let val = match rng.next_u8() % 8 {
                0..=3 => BOUNDARY_I64[rng.range_u64(0, (BOUNDARY_I64.len() - 1) as u64) as usize],
                4 | 5 => (rng.range_u64(0, 2048) as i64) - 1024,
                _ => rng.next_u64() as i64,
            };
            zigzag_encode(val)
        });
        zigzag_decode(encoded)
    }

    /// Generates a `u128` heavily weighted toward 64-bit and 128-bit boundaries.
    pub fn boundary_u128(&mut self) -> u128 {
        self.span(|g| {
            let (hi, lo) = match &mut g.mode {
                GenMode::Record { rng, tape } => {
                    let val = match rng.next_u8() % 8 {
                        0..=3 => {
                            BOUNDARY_U128
                                [rng.range_u64(0, (BOUNDARY_U128.len() - 1) as u64) as usize]
                        }
                        4 | 5 => u128::from(rng.range_u64(0, 1024)),
                        _ => (u128::from(rng.next_u64()) << 64) | u128::from(rng.next_u64()),
                    };
                    let hi = (val >> 64) as u64;
                    let lo = val as u64;
                    tape.push(hi);
                    tape.push(lo);
                    (hi, lo)
                }
                GenMode::Replay { tape, cursor } => {
                    let hi = tape.get(*cursor).copied().unwrap_or(0);
                    *cursor += 1;
                    let lo = tape.get(*cursor).copied().unwrap_or(0);
                    *cursor += 1;
                    (hi, lo)
                }
            };
            (u128::from(hi) << 64) | u128::from(lo)
        })
    }

    /// Generates a `u32` heavily weighted toward 8/16/31/32-bit boundaries.
    pub fn boundary_u32(&mut self) -> u32 {
        self.choice_with(u64::from(u32::MAX), |rng| match rng.next_u8() % 8 {
            0..=3 => {
                u64::from(BOUNDARY_U32[rng.range_u64(0, (BOUNDARY_U32.len() - 1) as u64) as usize])
            }
            4 | 5 => rng.range_u64(0, 256),
            _ => u64::from(rng.next_u32()),
        }) as u32
    }

    /// Generates a `u16` heavily weighted toward 8/15/16-bit boundaries.
    pub fn boundary_u16(&mut self) -> u16 {
        self.choice_with(u64::from(u16::MAX), |rng| match rng.next_u8() % 8 {
            0..=3 => {
                u64::from(BOUNDARY_U16[rng.range_u64(0, (BOUNDARY_U16.len() - 1) as u64) as usize])
            }
            4 | 5 => rng.range_u64(0, 64),
            _ => u64::from(rng.next_u16()),
        }) as u16
    }

    /// Generates a `u8` heavily weighted toward `0, 1, 2, 127, 128, 253, 254, 255`.
    pub fn boundary_u8(&mut self) -> u8 {
        self.choice_with(u64::from(u8::MAX), |rng| match rng.next_u8() % 8 {
            0..=3 => {
                u64::from(BOUNDARY_U8[rng.range_u64(0, (BOUNDARY_U8.len() - 1) as u64) as usize])
            }
            _ => u64::from(rng.next_u8()),
        }) as u8
    }

    /// Generates a `u64` in the inclusive range `range`.
    ///
    /// # Panics
    /// Panics if `range.is_empty()`.
    pub fn range_u64(&mut self, range: RangeInclusive<u64>) -> u64 {
        let lo = *range.start();
        let hi = *range.end();
        assert!(lo <= hi, "empty range_u64: {lo}..={hi}");
        let span = hi - lo;
        let offset = self.choice_with(span, |rng| rng.range_u64(0, span));
        lo + offset
    }

    /// Generates an `i64` in the inclusive range `range`.
    ///
    /// # Panics
    /// Panics if `range.is_empty()`.
    pub fn range_i64(&mut self, range: RangeInclusive<i64>) -> i64 {
        let lo = *range.start();
        let hi = *range.end();
        assert!(lo <= hi, "empty range_i64: {lo}..={hi}");
        let span = lo.abs_diff(hi);
        let offset = self.choice_with(span, |rng| rng.range_u64(0, span));
        lo.wrapping_add_unsigned(offset)
    }

    /// Generates a `usize` in the inclusive range `range`.
    ///
    /// # Panics
    /// Panics if `range.is_empty()`.
    pub fn range_usize(&mut self, range: RangeInclusive<usize>) -> usize {
        let lo = *range.start();
        let hi = *range.end();
        assert!(lo <= hi, "empty range_usize: {lo}..={hi}");
        self.range_u64((lo as u64)..=(hi as u64)) as usize
    }

    /// Generates a valid index in `0..len`.
    ///
    /// # Panics
    /// Panics if `len == 0`.
    pub fn choose_index(&mut self, len: usize) -> usize {
        assert!(len > 0, "choose_index requires non-empty slice/length");
        self.range_usize(0..=(len - 1))
    }

    /// Selects one element uniformly from `choices` (shrinking toward index `0`).
    ///
    /// # Panics
    /// Panics if `choices.is_empty()`.
    pub fn one_of<'b, T>(&mut self, choices: &'b [T]) -> &'b T {
        let idx = self.choose_index(choices.len());
        &choices[idx]
    }

    /// Generates a vector with length in `len_range`, drawing each element via `f`.
    ///
    /// Uses continuation choices and per-element spans so the tape shrinker can
    /// delete arbitrary subsets of elements cleanly in logarithmic passes.
    ///
    /// # Panics
    /// Panics if `len_range.is_empty()`.
    pub fn vec_of<T>(
        &mut self,
        len_range: RangeInclusive<usize>,
        mut f: impl FnMut(&mut Self) -> T,
    ) -> Vec<T> {
        let min_len = *len_range.start();
        let max_len = *len_range.end();
        assert!(
            min_len <= max_len,
            "empty vec_of range: {min_len}..={max_len}"
        );

        let target_len = match &mut self.mode {
            GenMode::Record { rng, .. } => {
                if min_len == max_len {
                    min_len
                } else {
                    match rng.next_u8() % 10 {
                        0 => min_len,
                        1 => min_len.saturating_add(1).min(max_len),
                        2 => max_len,
                        _ => rng.range_u64(min_len as u64, max_len as u64) as usize,
                    }
                }
            }
            GenMode::Replay { .. } => max_len,
        };

        let mut out = Vec::with_capacity(min_len.min(64));
        for idx in 0..max_len {
            let elem_start = self.consumed();
            if idx >= min_len {
                let keep = self.choice_with(1, |_| u64::from(idx < target_len)) != 0;
                if !keep {
                    break;
                }
            }
            let item = f(self);
            let elem_end = self.consumed();
            if elem_end > elem_start {
                self.spans.push((elem_start, elem_end));
            }
            out.push(item);
        }
        out
    }

    /// Generates a byte vector with length in `len_range`.
    pub fn bytes(&mut self, len_range: RangeInclusive<usize>) -> Vec<u8> {
        self.vec_of(len_range, Self::u8)
    }

    /// Generates a fixed-length byte array `[u8; N]`.
    pub fn fixed_bytes<const N: usize>(&mut self) -> [u8; N] {
        self.span(|g| {
            let mut arr = [0u8; N];
            for slot in &mut arr {
                *slot = g.u8();
            }
            arr
        })
    }

    /// Generates a printable ASCII string (`0x20..=0x7e`) with length in `len_range`.
    pub fn ascii_string(&mut self, len_range: RangeInclusive<usize>) -> String {
        let raw = self.vec_of(len_range, |g| g.range_u64(0x20..=0x7e) as u8);
        // SAFETY-FREE: every byte is strictly within 0x20..=0x7e (valid UTF-8).
        String::from_utf8(raw).expect("printable ASCII is valid UTF-8")
    }
}

#[inline]
const fn zigzag_encode(x: i64) -> u64 {
    ((x << 1) ^ (x >> 63)) as u64
}

#[inline]
const fn zigzag_decode(z: u64) -> i64 {
    ((z >> 1) as i64) ^ -((z & 1) as i64)
}

fn format_panic_payload(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        format!("panic: {s}")
    } else if let Some(s) = payload.downcast_ref::<String>() {
        format!("panic: {s}")
    } else {
        "panic: <non-string payload>".to_owned()
    }
}

struct EvalFailure {
    message: String,
    consumed: usize,
    spans: Vec<(usize, usize)>,
}

fn eval_tape<F, R>(tape: &[u64], prop: &mut F) -> Option<EvalFailure>
where
    F: FnMut(&mut Gen<'_>) -> R,
    R: PropOutcome,
{
    let mut gen = Gen::from_tape(tape);
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| prop(&mut gen)));
    let (_recorded, consumed, spans) = gen.into_parts();
    match outcome {
        Ok(res) => match res.into_result() {
            Ok(()) => None,
            Err(message) => Some(EvalFailure {
                message,
                consumed,
                spans,
            }),
        },
        Err(payload) => Some(EvalFailure {
            message: format_panic_payload(payload),
            consumed,
            spans,
        }),
    }
}

struct ShrinkState {
    tape: Vec<u64>,
    message: String,
    spans: Vec<(usize, usize)>,
    steps: usize,
    max_steps: usize,
}

fn canonicalize_tape(cand: &[u64], consumed: usize) -> Vec<u64> {
    let mut out = Vec::with_capacity(consumed);
    if cand.len() >= consumed {
        out.extend_from_slice(&cand[..consumed]);
    } else {
        out.extend_from_slice(cand);
        out.resize(consumed, 0);
    }
    out
}

impl ShrinkState {
    fn try_candidate<F, R>(&mut self, cand: Vec<u64>, prop: &mut F) -> bool
    where
        F: FnMut(&mut Gen<'_>) -> R,
        R: PropOutcome,
    {
        if self.steps >= self.max_steps {
            return false;
        }
        if (cand.len(), &cand) >= (self.tape.len(), &self.tape) {
            return false;
        }
        self.steps += 1;
        if let Some(fail) = eval_tape(&cand, prop) {
            let next = canonicalize_tape(&cand, fail.consumed);
            if (next.len(), &next) < (self.tape.len(), &self.tape) {
                self.tape = next;
                self.message = fail.message;
                self.spans = fail.spans;
                return true;
            }
        }
        false
    }

    fn shrink<F, R>(&mut self, prop: &mut F)
    where
        F: FnMut(&mut Gen<'_>) -> R,
        R: PropOutcome,
    {
        // Fast check: does the empty/all-zero tape already fail?
        if !self.tape.is_empty() {
            let _ = self.try_candidate(Vec::new(), prop);
        }

        loop {
            if self.steps >= self.max_steps {
                break;
            }
            let start_tape = self.tape.clone();

            self.pass_suffix_truncation(prop);
            self.pass_span_deletion(prop);
            self.pass_window_deletion(prop);
            self.pass_span_zeroing(prop);
            self.pass_binary_search_elements(prop);
            self.pass_carry_borrow(prop);
            self.pass_adjacent_swap(prop);

            if self.tape == start_tape {
                break;
            }
        }
    }

    /// Pass 1: binary search for the shortest failing prefix.
    fn pass_suffix_truncation<F, R>(&mut self, prop: &mut F)
    where
        F: FnMut(&mut Gen<'_>) -> R,
        R: PropOutcome,
    {
        if self.tape.len() <= 1 {
            return;
        }
        let mut lo = 0usize;
        let mut hi = self.tape.len();
        while lo + 1 < hi && self.steps < self.max_steps {
            let mid = lo + (hi - lo) / 2;
            let cand = self.tape[..mid].to_vec();
            if self.try_candidate(cand, prop) {
                hi = self.tape.len();
            } else {
                lo = mid;
            }
        }
    }

    /// Pass 2: delta-debugging deletion of recorded generator spans.
    fn pass_span_deletion<F, R>(&mut self, prop: &mut F)
    where
        F: FnMut(&mut Gen<'_>) -> R,
        R: PropOutcome,
    {
        // Collect top-level non-overlapping spans for chunked ddmin deletion, plus
        // individual nested spans for fine-grained deletion.
        let mut chunk_divisor = 2usize;
        loop {
            if self.steps >= self.max_steps {
                return;
            }
            let valid_spans = self.valid_non_overlapping_spans();
            if valid_spans.is_empty() {
                break;
            }
            let chunk_size = valid_spans.len() / chunk_divisor;
            if chunk_size == 0 {
                break;
            }
            let mut deleted_any = false;
            let mut idx = 0usize;
            while idx < valid_spans.len() && self.steps < self.max_steps {
                let end_idx = (idx + chunk_size).min(valid_spans.len());
                let slice_start = valid_spans[idx].0;
                let slice_end = valid_spans[end_idx - 1].1;
                if slice_start < slice_end && slice_end <= self.tape.len() {
                    let mut cand = Vec::with_capacity(self.tape.len() - (slice_end - slice_start));
                    cand.extend_from_slice(&self.tape[..slice_start]);
                    cand.extend_from_slice(&self.tape[slice_end..]);
                    if self.try_candidate(cand, prop) {
                        deleted_any = true;
                        break;
                    }
                }
                idx = end_idx;
            }
            if deleted_any {
                continue;
            }
            if chunk_size == 1 {
                break;
            }
            chunk_divisor = chunk_divisor.saturating_mul(2);
        }

        // Also try deleting individual spans (including inner spans).
        let mut cursor = 0usize;
        loop {
            if self.steps >= self.max_steps {
                return;
            }
            let spans = self.valid_all_spans();
            if cursor >= spans.len() {
                break;
            }
            let (s, e) = spans[cursor];
            let mut cand = Vec::with_capacity(self.tape.len() - (e - s));
            cand.extend_from_slice(&self.tape[..s]);
            cand.extend_from_slice(&self.tape[e..]);
            if self.try_candidate(cand, prop) {
                cursor = 0;
            } else {
                cursor += 1;
            }
        }
    }

    /// Pass 3: greedy raw-slice deletion (widths 8, 4, 2, 1) for unstructured tapes.
    fn pass_window_deletion<F, R>(&mut self, prop: &mut F)
    where
        F: FnMut(&mut Gen<'_>) -> R,
        R: PropOutcome,
    {
        for width in [8usize, 4, 2, 1] {
            let mut i = 0usize;
            while i + width <= self.tape.len() && self.steps < self.max_steps {
                let mut cand = Vec::with_capacity(self.tape.len() - width);
                cand.extend_from_slice(&self.tape[..i]);
                cand.extend_from_slice(&self.tape[i + width..]);
                if !self.try_candidate(cand, prop) {
                    i += 1;
                }
            }
        }
    }

    /// Pass 4: zero out entire spans in a single evaluation.
    fn pass_span_zeroing<F, R>(&mut self, prop: &mut F)
    where
        F: FnMut(&mut Gen<'_>) -> R,
        R: PropOutcome,
    {
        let spans = self.valid_all_spans();
        for (s, e) in spans {
            if self.steps >= self.max_steps {
                return;
            }
            if e <= self.tape.len() && self.tape[s..e].iter().any(|&v| v != 0) {
                let mut cand = self.tape.clone();
                cand[s..e].fill(0);
                let _ = self.try_candidate(cand, prop);
            }
        }
    }

    /// Pass 5: binary-search each choice toward `0`.
    fn pass_binary_search_elements<F, R>(&mut self, prop: &mut F)
    where
        F: FnMut(&mut Gen<'_>) -> R,
        R: PropOutcome,
    {
        let mut idx = 0usize;
        while idx < self.tape.len() && self.steps < self.max_steps {
            let cur = self.tape[idx];
            if cur == 0 {
                idx += 1;
                continue;
            }
            // Fast path: try zero first.
            let mut zero_cand = self.tape.clone();
            zero_cand[idx] = 0;
            if self.try_candidate(zero_cand, prop) {
                idx += 1;
                continue;
            }

            let mut lo = 0u64;
            let mut hi = self.tape[idx];
            while lo + 1 < hi && self.steps < self.max_steps && idx < self.tape.len() {
                let mid = lo + (hi - lo) / 2;
                let mut cand = self.tape.clone();
                cand[idx] = mid;
                if self.try_candidate(cand, prop) {
                    if idx < self.tape.len() {
                        hi = self.tape[idx];
                    } else {
                        break;
                    }
                } else {
                    lo = mid;
                }
            }
            idx += 1;
        }
    }

    /// Pass 5b: carry-borrow across adjacent choices (`(a, b) -> (a - 1, u64::MAX)`)
    /// so multi-limb values like `u128` cross limb boundaries cleanly (e.g. `2 << 64` -> `(1 << 64) + k`).
    fn pass_carry_borrow<F, R>(&mut self, prop: &mut F)
    where
        F: FnMut(&mut Gen<'_>) -> R,
        R: PropOutcome,
    {
        let mut idx = 0usize;
        while idx + 1 < self.tape.len() && self.steps < self.max_steps {
            if self.tape[idx] > 0 && self.tape[idx + 1] < u64::MAX {
                let mut cand = self.tape.clone();
                cand[idx] -= 1;
                cand[idx + 1] = u64::MAX;
                let _ = self.try_candidate(cand, prop);
            }
            idx += 1;
        }
    }

    /// Pass 6: lexicographically order adjacent choices where swapping preserves failure.
    fn pass_adjacent_swap<F, R>(&mut self, prop: &mut F)
    where
        F: FnMut(&mut Gen<'_>) -> R,
        R: PropOutcome,
    {
        let mut idx = 0usize;
        while idx + 1 < self.tape.len() && self.steps < self.max_steps {
            if self.tape[idx] > self.tape[idx + 1] {
                let mut cand = self.tape.clone();
                cand.swap(idx, idx + 1);
                let _ = self.try_candidate(cand, prop);
            }
            idx += 1;
        }
    }

    fn valid_all_spans(&self) -> Vec<(usize, usize)> {
        let len = self.tape.len();
        let mut spans: Vec<(usize, usize)> = self
            .spans
            .iter()
            .copied()
            .filter(|&(s, e)| s < e && e <= len)
            .collect();
        // Sort longest spans first, then earliest start, and deduplicate.
        spans.sort_by(|a, b| (b.1 - b.0).cmp(&(a.1 - a.0)).then_with(|| a.0.cmp(&b.0)));
        spans.dedup();
        spans
    }

    fn valid_non_overlapping_spans(&self) -> Vec<(usize, usize)> {
        let len = self.tape.len();
        let mut spans: Vec<(usize, usize)> = self
            .spans
            .iter()
            .copied()
            .filter(|&(s, e)| s < e && e <= len)
            .collect();
        spans.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| (b.1 - b.0).cmp(&(a.1 - a.0))));
        let mut out = Vec::new();
        let mut last_end = 0usize;
        for (s, e) in spans {
            if s >= last_end {
                out.push((s, e));
                last_end = e;
            }
        }
        out
    }
}

/// Runs a property test with `config`, returning `Err(PropFailure)` on failure instead
/// of panicking.
pub fn try_check_prop<F, R>(name: &str, config: PropConfig, mut prop: F) -> Result<(), PropFailure>
where
    F: FnMut(&mut Gen<'_>) -> R,
    R: PropOutcome,
{
    if let Some(ref tape) = config.replay_tape {
        if let Some(fail) = eval_tape(tape.choices(), &mut prop) {
            return Err(shrink_failure(
                name,
                config.seed,
                0,
                tape.clone(),
                fail,
                config.max_shrink_steps,
                &mut prop,
            ));
        }
    }

    let mut master_rng = WyRand::new(config.seed);
    for case_index in 0..config.cases {
        let case_seed = master_rng.next_u64();
        let mut gen = Gen::from_seed(case_seed);
        let outcome = panic::catch_unwind(AssertUnwindSafe(|| prop(&mut gen)));
        let (tape, consumed, spans) = gen.into_parts();
        let maybe_err = match outcome {
            Ok(res) => res.into_result().err(),
            Err(payload) => Some(format_panic_payload(payload)),
        };
        if let Some(message) = maybe_err {
            let fail = EvalFailure {
                message,
                consumed,
                spans,
            };
            return Err(shrink_failure(
                name,
                config.seed,
                case_index,
                tape,
                fail,
                config.max_shrink_steps,
                &mut prop,
            ));
        }
    }

    Ok(())
}

fn shrink_failure<F, R>(
    name: &str,
    seed: u64,
    case_index: usize,
    original_tape: Tape,
    initial_fail: EvalFailure,
    max_shrink_steps: usize,
    prop: &mut F,
) -> PropFailure
where
    F: FnMut(&mut Gen<'_>) -> R,
    R: PropOutcome,
{
    let initial_tape = canonicalize_tape(original_tape.choices(), initial_fail.consumed);
    let mut state = ShrinkState {
        tape: initial_tape,
        message: initial_fail.message,
        spans: initial_fail.spans,
        steps: 0,
        max_steps: max_shrink_steps,
    };
    state.shrink(prop);
    PropFailure {
        name: name.to_owned(),
        seed,
        case_index,
        original_tape,
        shrunk_tape: Tape::new(state.tape),
        shrink_steps: state.steps,
        message: state.message,
    }
}

/// Runs a property test with [`PropConfig::default()`] (honoring `ZENON_PROP_SEED`,
/// `ZENON_PROP_CASES`, and `ZENON_PROP_TAPE`), panicking with full shrinking and
/// reproduction diagnostics on failure.
pub fn check_prop<F, R>(name: &str, prop: F)
where
    F: FnMut(&mut Gen<'_>) -> R,
    R: PropOutcome,
{
    check_prop_with(name, PropConfig::default(), prop);
}

/// Runs a property test with an explicit [`PropConfig`], panicking with full shrinking
/// and reproduction diagnostics on failure.
pub fn check_prop_with<F, R>(name: &str, config: PropConfig, prop: F)
where
    F: FnMut(&mut Gen<'_>) -> R,
    R: PropOutcome,
{
    if let Err(failure) = try_check_prop(name, config, prop) {
        panic!("{failure}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn wyrand_is_deterministic_and_within_range() {
        let mut a = WyRand::new(0x1234_5678_9abc_def0);
        let mut b = WyRand::new(0x1234_5678_9abc_def0);
        for _ in 0..1_000 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        assert_eq!(a.state(), b.state());

        let mut rng = WyRand::new(7);
        for _ in 0..2_000 {
            let v = rng.range_u64(13, 29);
            assert!((13..=29).contains(&v));
        }
        assert_eq!(rng.range_u64(42, 42), 42);

        let mut buf_a = [0u8; 37];
        let mut buf_b = [0u8; 37];
        WyRand::new(99).fill_bytes(&mut buf_a);
        WyRand::new(99).fill_bytes(&mut buf_b);
        assert_eq!(buf_a, buf_b);
    }

    #[test]
    fn parse_u64_and_tape_csv_roundtrip() {
        assert_eq!(parse_u64_str("42").unwrap(), 42);
        assert_eq!(parse_u64_str("0xdead_beef").unwrap(), 0xdead_beef);
        assert_eq!(parse_u64_str("0X10").unwrap(), 16);
        assert!(parse_u64_str("not_a_num").is_err());

        let tape = Tape::new(vec![0, 1, 255, u64::MAX]);
        let encoded = tape.to_hex_csv();
        assert_eq!(encoded, "0x0,0x1,0xff,0xffffffffffffffff");
        assert_eq!(Tape::from_hex_csv(&encoded).unwrap(), tape);
        assert!(Tape::from_hex_csv("").unwrap().is_empty());
    }

    #[test]
    fn zigzag_roundtrips_extremes_and_orders_magnitudes() {
        let samples = [
            0i64,
            -1,
            1,
            -2,
            2,
            -42,
            42,
            i64::MIN,
            i64::MIN + 1,
            i64::MAX,
        ];
        for s in samples {
            assert_eq!(zigzag_decode(zigzag_encode(s)), s);
        }
        assert!(zigzag_encode(0) < zigzag_encode(-1));
        assert!(zigzag_encode(-1) < zigzag_encode(1));
        assert!(zigzag_encode(1) < zigzag_encode(-2));
        assert!(zigzag_encode(-2) < zigzag_encode(2));
    }

    #[test]
    fn record_and_replay_produce_bit_identical_values() {
        #[derive(Debug, PartialEq, Eq)]
        struct Sample {
            b: bool,
            v8: u8,
            v16: u16,
            v32: u32,
            v64: u64,
            vi64: i64,
            v128: u128,
            bu64: u64,
            bi64: i64,
            bu128: u128,
            r64: u64,
            ri64: i64,
            fixed: [u8; 16],
            bytes: Vec<u8>,
            text: String,
            vec: Vec<(u16, bool)>,
            picked: &'static str,
        }

        const CHOICES: &[&str] = &["alpha", "beta", "gamma", "delta"];

        let draw = |g: &mut Gen<'_>| Sample {
            b: g.bool(),
            v8: g.u8(),
            v16: g.u16(),
            v32: g.u32(),
            v64: g.u64(),
            vi64: g.i64(),
            v128: g.u128(),
            bu64: g.boundary_u64(),
            bi64: g.boundary_i64(),
            bu128: g.boundary_u128(),
            r64: g.range_u64(10..=1_000),
            ri64: g.range_i64(-500..=500),
            fixed: g.fixed_bytes::<16>(),
            bytes: g.bytes(0..=32),
            text: g.ascii_string(0..=24),
            vec: g.vec_of(1..=12, |g| (g.u16(), g.bool())),
            picked: g.one_of::<&str>(CHOICES),
        };

        for seed in 0..200u64 {
            let mut gen = Gen::from_seed(seed);
            let recorded = draw(&mut gen);
            let tape = gen.into_tape();
            let replayed = tape.replay(draw);
            assert_eq!(recorded, replayed, "mismatch for seed {seed}");
            assert!(recorded.text.bytes().all(|b| (0x20..=0x7e).contains(&b)));
            assert!((1..=12).contains(&recorded.vec.len()));
            assert!(recorded.bytes.len() <= 32);
        }
    }

    #[test]
    fn boundary_u64_hits_all_required_edge_values() {
        let mut seen = HashSet::new();
        let mut gen = Gen::from_seed(0x00c0_ffee);
        for _ in 0..1_000 {
            seen.insert(gen.boundary_u64());
        }
        for required in [
            0u64,
            1,
            2,
            (1u64 << 63) - 1,
            1u64 << 63,
            u64::MAX - 2,
            u64::MAX - 1,
            u64::MAX,
        ] {
            assert!(
                seen.contains(&required),
                "boundary_u64 missed required value {required:#x}"
            );
        }
    }

    #[test]
    fn shrinks_u64_to_exact_threshold() {
        let err = try_check_prop(
            "u64_threshold",
            PropConfig::with_seed(0x1111).cases(500),
            |g| {
                let x = g.u64();
                prop_assert!(x < 42, "got {x}");
                Ok(())
            },
        )
        .expect_err("property must fail");

        let shrunk = err.shrunk_tape.replay(Gen::u64);
        assert_eq!(shrunk, 42);
        assert!(err.shrink_steps > 0);
        assert!(err
            .to_string()
            .contains("ZENON_PROP_SEED=0x0000000000001111"));
    }

    #[test]
    fn shrinks_signed_i64_to_exact_negative_threshold() {
        let err = try_check_prop(
            "i64_threshold",
            PropConfig::with_seed(0x2222).cases(500),
            |g| {
                let x = g.i64();
                prop_assert!(x > -17, "got {x}");
                Ok(())
            },
        )
        .expect_err("property must fail");

        let shrunk = err.shrunk_tape.replay(Gen::i64);
        assert_eq!(shrunk, -17);
    }

    #[test]
    fn shrinks_u128_to_exact_threshold() {
        let threshold = (1u128 << 64) + 5;
        let err = try_check_prop(
            "u128_threshold",
            PropConfig::with_seed(0x3333).cases(500),
            |g| {
                let x = g.u128();
                prop_assert!(x < threshold, "got {x}");
                Ok(())
            },
        )
        .expect_err("property must fail");

        let shrunk = err.shrunk_tape.replay(Gen::u128);
        assert_eq!(shrunk, threshold);
    }

    #[test]
    fn shrinks_vector_to_exact_minimal_counterexample() {
        let err = try_check_prop(
            "vec_minimal",
            PropConfig::with_seed(0x4444).cases(500),
            |g| {
                let v = g.vec_of(0..=24, Gen::u64);
                let big_count = v.iter().filter(|&&x| x >= 10).count();
                prop_assert!(big_count < 2, "found >=2 elements >= 10: {v:?}");
                Ok(())
            },
        )
        .expect_err("property must fail");

        let shrunk = err.shrunk_tape.replay(|g| g.vec_of(0..=24, Gen::u64));
        assert_eq!(shrunk, vec![10, 10]);
    }

    #[test]
    fn shrinks_bytes_and_ascii_string_minimally() {
        let err_bytes = try_check_prop(
            "bytes_minimal",
            PropConfig::with_seed(0x5555).cases(500),
            |g| {
                let b = g.bytes(0..=32);
                let bad = b.len() >= 3 && b.contains(&0xab);
                prop_assert!(!bad, "bad bytes len={}", b.len());
                Ok(())
            },
        )
        .expect_err("property must fail");

        let shrunk_bytes = err_bytes.shrunk_tape.replay(|g| g.bytes(0..=32));
        assert_eq!(shrunk_bytes.len(), 3);
        assert!(shrunk_bytes.contains(&0xab));
        assert_eq!(
            shrunk_bytes.iter().filter(|&&x| x == 0).count(),
            2,
            "non-trigger bytes must shrink to 0: {shrunk_bytes:?}"
        );

        let err_str = try_check_prop(
            "ascii_minimal",
            PropConfig::with_seed(0x6666).cases(1_000),
            |g| {
                let s = g.ascii_string(0..=24);
                prop_assert!(!s.contains('Z'), "got {s:?}");
                Ok(())
            },
        )
        .expect_err("property must fail");

        let shrunk_str = err_str.shrunk_tape.replay(|g| g.ascii_string(0..=24));
        assert_eq!(shrunk_str, "Z");
    }

    #[test]
    fn catches_panicking_properties_and_replays_deterministically() {
        let cfg = PropConfig::with_seed(0x7777).cases(500);
        let f1 = try_check_prop("panic_prop", cfg.clone(), |g| {
            let x = g.range_u64(0..=100);
            assert!(x < 25, "x was {x}");
        })
        .expect_err("must fail");

        let f2 = try_check_prop("panic_prop", cfg, |g| {
            let x = g.range_u64(0..=100);
            assert!(x < 25, "x was {x}");
        })
        .expect_err("must fail");

        assert_eq!(f1, f2);
        assert_eq!(f1.shrunk_tape.replay(|g| g.range_u64(0..=100)), 25);

        // Replaying the shrunk tape directly fails immediately on case #0.
        let replayed = try_check_prop(
            "panic_prop",
            PropConfig::with_seed(0)
                .cases(0)
                .replay_tape(f1.shrunk_tape.clone()),
            |g| {
                let x = g.range_u64(0..=100);
                prop_assert!(x < 25);
                Ok(())
            },
        )
        .expect_err("replayed shrunk tape must fail");
        assert_eq!(replayed.shrunk_tape, f1.shrunk_tape);
    }

    #[test]
    fn passing_property_succeeds_across_all_outcome_types() {
        check_prop_with("pass_unit", PropConfig::with_seed(1).cases(64), |g| {
            let a = g.u32();
            let b = g.u32();
            assert_eq!(a.wrapping_add(b), b.wrapping_add(a));
        });
        check_prop_with("pass_bool", PropConfig::with_seed(2).cases(64), |g| {
            let x = g.boundary_u64();
            x ^ x == 0
        });
        check_prop_with("pass_result", PropConfig::with_seed(3).cases(64), |g| {
            let v = g.vec_of(0..=16, Gen::u8);
            let mut rev = v.clone();
            rev.reverse();
            rev.reverse();
            prop_assert_eq!(v, rev);
            Ok(())
        });
    }
}
