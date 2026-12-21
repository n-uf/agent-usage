//! The collector's clock: seconds since 1970, as the model counts. The model never reads one;
//! this crate does, and tests give their own.

use std::time::{SystemTime, UNIX_EPOCH};

/// A source of "now".
pub trait Clock: Send + Sync {
    /// Seconds since 1970-01-01 UTC.
    fn now(&self) -> f64;
}

/// The system's clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
    }
}

impl<F: Fn() -> f64 + Send + Sync> Clock for F {
    fn now(&self) -> f64 {
        self()
    }
}

/// A clock that always says the same time: for a call that is given its `now` explicitly
/// (the C ABI's calls are).
#[derive(Clone, Copy, Debug)]
pub struct FixedClock(pub f64);

impl Clock for FixedClock {
    fn now(&self) -> f64 {
        self.0
    }
}

/// A clock that starts at the time the caller gave and moves with this process's monotonic
/// clock: `base + elapsed`. A C ABI call is given its `now` once; a call that waits for a lock,
/// a network reply or `claude` must not keep saying the time it began at, or what it writes
/// ("written at") would lag behind what another process reads ("now"), and the entry would look
/// like it came from the future.
#[derive(Clone, Copy, Debug)]
pub struct ElapsedClock {
    base: f64,
    started: std::time::Instant,
}

impl ElapsedClock {
    /// A clock that says `base` now and moves on from there.
    pub fn starting_at(base: f64) -> ElapsedClock {
        ElapsedClock {
            base,
            started: std::time::Instant::now(),
        }
    }
}

impl Clock for ElapsedClock {
    fn now(&self) -> f64 {
        self.base + self.started.elapsed().as_secs_f64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_elapsed_clock_starts_at_the_given_time_and_moves_on() {
        let c = ElapsedClock::starting_at(1_800_000_000.0);
        let a = c.now();
        assert!((1_800_000_000.0..1_800_000_000.5).contains(&a));
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert!(c.now() >= a + 0.05);
    }
}
