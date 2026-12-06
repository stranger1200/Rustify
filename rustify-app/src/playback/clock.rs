//! Smooth playback position between the engine's progress reports.
//!
//! The engine reports the position about once a second; the bar redraws every
//! few hundred milliseconds. The clock remembers the last reported position
//! and when it arrived, and extrapolates while playing. `Instant`s are passed
//! in so the arithmetic is unit tested without waiting.

use std::time::Instant;

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    base_ms: u64,
    since: Instant,
    running: bool,
}

impl Clock {
    /// Paused at zero.
    pub fn new(now: Instant) -> Self {
        Self {
            base_ms: 0,
            since: now,
            running: false,
        }
    }

    /// Jumps to `ms` (a progress report or a seek), keeping the running state.
    pub fn set(&mut self, ms: u64, now: Instant) {
        self.base_ms = ms;
        self.since = now;
    }

    /// Starts or stops the extrapolation, from the current position.
    pub fn set_running(&mut self, running: bool, now: Instant) {
        self.base_ms = self.raw_ms(now);
        self.since = now;
        self.running = running;
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    fn raw_ms(&self, now: Instant) -> u64 {
        if self.running {
            let elapsed = now.saturating_duration_since(self.since).as_millis() as u64;
            self.base_ms.saturating_add(elapsed)
        } else {
            self.base_ms
        }
    }

    /// The position now, never past the track's `duration_ms` when known.
    pub fn position_ms(&self, now: Instant, duration_ms: Option<u64>) -> u64 {
        let raw = self.raw_ms(now);
        duration_ms.map_or(raw, |duration| raw.min(duration))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn extrapolates_only_while_running() {
        let t0 = Instant::now();
        let mut clock = Clock::new(t0);
        assert_eq!(clock.position_ms(t0 + Duration::from_secs(5), None), 0);

        clock.set(10_000, t0);
        clock.set_running(true, t0);
        assert_eq!(
            clock.position_ms(t0 + Duration::from_millis(2_500), None),
            12_500
        );

        // Pausing freezes the position where the extrapolation had got to.
        clock.set_running(false, t0 + Duration::from_secs(3));
        assert_eq!(
            clock.position_ms(t0 + Duration::from_secs(60), None),
            13_000
        );

        // Resuming continues from there.
        clock.set_running(true, t0 + Duration::from_secs(60));
        assert_eq!(
            clock.position_ms(t0 + Duration::from_secs(61), None),
            14_000
        );
    }

    #[test]
    fn a_report_replaces_the_extrapolation() {
        let t0 = Instant::now();
        let mut clock = Clock::new(t0);
        clock.set_running(true, t0);
        clock.set(30_000, t0 + Duration::from_secs(1));
        assert_eq!(
            clock.position_ms(t0 + Duration::from_millis(1_500), None),
            30_500
        );
    }

    #[test]
    fn never_passes_the_duration() {
        let t0 = Instant::now();
        let mut clock = Clock::new(t0);
        clock.set(9_000, t0);
        clock.set_running(true, t0);
        assert_eq!(
            clock.position_ms(t0 + Duration::from_secs(10), Some(10_000)),
            10_000
        );
        assert_eq!(
            clock.position_ms(t0 + Duration::from_secs(10), None),
            19_000
        );
    }
}
