//! The equalizer: a PipeWire filter-chain that NPLAY's streams pass through.
//!
//! NPLAY has no EQ of its own, so NIRUAMP equalizes at the PipeWire layer.
//! While the EQ is on and not flat, a small helper (`niruamp eq-host`, see
//! [`host`]) runs a filter-chain sink named `niruamp_eq` whose output follows
//! the default sink, and points NPLAY's playback streams (mpv and NIRUSPOT)
//! at it through WirePlumber's `default` metadata. A flat or disabled EQ
//! loads nothing and routes nothing: the audio path is untouched.
//!
//! This module holds the pure parts (settings, presets, the filter
//! configuration, the response curve, stream matching) and the client the
//! window uses to talk to the helper.
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub mod host;

/// Centre frequencies of the ten bands, in Hz.
pub const BANDS: [f32; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
/// Short labels under the sliders.
pub const BAND_LABELS: [&str; 10] = [
    "31", "62", "125", "250", "500", "1K", "2K", "4K", "8K", "16K",
];
/// Q of every peaking band (about one octave wide).
pub const Q: f32 = 1.4;
pub const BAND_MIN: f32 = -12.0;
pub const BAND_MAX: f32 = 12.0;
pub const PREAMP_MIN: f32 = -12.0;
pub const PREAMP_MAX: f32 = 6.0;
/// Gains closer to 0 dB than this count as flat.
pub const FLAT_EPSILON: f32 = 0.05;

/// The PipeWire node name of the EQ sink and its output stream.
pub const SINK_NAME: &str = "niruamp_eq";
pub const OUTPUT_NAME: &str = "niruamp_eq.output";
pub const DESCRIPTION: &str = "NIRUAMP EQ";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqSettings {
    /// The on/off switch. Off keeps the gains but bypasses everything.
    pub enabled: bool,
    /// Broadband gain before the bands, in dB (-12 to +6).
    pub preamp: f32,
    /// Band gains in dB (-12 to +12), lowest band first.
    pub bands: [f32; 10],
    /// The preset last chosen, or "custom" after a manual change.
    pub preset: String,
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            preamp: 0.0,
            bands: [0.0; 10],
            preset: "flat".into(),
        }
    }
}

impl EqSettings {
    /// Clamps every value into range and replaces NaN with 0 dB.
    pub fn sanitize(&mut self) {
        let fix = |v: f32, lo: f32, hi: f32| {
            if v.is_finite() {
                (v.clamp(lo, hi) * 10.0).round() / 10.0
            } else {
                0.0
            }
        };
        self.preamp = fix(self.preamp, PREAMP_MIN, PREAMP_MAX);
        for b in &mut self.bands {
            *b = fix(*b, BAND_MIN, BAND_MAX);
        }
        if self.preset.trim().is_empty() || self.preset.len() > 40 {
            self.preset = "custom".into();
        }
    }

    /// Every gain is 0 dB.
    pub fn is_flat(&self) -> bool {
        self.preamp.abs() < FLAT_EPSILON && self.bands.iter().all(|b| b.abs() < FLAT_EPSILON)
    }

    /// The filter should run: switched on and not flat.
    pub fn active(&self) -> bool {
        self.enabled && !self.is_flat()
    }

    /// Takes a preset's gains (the switch is left alone).
    pub fn apply_preset(&mut self, preset: &Preset) {
        self.preamp = preset.preamp;
        self.bands = preset.bands;
        self.preset = preset.key.into();
    }

    /// Back to 0 dB everywhere.
    pub fn reset(&mut self) {
        self.apply_preset(&PRESETS[0]);
    }

    /// The preamp that keeps the loudest point of the curve at 0 dB, so a
    /// boost cannot clip (rounded down to 0.5 dB, never above 0).
    pub fn auto_preamp(&self) -> f32 {
        let peak = (0..=200)
            .map(|i| {
                let f = 20.0 * (1000.0_f32).powf(i as f32 / 200.0);
                bands_response_db(&self.bands, f, 48000.0)
            })
            .fold(0.0_f32, f32::max);
        let pre = -(peak * 2.0).ceil() / 2.0;
        pre.clamp(PREAMP_MIN, 0.0)
    }

    /// The key of the preset these gains equal, if any.
    pub fn matching_preset(&self) -> Option<&'static str> {
        PRESETS.iter().find_map(|p| {
            let same = (p.preamp - self.preamp).abs() < FLAT_EPSILON
                && p.bands
                    .iter()
                    .zip(self.bands.iter())
                    .all(|(a, b)| (a - b).abs() < FLAT_EPSILON);
            same.then_some(p.key)
        })
    }
}

pub struct Preset {
    pub key: &'static str,
    pub label: &'static str,
    pub preamp: f32,
    pub bands: [f32; 10],
}

pub const PRESETS: [Preset; 8] = [
    Preset {
        key: "flat",
        label: "Flat",
        preamp: 0.0,
        bands: [0.0; 10],
    },
    Preset {
        key: "bass",
        label: "Bass boost",
        preamp: -8.0,
        bands: [6.0, 6.0, 5.0, 3.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    Preset {
        key: "treble",
        label: "Treble boost",
        preamp: -7.0,
        bands: [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 3.0, 5.0, 6.0, 6.0],
    },
    Preset {
        key: "vocal",
        label: "Vocal",
        preamp: -5.0,
        bands: [-3.0, -3.0, -2.0, 0.0, 2.0, 4.0, 4.0, 2.0, 0.0, -2.0],
    },
    Preset {
        key: "loudness",
        label: "Loudness",
        preamp: -7.0,
        bands: [6.0, 5.0, 3.0, 0.0, -1.0, -2.0, 0.0, 2.0, 4.0, 5.0],
    },
    Preset {
        key: "rock",
        label: "Rock",
        preamp: -5.0,
        bands: [5.0, 4.0, 2.0, -1.0, -2.0, -1.0, 2.0, 3.0, 4.0, 4.0],
    },
    Preset {
        key: "electronic",
        label: "Electronic",
        preamp: -5.0,
        bands: [5.0, 4.0, 1.0, 0.0, -2.0, 1.0, 0.0, 1.0, 4.0, 5.0],
    },
    Preset {
        key: "classical",
        label: "Classical",
        preamp: -3.0,
        bands: [3.0, 2.0, 1.0, 0.0, 0.0, 0.0, -1.0, -1.0, 1.0, 2.0],
    },
];

pub fn preset_label(key: &str) -> &'static str {
    PRESETS
        .iter()
        .find(|p| p.key == key)
        .map(|p| p.label)
        .unwrap_or("Custom")
}

/// dB to the linear factor of PipeWire's `linear` builtin (`Mult`).
pub fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// The magnitude in dB of one peaking biquad (RBJ cookbook, the formula
/// PipeWire's `bq_peaking` uses) at frequency `f`.
pub fn peaking_db(f0: f32, q: f32, gain_db: f32, f: f32, rate: f32) -> f32 {
    if gain_db.abs() < 1e-4 {
        return 0.0;
    }
    let a = 10.0_f64.powf(gain_db as f64 / 40.0);
    let w0 = 2.0 * std::f64::consts::PI * f0 as f64 / rate as f64;
    let alpha = w0.sin() / (2.0 * q as f64);
    let cw = w0.cos();
    let (b0, b1, b2) = (1.0 + alpha * a, -2.0 * cw, 1.0 - alpha * a);
    let (a0, a1, a2) = (1.0 + alpha / a, -2.0 * cw, 1.0 - alpha / a);
    let w = 2.0 * std::f64::consts::PI * f as f64 / rate as f64;
    // |H(e^jw)|^2 for a biquad.
    let mag2 = |c0: f64, c1: f64, c2: f64| {
        let re = c0 + c1 * w.cos() + c2 * (2.0 * w).cos();
        let im = -(c1 * w.sin() + c2 * (2.0 * w).sin());
        re * re + im * im
    };
    let h = mag2(b0, b1, b2) / mag2(a0, a1, a2);
    (10.0 * h.log10()) as f32
}

/// The bands' combined response in dB at `f` (without the preamp).
pub fn bands_response_db(bands: &[f32; 10], f: f32, rate: f32) -> f32 {
    BANDS
        .iter()
        .zip(bands.iter())
        .map(|(&f0, &g)| peaking_db(f0, Q, g, f, rate))
        .sum()
}

/// The whole chain's response in dB at `f`, preamp included.
pub fn response_db(eq: &EqSettings, f: f32) -> f32 {
    eq.preamp + bands_response_db(&eq.bands, f, 48000.0)
}

fn fmt_f(v: f32) -> String {
    format!("{v:.6}")
}

/// The `pipewire -c` configuration of the filter-chain process: a preamp
/// (`linear`) and ten `bq_peaking` biquads, duplicated per channel by
/// filter-chain. The capture side is a virtual sink; the playback side has
/// no target, so WirePlumber links it to the default sink and moves it when
/// the default changes.
pub fn filter_config(eq: &EqSettings) -> String {
    let mut nodes = format!(
        "                    {{ type = builtin name = pre label = linear control = {{ \"Mult\" = {} \"Add\" = 0.0 }} }}\n",
        fmt_f(db_to_gain(eq.preamp))
    );
    let mut links = String::new();
    let mut prev = "pre".to_string();
    for (i, (&f, &g)) in BANDS.iter().zip(eq.bands.iter()).enumerate() {
        nodes.push_str(&format!(
            "                    {{ type = builtin name = b{i} label = bq_peaking control = {{ \"Freq\" = {} \"Q\" = {} \"Gain\" = {} }} }}\n",
            fmt_f(f),
            fmt_f(Q),
            fmt_f(g)
        ));
        links.push_str(&format!(
            "                    {{ output = \"{prev}:Out\" input = \"b{i}:In\" }}\n"
        ));
        prev = format!("b{i}");
    }
    format!(
        r#"# Written by NIRUAMP's eq-host; regenerated on every start.
context.properties = {{
    log.level = 0
}}
context.spa-libs = {{
    audio.convert.* = audioconvert/libspa-audioconvert
    support.*       = support/libspa-support
}}
context.modules = [
    {{ name = libpipewire-module-rt args = {{ }} flags = [ ifexists nofail ] }}
    {{ name = libpipewire-module-protocol-native }}
    {{ name = libpipewire-module-client-node }}
    {{ name = libpipewire-module-adapter }}
    {{ name = libpipewire-module-filter-chain
        args = {{
            node.description = "{DESCRIPTION}"
            media.name       = "{DESCRIPTION}"
            filter.graph = {{
                nodes = [
{nodes}                ]
                links = [
{links}                ]
            }}
            audio.channels = 2
            audio.position = [ FL FR ]
            capture.props = {{
                node.name        = "{SINK_NAME}"
                media.class      = Audio/Sink
                priority.session = 1
                priority.driver  = 1
                niruamp.eq       = true
            }}
            playback.props = {{
                node.name    = "{OUTPUT_NAME}"
                node.passive = true
                niruamp.eq   = true
            }}
        }}
    }}
]
"#
    )
}

/// The `Props` pod for `pw-cli set-param NODE Props POD`: every control,
/// so one call brings the running filter to `eq`.
pub fn params_pod(eq: &EqSettings) -> String {
    let mut s = format!(
        "{{ params = [ \"pre:Mult\" {}",
        fmt_f(db_to_gain(eq.preamp))
    );
    for (i, g) in eq.bands.iter().enumerate() {
        s.push_str(&format!(" \"b{i}:Gain\" {}", fmt_f(*g)));
    }
    s.push_str(" ] }");
    s
}

// ------------------------------------------------------------ stream matching

/// Binaries NPLAY plays through.
pub const PLAYER_BINARIES: [&str; 3] = ["mpv", "niruspot", "librespot"];

/// A process's name and parent from `/proc/PID/stat` (the name may contain
/// spaces and parentheses, so it ends at the last `)`).
pub fn parse_stat(stat: &str) -> Option<(String, u32)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?.to_string();
    let mut rest = stat.get(close + 1..)?.split_whitespace();
    let _state = rest.next()?;
    let ppid = rest.next()?.parse().ok()?;
    Some((comm, ppid))
}

/// The names of `pid`'s ancestors, nearest first (not `pid` itself).
pub fn ancestors(pid: u32) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = pid;
    for _ in 0..8 {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{cur}/stat")) else {
            break;
        };
        let Some((_, ppid)) = parse_stat(&stat) else {
            break;
        };
        if ppid <= 1 {
            break;
        }
        let Ok(pstat) = std::fs::read_to_string(format!("/proc/{ppid}/stat")) else {
            break;
        };
        let Some((pcomm, _)) = parse_stat(&pstat) else {
            break;
        };
        out.push(pcomm);
        cur = ppid;
    }
    out
}

fn prop_str<'a>(props: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    props.get(key).and_then(|v| v.as_str())
}

fn prop_u32(props: &serde_json::Value, key: &str) -> Option<u32> {
    let v = props.get(key)?;
    v.as_u64()
        .map(|n| n as u32)
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// The process behind a stream: the node's own `application.process.id`
/// (pulse clients), else its client's (native clients such as mpv), else
/// the client's socket credentials.
pub fn stream_pid(node: &serde_json::Value, client: Option<&serde_json::Value>) -> Option<u32> {
    prop_u32(node, "application.process.id")
        .or_else(|| client.and_then(|c| prop_u32(c, "application.process.id")))
        .or_else(|| client.and_then(|c| prop_u32(c, "pipewire.sec.pid")))
}

/// The property NPLAY 2.2.1+ puts on its players' streams.
pub const STREAM_TAG: &str = "nplay.stream";

/// `nplay.stream = true`: PipeWire's native API gives a JSON bool, Pulse
/// clients (through pipewire-pulse) may give the string "true".
fn has_tag(props: &serde_json::Value) -> bool {
    match props.get(STREAM_TAG) {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s == "true" || s == "1",
        _ => false,
    }
}

/// Is this node one of NPLAY's playback streams? `node` and `client` are
/// the `info.props` objects from `pw-dump`; `ancestry` gives the process
/// names above a pid. NPLAY 2.2.1+ tags its streams `nplay.stream = true`
/// (checked first); older NPLAY is recognised by the stream name ("NPLAY",
/// "NPLAY · Spotify") or by `nplay` among the player's ancestors. Other
/// applications, including a standalone mpv, are left alone.
pub fn is_nplay_stream(
    node: &serde_json::Value,
    client: Option<&serde_json::Value>,
    ancestry: impl Fn(u32) -> Vec<String>,
) -> bool {
    if prop_str(node, "media.class") != Some("Stream/Output/Audio") {
        return false;
    }
    if node.get("niruamp.eq").is_some()
        || prop_str(node, "node.name").is_some_and(|n| n.starts_with(SINK_NAME))
    {
        return false;
    }
    // NPLAY 2.2.1+ tags every stream it starts (mpv, NIRUSPOT, librespot).
    if has_tag(node) || client.is_some_and(has_tag) {
        return true;
    }
    let app = prop_str(node, "application.name")
        .or_else(|| client.and_then(|c| prop_str(c, "application.name")))
        .unwrap_or("");
    if app.starts_with("NPLAY") {
        return true;
    }
    // Older NPLAY: mpv or the Spotify engine with `nplay` among its ancestors.
    let binary = prop_str(node, "application.process.binary")
        .or_else(|| client.and_then(|c| prop_str(c, "application.process.binary")))
        .unwrap_or("");
    if !PLAYER_BINARIES.contains(&binary) {
        return false;
    }
    let Some(pid) = stream_pid(node, client) else {
        return false;
    };
    ancestry(pid).iter().any(|name| name == "nplay")
}

/// One `pw-metadata` listing line, `update: id:52 key:'target.object'
/// value:'44' type:'Spa:Id'`, as (value, type) when it is `id`'s `key`.
pub fn parse_metadata_line(line: &str, id: u32, key: &str) -> Option<(String, String)> {
    let rest = line.trim().strip_prefix("update: ")?;
    let rest = rest.strip_prefix(&format!("id:{id} key:'{key}' value:'"))?;
    let (value, rest) = rest.rsplit_once("' type:'")?;
    let kind = rest.strip_suffix('\'')?;
    Some((value.to_string(), kind.to_string()))
}

// ------------------------------------------------------------------- client

pub fn runtime_dir() -> PathBuf {
    crate::config::runtime_home().join("niruamp")
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join("eq.sock")
}

pub fn lock_path() -> PathBuf {
    runtime_dir().join("eq.lock")
}

pub fn log_path() -> PathBuf {
    crate::config::state_dir().join("eq-host.log")
}

/// What the window shows about the helper.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum EqStatus {
    /// Nothing loaded (flat or off).
    #[default]
    Bypassed,
    Starting,
    /// The filter runs; `streams` NPLAY streams pass through it.
    Active {
        streams: usize,
    },
    /// The platform cannot run the EQ, or the helper failed.
    Unavailable(String),
}

/// The helper's reply line.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HostReply {
    pub ok: bool,
    pub active: bool,
    pub streams: usize,
    pub error: String,
}

impl HostReply {
    pub fn status(&self) -> EqStatus {
        if !self.ok {
            EqStatus::Unavailable(self.error.clone())
        } else if self.active {
            EqStatus::Active {
                streams: self.streams,
            }
        } else {
            EqStatus::Bypassed
        }
    }
}

/// Talks to the helper from a background thread: the window never waits
/// for PipeWire. Sends coalesce, so a dragged slider costs one update per
/// round trip.
pub struct EqClient {
    tx: Sender<EqSettings>,
    status: Arc<Mutex<EqStatus>>,
}

impl EqClient {
    pub fn new(wake: crate::shell::Wake) -> Self {
        let (tx, rx) = mpsc::channel::<EqSettings>();
        let status = Arc::new(Mutex::new(EqStatus::Bypassed));
        let shared = status.clone();
        std::thread::Builder::new()
            .name("niruamp-eq".into())
            .stack_size(256 * 1024)
            .spawn(move || client_worker(rx, shared, wake))
            .ok();
        Self { tx, status }
    }

    /// Brings the helper to `eq`: starts it when the EQ becomes active,
    /// updates it live, stops it when flat or off.
    pub fn apply(&self, eq: &EqSettings) {
        let _ = self.tx.send(eq.clone());
    }

    pub fn status(&self) -> EqStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

fn client_worker(rx: Receiver<EqSettings>, status: Arc<Mutex<EqStatus>>, wake: crate::shell::Wake) {
    let set = |s: EqStatus| {
        if let Ok(mut cur) = status.lock() {
            if *cur != s {
                *cur = s;
                wake();
            }
        }
    };
    while let Ok(mut eq) = rx.recv() {
        // Only the newest settings matter.
        while let Ok(newer) = rx.try_recv() {
            eq = newer;
        }
        match apply_blocking(&eq, || set(EqStatus::Starting)) {
            Ok(r) => set(r.status()),
            Err(e) => set(EqStatus::Unavailable(e)),
        }
    }
}

/// Brings the helper to `eq` and waits for its answer. Flat or off: a
/// running helper restores the streams and exits (it answers after the
/// streams are back); with none running nothing happens and nothing starts.
/// Active: the running helper updates its gains live, or a new one starts
/// (`starting` is called first).
pub fn apply_blocking(eq: &EqSettings, starting: impl Fn()) -> Result<HostReply, String> {
    if !eq.active() {
        if socket_path().exists() {
            let _ = send(eq, Duration::from_secs(5));
        }
        return Ok(HostReply {
            ok: true,
            ..HostReply::default()
        });
    }
    if let Ok(r) = send(eq, Duration::from_secs(3)) {
        return Ok(r);
    }
    preflight()?;
    starting();
    spawn_host()?;
    connect_retry(eq)
}

/// `niruamp eq-apply`: applies the EQ saved in config.toml and prints the
/// helper's answer (for scripts and tests).
pub fn apply_cli() -> i32 {
    let mut eq = crate::config::Preferences::load().eq;
    eq.sanitize();
    match apply_blocking(&eq, || eprintln!("niruamp: starting eq-host")) {
        Ok(r) => {
            println!("{}", serde_json::to_string(&r).unwrap_or_default());
            if r.ok {
                0
            } else {
                1
            }
        }
        Err(e) => {
            eprintln!("niruamp: equalizer unavailable: {e}");
            1
        }
    }
}

/// One request: the settings as a JSON line, the reply as a JSON line.
pub fn send(eq: &EqSettings, timeout: Duration) -> Result<HostReply, String> {
    let mut stream = UnixStream::connect(socket_path()).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    let mut line = serde_json::to_string(eq).map_err(|e| e.to_string())?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(stream)
        .read_line(&mut reply)
        .map_err(|e| e.to_string())?;
    serde_json::from_str(reply.trim()).map_err(|e| format!("bad reply from eq-host: {e}"))
}

fn connect_retry(eq: &EqSettings) -> Result<HostReply, String> {
    // The helper answers once its filter is up (or failed), at most ~6 s.
    let started = Instant::now();
    let deadline = started + Duration::from_secs(5);
    let mut respawned = false;
    loop {
        match send(eq, Duration::from_secs(10)) {
            Ok(r) => return Ok(r),
            // An old helper was still shutting down when this one started
            // (and found the lock taken): start again once.
            Err(_) if !respawned && started.elapsed() > Duration::from_millis(1500) => {
                respawned = true;
                spawn_host()?;
            }
            Err(e) if Instant::now() >= deadline => {
                let log = std::fs::read_to_string(log_path()).unwrap_or_default();
                let last = log.lines().last().unwrap_or("").to_string();
                return Err(if last.is_empty() {
                    format!("eq-host did not start: {e}")
                } else {
                    last
                });
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Finds a program in PATH.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// The tools the helper needs. The filter-chain module and WirePlumber are
/// checked by the helper itself, which reports what is missing.
pub fn preflight() -> Result<(), String> {
    let missing: Vec<&str> = ["pipewire", "pw-dump", "pw-cli", "pw-metadata"]
        .into_iter()
        .filter(|t| which(t).is_none())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "PipeWire tools missing: {} (the EQ needs PipeWire with WirePlumber)",
            missing.join(", ")
        ))
    }
}

/// Starts `niruamp eq-host` detached (its own session, stdout/stderr to the
/// log). It outlives the window; a thread reaps it if the window outlives it.
fn spawn_host() -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let log = log_path();
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let out = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log)
        .map_err(|e| format!("cannot write {}: {e}", log.display()))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("eq-host")
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(err);
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start eq-host: {e}"))?;
    std::thread::Builder::new()
        .name("niruamp-eq-reap".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let _ = child.wait();
        })
        .ok();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_is_off_and_flat() {
        let eq = EqSettings::default();
        assert!(!eq.enabled);
        assert!(eq.is_flat());
        assert!(!eq.active());
    }

    #[test]
    fn flat_and_off_never_activate() {
        let mut eq = EqSettings {
            enabled: true,
            ..EqSettings::default()
        };
        assert!(!eq.active(), "flat but on: nothing loads");
        eq.bands[5] = 0.04;
        assert!(!eq.active(), "below the epsilon still counts as flat");
        eq.bands[5] = 3.0;
        assert!(eq.active());
        eq.enabled = false;
        assert!(!eq.active(), "off bypasses any gains");
        eq.enabled = true;
        eq.reset();
        assert!(eq.is_flat() && eq.preset == "flat");
        eq.preamp = -1.0;
        assert!(eq.active(), "a preamp alone is an EQ");
    }

    #[test]
    fn sanitize_clamps_and_rounds() {
        let mut eq = EqSettings {
            enabled: true,
            preamp: 40.0,
            bands: [f32::NAN, -30.0, 30.0, 1.04, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            preset: String::new(),
        };
        eq.sanitize();
        assert_eq!(eq.preamp, PREAMP_MAX);
        assert_eq!(eq.bands[0], 0.0);
        assert_eq!(eq.bands[1], BAND_MIN);
        assert_eq!(eq.bands[2], BAND_MAX);
        assert_eq!(eq.bands[3], 1.0);
        assert_eq!(eq.preset, "custom");
    }

    #[test]
    fn presets_are_in_range_and_recognised() {
        assert_eq!(PRESETS[0].key, "flat");
        for p in &PRESETS {
            assert!((PREAMP_MIN..=PREAMP_MAX).contains(&p.preamp), "{}", p.key);
            assert!(p.bands.iter().all(|b| (BAND_MIN..=BAND_MAX).contains(b)));
            let mut eq = EqSettings::default();
            eq.apply_preset(p);
            assert_eq!(eq.matching_preset(), Some(p.key));
            assert_eq!(preset_label(p.key), p.label);
            // Boosting presets bring a preamp that keeps them from clipping
            // much: at most 1 dB over full scale anywhere.
            let peak = (0..200)
                .map(|i| response_db(&eq, 20.0 * 1000f32.powf(i as f32 / 200.0)))
                .fold(f32::MIN, f32::max);
            assert!(peak <= 1.0, "{} peaks at {peak:.1} dB", p.key);
        }
        assert_eq!(preset_label("nope"), "Custom");
    }

    #[test]
    fn band_math_matches_the_biquads() {
        // A peaking band gives its full gain at its centre frequency and
        // next to nothing two octaves away.
        assert!((peaking_db(1000.0, Q, 12.0, 1000.0, 48000.0) - 12.0).abs() < 0.01);
        assert!((peaking_db(125.0, Q, -12.0, 125.0, 48000.0) + 12.0).abs() < 0.01);
        assert!(peaking_db(1000.0, Q, 12.0, 4000.0, 48000.0).abs() < 1.0);
        assert_eq!(peaking_db(1000.0, Q, 0.0, 300.0, 48000.0), 0.0);
        let mut eq = EqSettings::default();
        eq.bands[5] = 12.0;
        eq.preamp = -3.0;
        assert!((response_db(&eq, 1000.0) - 9.0).abs() < 0.05);
        assert!((db_to_gain(-6.0) - 0.501).abs() < 0.001);
        assert!((db_to_gain(0.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn auto_preamp_cancels_the_peak() {
        let mut eq = EqSettings::default();
        assert_eq!(eq.auto_preamp(), 0.0);
        eq.bands[5] = 6.0;
        assert_eq!(eq.auto_preamp(), -6.0);
        eq.bands = [-6.0; 10];
        assert_eq!(eq.auto_preamp(), 0.0, "a cut never needs a boost");
        eq.bands = [12.0; 10];
        assert_eq!(eq.auto_preamp(), PREAMP_MIN);
    }

    #[test]
    fn filter_config_has_every_band_and_the_sink() {
        let mut eq = EqSettings::default();
        eq.bands[5] = 12.0;
        eq.bands[2] = -12.0;
        eq.preamp = -6.0;
        let conf = filter_config(&eq);
        assert!(conf.contains("libpipewire-module-filter-chain"));
        assert!(conf.contains("node.name        = \"niruamp_eq\""));
        assert!(conf.contains("media.class      = Audio/Sink"));
        assert!(conf.contains("node.name    = \"niruamp_eq.output\""));
        assert!(conf.contains("node.passive = true"));
        // No target: the output follows the default sink.
        assert!(!conf.contains("target.object"));
        assert_eq!(conf.matches("label = bq_peaking").count(), 10);
        assert!(conf.contains("name = b5 label = bq_peaking control = { \"Freq\" = 1000.000000 \"Q\" = 1.400000 \"Gain\" = 12.000000 }"));
        assert!(conf.contains("\"Gain\" = -12.000000"));
        assert!(conf.contains("\"Mult\" = 0.501187"));
        // A chain: pre -> b0 -> ... -> b9.
        assert!(conf.contains("output = \"pre:Out\" input = \"b0:In\""));
        assert!(conf.contains("output = \"b8:Out\" input = \"b9:In\""));
        assert_eq!(conf.matches("output = ").count(), 10);
        // Balanced braces and brackets.
        assert_eq!(conf.matches('{').count(), conf.matches('}').count());
        assert_eq!(conf.matches('[').count(), conf.matches(']').count());
    }

    #[test]
    fn params_pod_sets_every_control() {
        let mut eq = EqSettings::default();
        eq.bands[9] = -2.5;
        let pod = params_pod(&eq);
        assert!(pod.starts_with("{ params = [ \"pre:Mult\" 1.000000"));
        assert!(pod.contains("\"b9:Gain\" -2.500000"));
        assert_eq!(pod.matches(":Gain\"").count(), 10);
        assert!(pod.ends_with(" ] }"));
    }

    #[test]
    fn parses_proc_stat() {
        assert_eq!(
            parse_stat("123 (mpv) S 77 123 123 0 -1"),
            Some(("mpv".into(), 77))
        );
        assert_eq!(
            parse_stat("9 (a (b) c) R 4 9 9"),
            Some(("a (b) c".into(), 4))
        );
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn matches_only_nplay_streams() {
        let tree = |pid: u32| -> Vec<String> {
            match pid {
                100 => vec!["nplay".into(), "systemd".into()],
                200 => vec!["fish".into(), "kitty".into()],
                _ => vec![],
            }
        };
        let mpv_node = json!({"media.class": "Stream/Output/Audio", "node.name": "mpv",
            "application.name": "mpv", "client.id": 5});
        let mpv_client = |pid: u32| {
            json!({"application.process.binary": "mpv", "application.process.id": pid,
            "pipewire.sec.pid": pid})
        };
        // mpv started by NPLAY: the pid is on the client (native API).
        assert!(is_nplay_stream(&mpv_node, Some(&mpv_client(100)), tree));
        // The same mpv started from a terminal is not NPLAY's.
        assert!(!is_nplay_stream(&mpv_node, Some(&mpv_client(200)), tree));
        // Without the client nothing identifies it.
        assert!(!is_nplay_stream(&mpv_node, None, tree));
        // NIRUSPOT through pipewire-pulse: props on the node, named NPLAY.
        let spot = json!({"media.class": "Stream/Output/Audio",
            "application.name": "NPLAY · Spotify", "application.process.binary": "niruspot",
            "application.process.id": 999});
        assert!(is_nplay_stream(&spot, None, tree));
        let spot_child = json!({"media.class": "Stream/Output/Audio",
            "application.name": "librespot", "application.process.binary": "librespot",
            "application.process.id": 100});
        assert!(is_nplay_stream(&spot_child, None, tree));
        // Another application under NPLAY's tree is not a player.
        let other = json!({"media.class": "Stream/Output/Audio",
            "application.name": "Firefox", "application.process.binary": "firefox",
            "application.process.id": 100});
        assert!(!is_nplay_stream(&other, None, tree));
        // Recording streams and our own filter output never match.
        let rec = json!({"media.class": "Stream/Input/Audio", "application.name": "NPLAY"});
        assert!(!is_nplay_stream(&rec, None, tree));
        let own = json!({"media.class": "Stream/Output/Audio", "node.name": "niruamp_eq.output",
            "application.name": "NPLAY"});
        assert!(!is_nplay_stream(&own, None, tree));
        // NPLAY 2.2.1+: the tag alone identifies the stream, whatever the
        // process tree (bool from the native API, string from Pulse).
        let tagged = json!({"media.class": "Stream/Output/Audio", "node.name": "NPLAY",
            "application.name": "NPLAY", "nplay.stream": true});
        assert!(is_nplay_stream(&tagged, None, |_| vec![]));
        let tagged_pulse = json!({"media.class": "Stream/Output/Audio",
            "application.name": "x", "application.process.binary": "x"});
        let pulse_client = json!({"nplay.stream": "true"});
        assert!(is_nplay_stream(
            &tagged_pulse,
            Some(&pulse_client),
            |_| vec![]
        ));
        let false_tag = json!({"media.class": "Stream/Output/Audio", "application.name": "mpv",
            "nplay.stream": false});
        assert!(!is_nplay_stream(&false_tag, None, |_| vec![]));
        // A tagged recording stream is still not a playback stream.
        let rec_tag = json!({"media.class": "Stream/Input/Audio", "nplay.stream": true});
        assert!(!is_nplay_stream(&rec_tag, None, |_| vec![]));
    }

    #[test]
    fn parses_metadata_listing() {
        let l = "update: id:52 key:'target.object' value:'44' type:'Spa:Id'";
        assert_eq!(
            parse_metadata_line(l, 52, "target.object"),
            Some(("44".into(), "Spa:Id".into()))
        );
        assert_eq!(parse_metadata_line(l, 5, "target.object"), None);
        assert_eq!(parse_metadata_line(l, 52, "target.node"), None);
        let l = "update: id:7 key:'target.object' value:'niruamp_eq' type:'Spa:String'";
        assert_eq!(
            parse_metadata_line(l, 7, "target.object"),
            Some(("niruamp_eq".into(), "Spa:String".into()))
        );
        assert_eq!(
            parse_metadata_line("Found \"default\" metadata 34", 7, "x"),
            None
        );
    }

    #[test]
    fn host_reply_maps_to_status() {
        let r: HostReply =
            serde_json::from_str(r#"{"ok":true,"active":true,"streams":2}"#).unwrap();
        assert_eq!(r.status(), EqStatus::Active { streams: 2 });
        let r: HostReply =
            serde_json::from_str(r#"{"ok":false,"error":"no WirePlumber"}"#).unwrap();
        assert_eq!(r.status(), EqStatus::Unavailable("no WirePlumber".into()));
        assert_eq!(
            HostReply {
                ok: true,
                ..Default::default()
            }
            .status(),
            EqStatus::Bypassed
        );
    }

    #[test]
    fn settings_round_trip_through_toml() {
        let mut eq = EqSettings {
            enabled: true,
            ..EqSettings::default()
        };
        eq.apply_preset(&PRESETS[1]);
        let text = toml::to_string_pretty(&eq).unwrap();
        let back: EqSettings = toml::from_str(&text).unwrap();
        assert_eq!(back, eq);
        let partial: EqSettings = toml::from_str("enabled = true\n").unwrap();
        assert!(partial.enabled && partial.is_flat());
    }
}
