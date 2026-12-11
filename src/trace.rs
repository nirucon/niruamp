//! `NIRUAMP_TRACE=PATH`: one line per painted frame for timing measurements
//! (niruspot's tests/position-sync.sh and NIRUAMP's tests/vis-sync.sh):
//! CLOCK_MONOTONIC ns, the mean bar height, the shown position, NPLAY's
//! position at that moment, the status and every bar's height. Off unless
//! the variable is set.

use std::io::Write;
use std::sync::{Mutex, OnceLock};

static TRACE: OnceLock<Option<Mutex<std::io::LineWriter<std::fs::File>>>> = OnceLock::new();

fn sink() -> Option<&'static Mutex<std::io::LineWriter<std::fs::File>>> {
    TRACE
        .get_or_init(|| {
            let p = std::env::var_os("NIRUAMP_TRACE")?;
            let f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .ok()?;
            Some(Mutex::new(std::io::LineWriter::new(f)))
        })
        .as_ref()
}

pub fn enabled() -> bool {
    sink().is_some()
}

pub fn frame(bars: &[f32], shown: f64, target: f64, status: &str) {
    let mean_bar = if bars.is_empty() {
        0.0
    } else {
        bars.iter().sum::<f32>() / bars.len() as f32
    };
    let Some(m) = sink() else { return };
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a valid timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    let ns = ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64;
    let mut line = format!("{ns} {mean_bar:.5} {shown:.4} {target:.4} {status}");
    for b in bars {
        line.push_str(&format!(" {b:.4}"));
    }
    if let Ok(mut w) = m.lock() {
        let _ = writeln!(w, "{line}");
    }
}
