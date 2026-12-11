//! The pseudo-random source the property tests and fuzzers share, and the
//! fuzzers' wall-clock budget.

use std::time::Duration;

/// One xorshift64 step: advances `state` and returns it.
pub(crate) fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// A xorshift64 stream; the seed must not be 0.
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        xorshift(&mut self.0)
    }

    pub(crate) fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    pub(crate) fn byte(&mut self) -> u8 {
        self.next() as u8
    }

    pub(crate) fn pick(&mut self, items: &[&'static str]) -> &'static str {
        items[self.below(items.len())]
    }
}

/// How long a fuzzer runs: `SYNTHETIX_FUZZ_SECS` seconds, 60 by default.
pub(crate) fn fuzz_budget() -> Duration {
    let seconds = std::env::var("SYNTHETIX_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);
    Duration::from_secs(seconds)
}
