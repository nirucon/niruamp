//! The spectrum and the stereo VU meters from NIRUAUVI's shared service.
//!
//! When `niruauvi` is installed, NIRUAMP reads its frames instead of asking
//! NPLAY for CAVA bars: the same capture serves the lock screen, the
//! screensaver and NIRUAUVI's own window, the bands come levelled (auto
//! sensitivity, a noise floor) on the service's even clock, and every frame
//! carries real left and right RMS and peak levels for the meters. Without
//! NIRUAUVI the NPLAY path stays as it was.
//!
//! A reader thread blocks on the socket and keeps every frame on its capture
//! time (NIRUAUVI's `History`); the window paints on an even clock, one
//! presentation delay behind the newest sound, and moves the bars through
//! NIRUAUVI's `Glide`: the motion of the lock screen. The reader wakes the
//! window only when sound starts after a pause; in silence the service sends
//! nothing, so nothing wakes.

use crate::shell::Wake;
use niruauvi_core::glide::History;
use niruauvi_core::{Client, Hello};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A frame that follows the previous one within this time continues the
/// running picture (the window paints on its own clock); after a longer gap
/// (silence, a new connection) it wakes the window to start that clock.
const CONTINUOUS: Duration = Duration::from_millis(120);

/// The frames on the audio's time line: per frame the bar heights (the
/// louder of left and right per band), then the left and right RMS.
#[derive(Default)]
pub struct Shared {
    pub history: History,
    /// Peak levels of the newest frame (the VU meters' peak lamps).
    pub peak: [f32; 2],
    pub silent: bool,
    last_arrival: Option<Instant>,
}

pub struct Feed {
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    fd: RawFd,
    thread: Option<JoinHandle<()>>,
    pub fps: u32,
    pub bands: usize,
}

/// NIRUAUVI can be used: the service runs or its program is installed.
pub fn available() -> bool {
    niruauvi_core::client::available()
}

fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a valid timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

impl Feed {
    /// Connect with `bars` bands at `fps` frames a second. The reader keeps
    /// every frame on its capture time; the window samples that history on
    /// its own even clock (see `app.rs`, `advance_visualization`).
    pub fn start(bars: u16, fps: u32, wake: Wake) -> Option<Feed> {
        let hello = Hello {
            bands: bars,
            fps: fps.clamp(1, 120) as u8,
            stereo: true,
            ..Hello::default()
        };
        let mut client = Client::connect(&hello).ok()?;
        let fd = client.fd();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicBool::new(false));
        let (sh, st, en) = (shared.clone(), stop.clone(), ended.clone());
        let n = bars as usize;
        let thread = std::thread::Builder::new()
            .name("niruamp-auvi".into())
            .spawn(move || {
                let mut heights: Vec<f32> = Vec::with_capacity(n + 2);
                'read: while !st.load(Ordering::Relaxed) {
                    let mut p = libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: one valid pollfd (the socket this thread owns).
                    if unsafe { libc::poll(&mut p, 1, -1) } < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                        {
                            continue;
                        }
                        break;
                    }
                    // Every queued frame, oldest first, each on its own time.
                    let mut gap = false;
                    loop {
                        let f = match client.try_next() {
                            Ok(Some(f)) => f,
                            Ok(None) => break,
                            Err(_) => break 'read,
                        };
                        let now = Instant::now();
                        let captured = if f.silent { 0 } else { f.captured_ns };
                        // How long after its newest sample the frame came.
                        let lag = (captured > 0)
                            .then(|| monotonic_ns().saturating_sub(captured))
                            .filter(|ns| *ns < 200_000_000)
                            .map(Duration::from_nanos);
                        heights.clear();
                        if f.silent {
                            heights.resize(n + 2, 0.0);
                        } else {
                            let left = f.channel(0);
                            let right = if f.channels > 1 { f.channel(1) } else { left };
                            heights.extend(left.iter().zip(right).map(|(a, b)| a.max(*b)));
                            heights.resize(n, 0.0);
                            for c in 0..2 {
                                let k = c.min(f.channels.saturating_sub(1));
                                heights.push(f.rms.get(k).copied().unwrap_or(0.0));
                            }
                        }
                        if let Ok(mut g) = sh.lock() {
                            g.history.push(now, captured, lag, &heights);
                            g.silent = f.silent;
                            for (c, p) in g.peak.iter_mut().enumerate() {
                                let k = c.min(f.channels.saturating_sub(1));
                                *p = if f.silent {
                                    0.0
                                } else {
                                    f.peak.get(k).copied().unwrap_or(0.0)
                                };
                            }
                            gap |= g
                                .last_arrival
                                .is_none_or(|t| now.duration_since(t) > CONTINUOUS);
                            g.last_arrival = Some(now);
                        }
                    }
                    if gap {
                        wake();
                    }
                }
                en.store(true, Ordering::Release);
                wake();
            })
            .ok()?;
        Some(Feed {
            shared,
            stop,
            ended,
            fd,
            thread: Some(thread),
            fps,
            bands: n,
        })
    }

    /// The service went away (the caller falls back or retries).
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// The bars and RMS levels at audio time `t` into `out` (`bands + 2`
    /// values), the newest frame's place and lag, and its peak levels.
    /// False before the first frame.
    pub fn sample(
        &self,
        t: Instant,
        out: &mut Vec<f32>,
    ) -> Option<(Option<(Instant, Option<Duration>)>, [f32; 2])> {
        let g = self.shared.lock().ok()?;
        if !g.history.at(t, out) {
            return None;
        }
        Some((g.history.newest(), g.peak))
    }

    /// A frame arrived within the last `CONTINUOUS`: the sound goes on.
    pub fn flowing(&self, now: Instant) -> bool {
        self.shared.lock().ok().is_some_and(|g| {
            g.last_arrival
                .is_some_and(|t| now.duration_since(t) <= CONTINUOUS)
        })
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wakes the reader's poll; the reader owns and closes the socket.
        // SAFETY: shutdown on a descriptor the reader still holds open.
        unsafe { libc::shutdown(self.fd, libc::SHUT_RDWR) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// An RMS level (0..1 of full scale) on the deck's VU scale, where 0.8 is
/// 0 VU and 36 dB span the arc. 0 VU sits at -14 dBFS RMS, the level of
/// typical mastered music, so loud passages swing into the red as on a
/// cassette deck.
pub fn vu_position(rms: f32) -> f32 {
    if rms <= 1e-6 {
        return 0.0;
    }
    let dbfs = 20.0 * rms.log10();
    (0.8 + (dbfs + 14.0) / 36.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_vu_is_minus_fourteen_dbfs() {
        let rms = 10f32.powf(-14.0 / 20.0);
        assert!((vu_position(rms) - 0.8).abs() < 1e-4);
        assert_eq!(vu_position(0.0), 0.0);
        assert_eq!(vu_position(1.0), 1.0);
        assert!(vu_position(10f32.powf(-50.0 / 20.0)) == 0.0);
    }
}
