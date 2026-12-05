//! Minimal error plumbing for the fuzzer harness over `Box<dyn Error>` (formerly `anyhow`).

use std::error::Error as StdError;
use std::fmt;

/// Boxed harness error.
pub type Error = Box<dyn StdError + Send + Sync + 'static>;

/// Harness result.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A message-only error.
#[derive(Debug)]
pub struct Message(pub String);

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl StdError for Message {}

/// Builds a boxed message error.
pub fn msg(text: String) -> Error {
    Box::new(Message(text))
}

/// Attaches context to failures (`"{context}: {cause}"`).
pub trait Context<T> {
    fn with_context<C: fmt::Display, F: FnOnce() -> C>(self, f: F) -> Result<T>;
}

impl<T, E: fmt::Display> Context<T> for std::result::Result<T, E> {
    fn with_context<C: fmt::Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
        self.map_err(|e| msg(format!("{}: {e}", f())))
    }
}

impl<T> Context<T> for Option<T> {
    fn with_context<C: fmt::Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
        self.ok_or_else(|| msg(f().to_string()))
    }
}

/// Polls every future concurrently until all complete (formerly `futures::future::join_all`).
pub async fn join_all<F: std::future::Future>(futs: Vec<F>) -> Vec<F::Output> {
    use std::task::Poll;
    let mut futs: Vec<std::pin::Pin<Box<F>>> = futs.into_iter().map(Box::pin).collect();
    let mut out: Vec<Option<F::Output>> = futs.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (slot, fut) in out.iter_mut().zip(futs.iter_mut()) {
            if slot.is_none() {
                match fut.as_mut().poll(cx) {
                    Poll::Ready(v) => *slot = Some(v),
                    Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    out.into_iter()
        .map(|o| o.expect("every future completed"))
        .collect()
}

/// Seeded deterministic fuzz RNG over [`zenon_common::rand::WyRand`] (formerly `rand::StdRng`).
pub struct StdRng(zenon_common::rand::WyRand);

/// Integer types drawable by [`StdRng::gen_range`].
pub trait RangeInt: Copy {
    fn to_i128(self) -> i128;
    fn from_i128(v: i128) -> Self;
}

macro_rules! range_int {
    ($($t:ty),*) => {$(
        impl RangeInt for $t {
            fn to_i128(self) -> i128 {
                self as i128
            }
            fn from_i128(v: i128) -> Self {
                v as $t
            }
        }
    )*};
}
range_int!(u8, u32, u64, usize, i32, i64);

/// Ranges accepted by [`StdRng::gen_range`], as inclusive `(low, high)` bounds.
pub trait SampleRange<T> {
    fn inclusive_bounds(self) -> (i128, i128);
}

impl<T: RangeInt> SampleRange<T> for std::ops::Range<T> {
    fn inclusive_bounds(self) -> (i128, i128) {
        (self.start.to_i128(), self.end.to_i128() - 1)
    }
}

impl<T: RangeInt> SampleRange<T> for std::ops::RangeInclusive<T> {
    fn inclusive_bounds(self) -> (i128, i128) {
        (self.start().to_i128(), self.end().to_i128())
    }
}

impl StdRng {
    pub fn seed_from_u64(seed: u64) -> Self {
        Self(zenon_common::rand::WyRand::from_seed(seed))
    }

    pub fn gen_range<T: RangeInt, R: SampleRange<T>>(&mut self, range: R) -> T {
        let (low, high) = range.inclusive_bounds();
        assert!(low <= high, "empty gen_range");
        T::from_i128(low + i128::from(self.0.range_u64(0, (high - low) as u64)))
    }

    pub fn gen(&mut self) -> u8 {
        (self.0.next_u32() >> 24) as u8
    }

    pub fn fill(&mut self, dst: &mut [u8]) {
        self.0.fill_bytes(dst);
    }
}

/// Concurrently awaits every fallible future, failing with the first error in input order once
/// all have completed (formerly `futures::future::try_join_all`).
pub async fn try_join_all<T, E, F>(
    futs: impl IntoIterator<Item = F>,
) -> std::result::Result<Vec<T>, E>
where
    F: std::future::Future<Output = std::result::Result<T, E>>,
{
    join_all(futs.into_iter().collect())
        .await
        .into_iter()
        .collect()
}
