//! The spectrum and the stereo VU meters from NIRUAUVI's shared service.
//!
//! When `niruauvi` is installed, NIRUAMP reads its frames instead of asking
//! NPLAY for CAVA bars: the same capture serves the lock screen, the
//! screensaver and NIRUAUVI's own window, the bands come levelled (auto
//! sensitivity, a noise floor) on the service's even clock, and every frame
//! carries real left and right RMS and peak levels for the meters. Without
//! NIRUAUVI the NPLAY path stays as it was.
//!
//! A reader thread blocks on the socket and wakes the window per frame; in
//! silence the service sends nothing, so nothing wakes.

use crate::shell::Wake;
use niruauvi_core::{Client, Hello};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// The newest frame, reduced to what NIRUAMP draws.
#[derive(Clone, Debug, Default)]
pub struct Latest {
    pub seq: u64,
    /// Display heights 0..1 (the louder of left and right per band).
    pub bars: Vec<f32>,
    pub rms: [f32; 2],
    pub peak: [f32; 2],
    pub silent: bool,
}

pub struct Feed {
    latest: Arc<Mutex<Latest>>,
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    fd: RawFd,
    thread: Option<JoinHandle<()>>,
    pub fps: u32,
}

/// NIRUAUVI can be used: the service runs or its program is installed.
pub fn available() -> bool {
    niruauvi_core::client::available()
}

impl Feed {
    pub fn start(bars: u16, fps: u32, wake: Wake) -> Option<Feed> {
        let hello = Hello {
            bands: bars,
            fps: fps.clamp(1, 120) as u8,
            stereo: true,
            ..Hello::default()
        };
        let mut client = Client::connect(&hello).ok()?;
        let fd = client.fd();
        let latest = Arc::new(Mutex::new(Latest::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicBool::new(false));
        let (l, st, en) = (latest.clone(), stop.clone(), ended.clone());
        let thread = std::thread::Builder::new()
            .name("niruamp-auvi".into())
            .spawn(move || {
                while !st.load(Ordering::Relaxed) {
                    match client.wait(Duration::from_secs(3600)) {
                        Ok(Some(f)) => {
                            if let Ok(mut g) = l.lock() {
                                g.seq += 1;
                                g.silent = f.silent;
                                let left = f.channel(0);
                                let right = if f.channels > 1 { f.channel(1) } else { left };
                                g.bars.clear();
                                g.bars
                                    .extend(left.iter().zip(right).map(|(a, b)| a.max(*b)));
                                for c in 0..2 {
                                    let k = c.min(f.channels.saturating_sub(1));
                                    g.rms[c] = f.rms.get(k).copied().unwrap_or(0.0);
                                    g.peak[c] = f.peak.get(k).copied().unwrap_or(0.0);
                                }
                            }
                            wake();
                        }
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
                en.store(true, Ordering::Release);
                wake();
            })
            .ok()?;
        Some(Feed {
            latest,
            stop,
            ended,
            fd,
            thread: Some(thread),
            fps,
        })
    }

    /// The service went away (the caller falls back or retries).
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// The newest frame when it is newer than `seen`.
    pub fn take(&self, seen: u64) -> Option<Latest> {
        let g = self.latest.lock().ok()?;
        (g.seq != seen).then(|| g.clone())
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
