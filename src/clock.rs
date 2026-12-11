//! The LED clock: the playback position as the deck shows it.
//!
//! NPLAY sends a position with the CLOCK_MONOTONIC moment it was sampled
//! (`sampled_at`). The deck counts on from that moment, not from when the
//! message was handled, and when a newer message disagrees a little (a
//! resync, a correction from the Spotify receiver) the shown time glides to
//! it within a few seconds (at most 10 % faster or slower) instead of
//! jumping: the seconds keep ticking evenly. A real jump (a seek, another
//! track, a pause or a resume, or an error of a second or more) is shown at
//! once.

use std::time::{Duration, Instant};

/// Errors from this size on are shown at once.
const SNAP: f64 = 1.0;
/// A smaller error is caught up within about this time.
const CATCH_UP: f64 = 2.0;
/// The most the shown time runs faster or slower than real time.
const MAX_SLEW: f64 = 0.10;

/// The `Instant` NPLAY sampled a position at, from its CLOCK_MONOTONIC
/// seconds. Falls back to `received` when the time is missing or does not
/// fit this machine's clock (a remote NPLAY).
pub fn sampled_instant(sampled_at: f64, received: Instant) -> Instant {
    if !(sampled_at.is_finite() && sampled_at > 0.0) {
        return received;
    }
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a valid timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    let now_mono = ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9;
    let now = Instant::now();
    let age = now_mono - sampled_at;
    if !(-0.05..=2.0).contains(&age) {
        return received;
    }
    now.checked_sub(Duration::from_secs_f64(age.max(0.0)))
        .unwrap_or(received)
}

#[derive(Clone, Debug, Default)]
pub struct SmoothClock {
    pos: f64,
    at: Option<Instant>,
    rate: f64,
    running: bool,
    key: Option<String>,
}

impl SmoothClock {
    /// The shown position at `now`.
    pub fn at(&self, now: Instant) -> f64 {
        match self.at {
            Some(at) if self.running => {
                self.pos + now.saturating_duration_since(at).as_secs_f64() * self.rate
            }
            _ => self.pos,
        }
    }

    /// Follow `target`, the true position at `now`. `key` names the track.
    pub fn update(&mut self, target: f64, running: bool, key: Option<&str>, now: Instant) {
        let shown = self.at(now);
        let err = target - shown;
        let jump = self.at.is_none()
            || !running
            || !self.running
            || key != self.key.as_deref()
            || err.abs() >= SNAP;
        if jump {
            self.pos = target;
            self.rate = 1.0;
        } else {
            self.pos = shown;
            self.rate = (1.0 + err / CATCH_UP).clamp(1.0 - MAX_SLEW, 1.0 + MAX_SLEW);
        }
        self.at = Some(now);
        self.running = running;
        if key != self.key.as_deref() {
            self.key = key.map(str::to_string);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn small_corrections_glide_without_going_back() {
        let t0 = Instant::now();
        let mut c = SmoothClock::default();
        c.update(10.0, true, Some("a"), t0);
        assert_eq!(c.at(t0 + ms(500)), 10.5);
        // A resync says the music is 300 ms behind what is shown.
        let mut last = c.at(t0 + ms(1000));
        let mut t = t0 + ms(1000);
        let truth = |t: Instant| 10.7 + t.duration_since(t0 + ms(1000)).as_secs_f64();
        for _ in 0..200 {
            c.update(truth(t), true, Some("a"), t);
            t += ms(33);
            let now = c.at(t);
            assert!(now > last, "the clock never runs backwards");
            let step = now - last;
            assert!((0.029..=0.037).contains(&step), "even ticks: {step}");
            last = now;
        }
        assert!((c.at(t) - truth(t)).abs() < 0.02, "caught up");
    }

    #[test]
    fn jumps_are_shown_at_once() {
        let t0 = Instant::now();
        let mut c = SmoothClock::default();
        c.update(10.0, true, Some("a"), t0);
        // A seek.
        c.update(42.0, true, Some("a"), t0 + ms(100));
        assert_eq!(c.at(t0 + ms(100)), 42.0);
        // Another track.
        c.update(0.2, true, Some("b"), t0 + ms(200));
        assert_eq!(c.at(t0 + ms(200)), 0.2);
        // A pause stops at once, and stays.
        c.update(0.25, false, Some("b"), t0 + ms(300));
        assert_eq!(c.at(t0 + ms(900)), 0.25);
        // A resume starts where the music is.
        c.update(0.25, true, Some("b"), t0 + ms(1000));
        assert_eq!(c.at(t0 + ms(1500)), 0.75);
    }

    #[test]
    fn sampled_time_is_used_when_it_fits_this_clock() {
        let now = Instant::now();
        assert_eq!(sampled_instant(0.0, now), now);
        assert_eq!(sampled_instant(f64::NAN, now), now);
        // Far in the past or the future: another machine's clock.
        assert_eq!(sampled_instant(1.0, now), now);
        assert_eq!(sampled_instant(1e12, now), now);
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        let mono = ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9;
        let got = sampled_instant(mono - 0.25, now + ms(1));
        let age = Instant::now().duration_since(got).as_secs_f64();
        assert!((0.24..0.30).contains(&age), "{age}");
    }
}
