//! NIRUAMP application state, protocol orchestration and top-level layout.
use crate::config::{Preferences, WindowState};
use crate::gui::{
    Align2, Color32, Context, Frame, Id, Key, LayerId, Order, Rect, RichText, Sense, Stroke,
    TextureHandle, Ui, Vec2,
};
use crate::model::*;
use crate::platform::{self, BackendHandle, DependencyError, InstanceGuard};
use crate::protocol::Incoming;
use crate::shell::Wake;
use crate::theme::{self, Palette, ResolvedTheme, ThemeEvent, ThemeWatcher};
use crate::tray::{TrayCommand, TrayHandle};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicU8;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) const APP_TITLE: &str = "NIRUAMP";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Playlist,
    Queue,
    Browse,
    Eq,
    Settings,
    About,
}

impl Tab {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Tab::Playlist => "playlist",
            Tab::Queue => "queue",
            Tab::Browse => "browse",
            Tab::Eq => "eq",
            Tab::Settings => "settings",
            Tab::About => "about",
        }
    }
    fn from_key(s: &str) -> Self {
        match s {
            "queue" => Tab::Queue,
            "browse" => Tab::Browse,
            "eq" => Tab::Eq,
            "settings" => Tab::Settings,
            "about" => Tab::About,
            _ => Tab::Playlist,
        }
    }
}

pub(crate) struct Toast {
    pub(crate) text: String,
    pub(crate) error: bool,
    pub(crate) created: Instant,
}

pub(crate) enum Modal {
    NewPlaylist {
        name: String,
    },
    SaveQueue {
        name: String,
    },
    RenamePlaylist {
        id: i64,
        name: String,
    },
    Navidrome {
        url: String,
        user: String,
        password: String,
    },
    AddRadio {
        name: String,
        url: String,
    },
    /// Local Spotify playback needs a one-time authorization (NPLAY 1.8.1+).
    SpotifyLocalAuth {
        message: String,
    },
}

pub(crate) struct BrowserState {
    pub(crate) input: String,
    pub(crate) source: String,
    pub(crate) section: String,
    pub(crate) groups: Vec<SearchGroup>,
    pub(crate) items: Vec<Track>,
    pub(crate) title: String,
    pub(crate) loading: bool,
    pub(crate) error: String,
    pub(crate) generation: u64,
    pub(crate) browse_generation: u64,
    pub(crate) selected: usize,
    pub(crate) focus_search: bool,
    pub(crate) search_due: Option<Instant>,
    pub(crate) last_query: String,
    pub(crate) history: Vec<(String, String, String)>,
}

impl Default for BrowserState {
    fn default() -> Self {
        Self {
            input: String::new(),
            source: "all".into(),
            section: "all".into(),
            groups: Vec::new(),
            items: Vec::new(),
            title: "Browse".into(),
            loading: false,
            error: String::new(),
            generation: 0,
            browse_generation: 0,
            selected: 0,
            focus_search: false,
            search_due: None,
            last_query: String::new(),
            history: Vec::new(),
        }
    }
}

#[derive(Default)]
pub(crate) struct SettingsState {
    pub(crate) loaded: bool,
    pub(crate) loading: bool,
    pub(crate) error: String,
    pub(crate) values: SettingsResponse,
    pub(crate) pending_toggle: Option<String>,
}

/// Bars requested from NPLAY (the 0.3 look).
pub(crate) const VIS_BARS: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisTransport {
    /// NPLAY 1.7.x: `visualization.start` + `visualization.data` polls.
    Poll,
    /// NPLAY 1.8.0+: `visualization.subscribe` pushes frames.
    Stream,
}

/// Which transport to use for the advertised capabilities.
pub(crate) fn vis_transport(caps: &Capabilities, stream_unsupported: bool) -> VisTransport {
    if caps.visualization && caps.visualization_stream && !stream_unsupported {
        VisTransport::Stream
    } else {
        VisTransport::Poll
    }
}

/// CAVA byte (0-255) to display height, log-shaped for visibility.
pub(crate) struct VisState {
    pub(crate) requested_start: bool,
    pub(crate) started: bool,
    pub(crate) inflight: bool,
    /// Actual CAVA samples, levelled for display (`spectrum::Leveler`).
    pub(crate) target: Vec<f32>,
    /// Drawn bars and peak caps (fast attack, gravity fall).
    pub(crate) displayed: crate::spectrum::Bars,
    pub(crate) leveler: crate::spectrum::Leveler,
    pub(crate) failed: String,
    pub(crate) retry_at: Option<Instant>,
    pub(crate) last_poll: Instant,
    pub(crate) last_step: Instant,
    pub(crate) stop_sent: bool,
    /// The spectrum is wanted right now (visible, enabled, playing/paused).
    pub(crate) active: bool,
    /// `displayed` has reached `target`; no easing frame is needed.
    pub(crate) settled: bool,
    pub(crate) transport: VisTransport,
    /// The server advertised the stream but rejected the method.
    pub(crate) stream_unsupported: bool,
    pub(crate) subscribed_fps: u32,
    pub(crate) last_frame: Instant,
    /// Frames from NIRUAUVI's service instead of NPLAY (when installed).
    pub(crate) auvi: Option<crate::auvi::Feed>,
    pub(crate) auvi_mode: bool,
    pub(crate) auvi_retry: Option<Instant>,
    /// Left and right VU needles (NIRUAUVI levels, VU ballistics).
    pub(crate) meters: [niruauvi_core::smooth::Meter; 2],
    /// NIRUAUVI's bars on the audio's time line: the glide (as the lock
    /// screen), the presentation delay, the even paint clock and a buffer.
    pub(crate) glide: niruauvi_core::glide::Glide,
    pub(crate) delay: niruauvi_core::glide::Delay,
    pub(crate) due: Option<Instant>,
    pub(crate) heights: Vec<f32>,
}

impl Default for VisState {
    fn default() -> Self {
        Self {
            requested_start: false,
            started: false,
            inflight: false,
            target: Vec::new(),
            displayed: crate::spectrum::Bars::default(),
            leveler: crate::spectrum::Leveler::default(),
            failed: String::new(),
            retry_at: None,
            last_poll: Instant::now() - Duration::from_secs(10),
            last_step: Instant::now(),
            stop_sent: true,
            active: false,
            settled: true,
            transport: VisTransport::Poll,
            stream_unsupported: false,
            subscribed_fps: 0,
            last_frame: Instant::now(),
            auvi: None,
            auvi_mode: false,
            auvi_retry: None,
            meters: Default::default(),
            glide: niruauvi_core::glide::Glide::default(),
            delay: niruauvi_core::glide::Delay::new(),
            due: None,
            heights: Vec::new(),
        }
    }
}

/// Decoded artwork is capped at this edge length (see `decode_artwork`).
pub(crate) const ARTWORK_MAX_EDGE: u32 = 256;
/// LRU bounds for decoded artwork textures: entries and RGBA bytes.
pub(crate) const ARTWORK_CACHE_ITEMS: usize = 8;
pub(crate) const ARTWORK_CACHE_BYTES: usize = 16 * 1024 * 1024;

/// A small LRU of artwork textures, bounded by count and decoded bytes.
pub(crate) struct LruBytes<T> {
    entries: VecDeque<(String, usize, T)>,
    bytes: usize,
    max_items: usize,
    max_bytes: usize,
}

impl<T> LruBytes<T> {
    pub(crate) fn new(max_items: usize, max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            bytes: 0,
            max_items,
            max_bytes,
        }
    }

    pub(crate) fn insert(&mut self, key: String, bytes: usize, value: T) {
        self.remove(&key);
        self.entries.push_back((key, bytes, value));
        self.bytes += bytes;
        while self.entries.len() > self.max_items
            || (self.bytes > self.max_bytes && self.entries.len() > 1)
        {
            if let Some((_, b, _)) = self.entries.pop_front() {
                self.bytes -= b;
            }
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some(i) = self.entries.iter().position(|(k, _, _)| k == key) {
            if let Some((_, b, _)) = self.entries.remove(i) {
                self.bytes -= b;
            }
        }
    }

    /// Look up and mark as most recently used.
    pub(crate) fn get(&mut self, key: &str) -> Option<&T> {
        let i = self.entries.iter().position(|(k, _, _)| k == key)?;
        if i + 1 != self.entries.len() {
            let entry = self.entries.remove(i)?;
            self.entries.push_back(entry);
        }
        self.entries.back().map(|(_, _, v)| v)
    }

    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.entries.iter().any(|(k, _, _)| k == key)
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
}

pub(crate) struct ArtworkStore {
    pub(crate) cache: LruBytes<TextureHandle>,
    pub(crate) inflight: HashSet<String>,
    pub(crate) missing: HashSet<String>,
    pub(crate) current: Option<String>,
}

impl Default for ArtworkStore {
    fn default() -> Self {
        Self {
            cache: LruBytes::new(ARTWORK_CACHE_ITEMS, ARTWORK_CACHE_BYTES),
            inflight: HashSet::new(),
            missing: HashSet::new(),
            current: None,
        }
    }
}

/// The clock is checked against NPLAY this long after a track change ...
const RESYNC_AFTER_CHANGE: Duration = Duration::from_millis(1500);
/// ... and then this often while playing.
const RESYNC_EVERY: Duration = Duration::from_secs(10);

pub(crate) enum PendingKind {
    Search {
        generation: u64,
        query: String,
    },
    Browse {
        generation: u64,
    },
    Playlists,
    PlaylistTracks {
        id: i64,
        name: String,
    },
    Settings,
    Artwork {
        key: String,
    },
    VisStart,
    VisSubscribe,
    VisData,
    Play,
    Snapshot,
    /// A position check against NPLAY while playing (see `maybe_resync`).
    Resync,
    Devices,
    PlaylistCreated {
        tracks: Vec<Track>,
    },
    Expansion {
        action: ExpandAction,
        label: String,
    },
    Generic {
        label: String,
        quiet: bool,
    },
    SpotifyLocalAuth,
}

pub(crate) enum ExpandAction {
    Play,
    Queue,
    PlayNext,
    AddToPlaylist(i64, String),
    NewPlaylist,
}

pub(crate) struct Pending {
    pub(crate) kind: PendingKind,
    pub(crate) started: Instant,
}

pub(crate) fn playable_items(items: &[Track]) -> Vec<Track> {
    items.iter().filter(|t| t.is_track()).cloned().collect()
}

pub(crate) struct QueuedPlaylistRequest {
    pub(crate) track: Track,
    pub(crate) playlist_id: i64,
}

pub struct NiruampApp {
    pub(crate) prefs: Preferences,
    pub(crate) prefs_shared: Arc<Mutex<Preferences>>,
    pub(crate) theme: ResolvedTheme,
    pub(crate) theme_watcher: Option<ThemeWatcher>,
    pub(crate) theme_warning: String,
    pub(crate) backend: Option<BackendHandle>,
    pub(crate) backend_error: Option<DependencyError>,
    pub(crate) snapshot: Snapshot,
    pub(crate) playback: Playback,
    pub(crate) sources: Vec<SourceInfo>,
    pub(crate) capabilities: Capabilities,
    /// A `spotify.local_authorize` flow is running in NPLAY.
    pub(crate) spotify_local_authorizing: bool,
    pub(crate) revision: u64,
    /// When NPLAY sampled `playback.position` (its `sampled_at`).
    pub(crate) received_at: Instant,
    /// The LED clock, gliding over small corrections (`clock.rs`).
    pub(crate) clock: crate::clock::SmoothClock,
    /// When the clock is next checked against NPLAY's real position.
    pub(crate) resync_at: Option<Instant>,
    pub(crate) resync_inflight: bool,
    pub(crate) pending: HashMap<u64, Pending>,
    pub(crate) tab: Tab,
    pub(crate) playlist_selected: usize,
    pub(crate) queue_selected: usize,
    pub(crate) queue_drag: Option<usize>,
    pub(crate) browser: BrowserState,
    pub(crate) settings: SettingsState,
    pub(crate) vis: VisState,
    pub(crate) artwork: ArtworkStore,
    pub(crate) decode_tx: Sender<(String, String)>,
    pub(crate) decode_rx: Receiver<(String, Result<crate::gui::ColorImage, String>)>,
    pub(crate) toasts: VecDeque<Toast>,
    pub(crate) modal: Option<Modal>,
    pub(crate) playlists: Vec<PlaylistInfo>,
    pub(crate) pending_new_playlist_tracks: Vec<Track>,
    pub(crate) pending_play: Option<(String, String, Instant)>,
    pub(crate) scrub: Option<f64>,
    pub(crate) scrub_sent: Option<Instant>,
    pub(crate) volume_preview: Option<f64>,
    pub(crate) volume_sent: Option<Instant>,
    pub(crate) deck_height: f32,
    pub(crate) instance: Option<InstanceGuard>,
    pub(crate) instance_rx: Receiver<()>,
    pub(crate) activation_requests: usize,
    pub(crate) window_state: WindowState,
    pub(crate) last_geometry_save: Instant,
    pub(crate) last_geometry: Option<(f32, f32, f32, f32)>,
    pub(crate) just_retried: Option<Instant>,
    pub(crate) frame_count: u64,
    pub(crate) screenshot_path: Option<PathBuf>,
    pub(crate) screenshot_at: Option<Instant>,
    pub(crate) reduce_motion: bool,
    pub(crate) keyboard_nav: bool,
    pub(crate) debug_fps: bool,
    pub(crate) fps_start: Instant,
    pub(crate) fps_frames: u64,
    pub(crate) debug_messages: u64,
    pub(crate) ctx: Context,
    pub(crate) wake: Wake,
    pub(crate) fitted_window: bool,
    pub(crate) text_input_active: bool,
    pub(crate) tray: Option<TrayHandle>,
    pub(crate) tray_rx: Receiver<TrayCommand>,
    pub(crate) tray_error: Option<String>,
    pub(crate) hidden_to_tray: bool,
    pub(crate) tray_pending: Option<Sender<TrayCommand>>,
    pub(crate) startup_sound_done: bool,
    /// Generated skin textures (gradients, brushed metal, CRT glass).
    pub(crate) skin_art: crate::skin::SkinArt,
    pub(crate) immersive: bool,
    /// X11 map/obscured/hidden state of our window (None until the first
    /// frame, or without X11).
    pub(crate) visibility: Option<crate::visibility::Visibility>,
    pub(crate) visibility_probed: bool,
    /// Hyprland, when NIRUAMP runs natively under it (never in NIRU).
    pub(crate) hypr: Option<crate::hyprland::Hyprland>,
    /// That Hyprland speaks Lua (0.55+).
    pub(crate) hypr_lua: bool,
    /// The compositor may have moved the window since its position was read.
    pub(crate) hypr_geometry_dirty: bool,
    pub(crate) hypr_geometry_read: Instant,
    /// The equalizer panel and its helper client.
    pub(crate) eq: crate::views::eq::EqPanel,
}

impl NiruampApp {
    pub fn new(
        ctx: Context,
        wake: Wake,
        prefs: Preferences,
        initial: Result<BackendHandle, DependencyError>,
        instance: Option<InstanceGuard>,
        window_state: WindowState,
        vis_state: Arc<AtomicU8>,
    ) -> Self {
        let theme = theme::resolve(&prefs).unwrap_or_else(|e| {
            let mut t = theme::resolve(&Preferences::default())
                .or_else(|_| {
                    theme::resolve(&Preferences {
                        theme: "classic".into(),
                        ..Preferences::default()
                    })
                })
                .expect("classic theme");
            t.warnings.push(e);
            t
        });
        theme::install_style(&ctx, &theme, &prefs);
        let prefs_shared = Arc::new(Mutex::new(prefs.clone()));
        let watcher = ThemeWatcher::spawn(prefs_shared.clone(), wake.clone());
        let (decode_tx, decode_job_rx) = mpsc::channel::<(String, String)>();
        let (decode_done_tx, decode_rx) =
            mpsc::channel::<(String, Result<crate::gui::ColorImage, String>)>();
        let decode_wake = wake.clone();
        std::thread::Builder::new()
            .name("niruamp-artwork-decode".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                while let Ok((key, data)) = decode_job_rx.recv() {
                    let result = decode_artwork(&data);
                    let _ = decode_done_tx.send((key, result));
                    decode_wake();
                }
            })
            .ok();
        let (backend, backend_error) = match initial {
            Ok(b) => (Some(b), None),
            Err(e) => (None, Some(e)),
        };
        let tab = Tab::from_key(&prefs.active_tab);
        let (tray_tx, tray_rx) = mpsc::channel();
        // The tray (D-Bus) starts after the first frame is on screen.
        let tray_pending = prefs.tray_enabled.then_some(tray_tx);
        let (tray, tray_error): (Option<TrayHandle>, Option<String>) = (None, None);
        let (instance, instance_rx) = match instance {
            Some(mut guard) => {
                let (tx, rx) = mpsc::channel();
                guard.start_listener(tx, wake.clone());
                (Some(guard), rx)
            }
            None => {
                let (_tx, rx) = mpsc::channel();
                (None, rx)
            }
        };
        let eq = crate::views::eq::EqPanel::new(wake.clone(), &prefs.eq);
        let mut app = Self {
            prefs,
            prefs_shared,
            theme,
            theme_watcher: Some(watcher),
            theme_warning: String::new(),
            backend,
            backend_error,
            snapshot: Snapshot::default(),
            playback: Playback::default(),
            sources: Vec::new(),
            capabilities: Capabilities::default(),
            spotify_local_authorizing: false,
            revision: 0,
            received_at: Instant::now(),
            clock: crate::clock::SmoothClock::default(),
            resync_at: None,
            resync_inflight: false,
            pending: HashMap::new(),
            tab,
            playlist_selected: 0,
            queue_selected: 0,
            queue_drag: None,
            browser: BrowserState::default(),
            settings: SettingsState::default(),
            vis: VisState::default(),
            artwork: ArtworkStore::default(),
            decode_tx,
            decode_rx,
            toasts: VecDeque::new(),
            modal: None,
            playlists: Vec::new(),
            pending_new_playlist_tracks: Vec::new(),
            pending_play: None,
            scrub: None,
            scrub_sent: None,
            volume_preview: None,
            volume_sent: None,
            deck_height: 250.0,
            instance,
            instance_rx,
            activation_requests: 0,
            window_state,
            last_geometry_save: Instant::now(),
            last_geometry: None,
            just_retried: None,
            frame_count: 0,
            screenshot_path: std::env::var_os("NIRUAMP_SCREENSHOT").map(PathBuf::from),
            screenshot_at: std::env::var("NIRUAMP_SCREENSHOT_DELAY")
                .ok()
                .and_then(|v| v.parse::<f32>().ok())
                .map(|secs| Instant::now() + Duration::from_secs_f32(secs.max(0.5))),
            reduce_motion: false,
            keyboard_nav: false,
            debug_fps: std::env::var_os("NIRUAMP_DEBUG_FPS").is_some(),
            fps_start: Instant::now(),
            fps_frames: 0,
            debug_messages: 0,
            ctx: ctx.clone(),
            wake: wake.clone(),
            fitted_window: false,
            text_input_active: false,
            tray,
            tray_rx,
            tray_error,
            hidden_to_tray: false,
            tray_pending,
            startup_sound_done: false,
            skin_art: crate::skin::SkinArt::default(),
            immersive: false,
            visibility: Some(crate::visibility::Visibility::shared(vis_state)),
            visibility_probed: false,
            hypr: None,
            hypr_lua: false,
            hypr_geometry_dirty: false,
            hypr_geometry_read: Instant::now(),
            eq,
        };
        if let Some(h) = crate::hyprland::Hyprland::detect() {
            app.hypr_lua = h.speaks_lua();
            app.hypr = Some(h);
        }
        if let Some(b) = &app.backend {
            b.client.set_wake(app.wake.clone());
        }
        app.initialize_from_backend(&ctx);
        app
    }

    fn initialize_from_backend(&mut self, ctx: &Context) {
        self.reduce_motion = theme::reduced_motion(&self.theme, &self.prefs);
        if self.prefs.always_on_top {
            ctx.send_viewport_cmd(crate::gui::ViewportCommand::WindowLevel(
                crate::gui::WindowLevel::AlwaysOnTop,
            ));
        }
        for w in self.theme.warnings.clone() {
            self.toast(w, true);
        }
        if let Some(b) = self.backend.as_ref() {
            let snap = b.snapshot.clone();
            self.apply_snapshot(snap, ctx);
            self.refresh_tray();
            // Subscriptions make the connection receive ordered state events.
            // The response itself is a fresh snapshot and covers the gap between
            // handshake and subscription.
            self.request("state.subscribe", json!({}), Some(PendingKind::Snapshot));
            self.request("playlists.list", json!({}), Some(PendingKind::Playlists));
        }
        if self.prefs.window_shade {
            ctx.send_viewport_cmd(crate::gui::ViewportCommand::InnerSize(Vec2::new(
                self.window_state.normal_width.max(420.0),
                self.deck_height,
            )));
        }
    }

    fn apply_snapshot(&mut self, snap: Snapshot, ctx: &Context) {
        self.revision = snap.revision;
        self.playback = snap.playback.clone();
        self.sources = snap.sources.clone();
        self.capabilities = snap.capabilities.clone();
        self.snapshot = snap;
        self.received_at = crate::clock::sampled_instant(self.playback.sampled_at, Instant::now());
        self.pending_play = None;
        self.vis.failed.clear();
        self.vis.retry_at = None;
        self.update_artwork(ctx);
        self.clamp_selection();
    }

    /// While playing, check the clock against NPLAY's real position: shortly
    /// after a track change (a stream may still buffer when the change is
    /// announced) and then every `RESYNC_EVERY`. The LED clock counts on
    /// locally between NPLAY's messages, so without this a stall or a late
    /// start would leave it ahead of the music.
    fn maybe_resync(&mut self) {
        if !self.playback.is_playing() || self.resync_inflight || self.scrub.is_some() {
            return;
        }
        let now = Instant::now();
        let due = *self.resync_at.get_or_insert(now + RESYNC_EVERY);
        if now < due {
            return;
        }
        self.resync_at = Some(now + RESYNC_EVERY);
        self.resync_inflight = true;
        self.request("state.snapshot", json!({}), Some(PendingKind::Resync));
    }

    /// Take the position from a resync answer when it is about the same
    /// track and not older than what is shown; anything else (a new track,
    /// a newer event) is left to the state events.
    pub(crate) fn apply_resync(&mut self, fresh: &Playback, revision: u64) {
        if revision < self.revision
            || self.scrub.is_some()
            || fresh.current_key() != self.playback.current_key()
        {
            return;
        }
        self.playback.position = fresh.position;
        self.playback.status = fresh.status.clone();
        if fresh.duration > 0.0 {
            self.playback.duration = fresh.duration;
        }
        self.playback.sampled_at = fresh.sampled_at;
        self.received_at = crate::clock::sampled_instant(fresh.sampled_at, Instant::now());
    }

    fn clamp_selection(&mut self) {
        if self.playlist_selected >= self.playback.context.len() {
            self.playlist_selected = self.playback.context.len().saturating_sub(1);
        }
        if self.queue_selected >= self.playback.queue.len() {
            self.queue_selected = self.playback.queue.len().saturating_sub(1);
        }
        let len = self.browser_row_count();
        if self.browser.selected >= len {
            self.browser.selected = len.saturating_sub(1);
        }
    }

    /// The window's palette: the theme's colours under the current skin.
    pub(crate) fn palette(&self) -> Palette {
        self.skin().palette(&self.theme.palette)
    }

    pub(crate) fn skin(&self) -> crate::skin::Skin {
        crate::skin::Skin::from_key(&self.prefs.skin)
    }

    /// Switch the deck skin (Settings, the skin button and `K`), saved.
    pub(crate) fn set_skin(&mut self, skin: crate::skin::Skin, ctx: &Context) {
        if skin == self.skin() {
            return;
        }
        self.prefs.skin = skin.key().to_string();
        theme::install_style(ctx, &self.theme, &self.prefs);
        self.update_prefs(ctx);
        self.toast(format!("Skin: {}", skin.label()), false);
    }

    pub(crate) fn s(&self, value: f32) -> f32 {
        value * self.prefs.scale
    }

    /// The position NPLAY's latest message puts the music at right now.
    fn position_target(&self, now: Instant) -> f64 {
        let mut pos = self.playback.position;
        if self.playback.status == "playing" {
            pos += now
                .saturating_duration_since(self.received_at)
                .as_secs_f64();
        }
        let dur = self.playback.duration;
        if dur > 0.0 {
            pos = pos.min(dur);
        }
        pos.max(0.0)
    }

    /// `NIRUAMP_TRACE`: what this frame shows (see `trace.rs`).
    fn trace_frame(&self) {
        if !crate::trace::enabled() {
            return;
        }
        crate::trace::frame(
            &self.vis.displayed.shown,
            self.position_now(),
            self.position_target(Instant::now()),
            &self.playback.status,
        );
    }

    /// Once per frame: the LED clock follows NPLAY's position (`clock.rs`).
    fn tick_clock(&mut self) {
        let now = Instant::now();
        let target = self.position_target(now);
        let key = self.playback.current_key().map(str::to_string);
        self.clock.update(
            target,
            self.playback.status == "playing",
            key.as_deref(),
            now,
        );
    }

    pub(crate) fn position_now(&self) -> f64 {
        if let Some(v) = self.scrub {
            return v.max(0.0);
        }
        let mut pos = self.clock.at(Instant::now());
        let dur = self.playback.duration;
        if dur > 0.0 {
            pos = pos.min(dur);
        }
        pos.max(0.0)
    }

    pub(crate) fn volume_now(&self) -> f64 {
        self.volume_preview.unwrap_or(self.playback.volume)
    }

    pub(crate) fn current_track(&self) -> Option<&Track> {
        self.playback.current.as_ref()
    }

    pub(crate) fn toast(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.toasts.back() {
            if last.text == text
                && last.error == error
                && last.created.elapsed() < Duration::from_secs(2)
            {
                return;
            }
        }
        self.toasts.push_back(Toast {
            text,
            error,
            created: Instant::now(),
        });
        while self.toasts.len() > 5 {
            self.toasts.pop_front();
        }
    }

    pub(crate) fn request(&mut self, method: &str, params: Value, kind: Option<PendingKind>) {
        let quiet = matches!(kind, Some(PendingKind::VisData));
        let sent = match self.backend.as_ref() {
            Some(b) if quiet => b.client.send_quiet(method, params),
            Some(b) => b.client.send(method, params),
            None => return,
        };
        match sent {
            Ok(id) => {
                if let Some(kind) = kind {
                    self.pending.insert(
                        id,
                        Pending {
                            kind,
                            started: Instant::now(),
                        },
                    );
                }
                // The response wakes the window through the protocol reader
                // (one coalesced wake per frame); no repaint poll is needed.
            }
            Err(e) => {
                self.connection_lost(e.to_string());
            }
        }
    }

    fn connection_lost(&mut self, message: String) {
        if self.backend_error.is_some() {
            return;
        }
        self.backend = None;
        self.pending.clear();
        self.pending_play = None;
        self.vis.started = false;
        self.vis.inflight = false;
        self.backend_error = Some(DependencyError {
            title: "NPLAY connection lost".into(),
            message,
            remedy: "NIRUAMP will not start a second playback engine. Reconnect to the running NPLAY service, or restart NPLAY.".into(),
            log_tail: String::new(),
        });
    }

    fn reconnect(&mut self, ctx: &Context) {
        self.just_retried = Some(Instant::now());
        match platform::ensure_backend(&self.prefs, true) {
            Ok(b) => {
                b.client.set_wake(self.wake.clone());
                self.snapshot = b.snapshot.clone();
                self.backend = Some(b);
                self.backend_error = None;
                self.pending.clear();
                self.vis.stream_unsupported = false;
                self.initialize_from_backend(ctx);
                self.toast("NPLAY connected", false);
            }
            Err(e) => {
                self.backend_error = Some(e);
            }
        }
    }

    fn drain_backend(&mut self, ctx: &Context) {
        let mut messages = Vec::new();
        if let Some(b) = self.backend.as_ref() {
            // Re-arm before draining so a message that arrives during this
            // frame wakes the next one.
            b.client.rearm_wake();
            while let Some(msg) = b.client.try_recv() {
                messages.push(msg);
                if messages.len() >= 128 {
                    break;
                }
            }
        }
        if self.debug_fps {
            self.debug_messages += messages.len() as u64;
        }
        for msg in messages {
            match msg {
                Incoming::Response { id, result } => self.handle_response(id, result, ctx),
                Incoming::Notification { method, params } => {
                    self.handle_notification(&method, params, ctx)
                }
                Incoming::Vis(bars) => self.apply_vis_frame(bars),
                Incoming::Disconnected(message) => self.connection_lost(message),
            }
        }
        let now = Instant::now();
        let expired: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| now.duration_since(p.started) > Duration::from_secs(35))
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(p) = self.pending.remove(&id) {
                if !matches!(p.kind, PendingKind::Artwork { .. } | PendingKind::VisData) {
                    self.toast("NPLAY request timed out", true);
                }
            }
        }
        // Decoded artwork never touches the UI thread while decoding.
        while let Ok((key, result)) = self.decode_rx.try_recv() {
            match result {
                Ok(image) => {
                    let bytes = image.pixel_count() * 4;
                    let texture =
                        ctx.load_texture(key.clone(), image, crate::gui::TextureOptions::LINEAR);
                    // Evicted handles free their GPU texture when dropped.
                    self.artwork.cache.insert(key, bytes, texture);
                }
                Err(_) => {
                    self.artwork.missing.insert(key);
                }
            }
        }
        while let Ok(()) = self.instance_rx.try_recv() {
            self.activation_requests += 1;
            if self.hypr.is_some() {
                // Brings it back from the tray workspace and focuses it.
                self.show_from_tray(ctx);
            }
            ctx.send_viewport_cmd(crate::gui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(crate::gui::ViewportCommand::Focus);
            ctx.send_viewport_cmd(crate::gui::ViewportCommand::Minimized(false));
            self.toast("NIRUAMP is already running", false);
        }
        let mut theme_events = Vec::new();
        if let Some(w) = self.theme_watcher.as_ref() {
            while let Ok(event) = w.rx.try_recv() {
                theme_events.push(event);
            }
        }
        for event in theme_events {
            match event {
                ThemeEvent::Updated(theme) => {
                    self.theme = *theme;
                    theme::install_style(ctx, &self.theme, &self.prefs);
                    self.reduce_motion = theme::reduced_motion(&self.theme, &self.prefs);
                    self.refresh_tray_icon();
                    self.theme_warning.clear();
                }
                ThemeEvent::Warning(msg) => {
                    if msg != self.theme_warning {
                        self.theme_warning = msg.clone();
                        self.toast(format!("Theme not applied: {msg}"), true);
                    }
                }
            }
        }
        if let Some(due) = self.browser.search_due {
            if Instant::now() >= due {
                self.browser.search_due = None;
                let query = self.browser.input.trim().to_string();
                if query.len() >= 2 && query != self.browser.last_query {
                    self.start_search();
                }
            }
        }
        self.maybe_visualization(ctx);
        self.maybe_resync();
        self.tick_geometry(ctx);
        self.frame_count += 1;
    }

    fn handle_notification(&mut self, method: &str, params: Value, ctx: &Context) {
        match method {
            "state.changed" => {
                match serde_json::from_value::<StateChanged>(params) {
                    Ok(change) => {
                        if change.revision < self.revision {
                            return;
                        }
                        let previous_key = self.playback.current_key().map(str::to_string);
                        self.revision = change.revision;
                        self.playback = change.playback;
                        if previous_key != self.playback.current_key().map(str::to_string) {
                            self.vis.failed.clear();
                            self.vis.retry_at = None;
                            // A new track: check the clock once its stream runs.
                            self.resync_at = Some(Instant::now() + RESYNC_AFTER_CHANGE);
                        }
                        if !change.sources.is_empty() {
                            self.sources = change.sources;
                        }
                        self.capabilities = change.capabilities;
                        self.received_at =
                            crate::clock::sampled_instant(self.playback.sampled_at, Instant::now());
                        self.pending_play = None;
                        self.scrub = None;
                        self.volume_preview = None;
                        self.update_artwork(ctx);
                        self.clamp_selection();
                        self.refresh_tray();
                        if self.settings.loaded {
                            // Source enablement and playback modes can change from
                            // the terminal; refresh without stealing focus.
                            self.settings.loading = false;
                        }
                    }
                    Err(e) => self.toast(format!("Invalid state event: {e}"), true),
                }
            }
            "library.scanned" => {
                let text = if let Some(err) = params.get("error").and_then(Value::as_str) {
                    format!("Library scan failed: {err}")
                } else if let Some(result) = params.get("result") {
                    let offline: Vec<String> = result
                        .get("offline")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(crate::model::source_label)
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut text = format!(
                        "Library scan · {} checked · {} new · {} updated · {} removed",
                        result.get("checked").and_then(Value::as_u64).unwrap_or(0),
                        result.get("new").and_then(Value::as_u64).unwrap_or(0),
                        result.get("updated").and_then(Value::as_u64).unwrap_or(0),
                        result.get("removed").and_then(Value::as_u64).unwrap_or(0),
                    );
                    if !offline.is_empty() {
                        text += &format!(" · {} offline", offline.join(", "));
                    }
                    text
                } else {
                    "Library scan finished".to_string()
                };
                self.toast(text, params.get("error").is_some());
                self.load_settings();
            }
            "spotify.local_auth" => {
                let phase = params
                    .get("phase")
                    .and_then(Value::as_str)
                    .unwrap_or("done");
                if phase == "browser" {
                    self.toast("Complete the Spotify authorization in your browser", false);
                    return;
                }
                self.spotify_local_authorizing = false;
                if params.get("authorized").and_then(Value::as_bool) == Some(true) {
                    self.capabilities.spotify_local_authorized = true;
                    if matches!(self.modal, Some(Modal::SpotifyLocalAuth { .. })) {
                        self.modal = None;
                    }
                    self.toast("Local Spotify playback authorized", false);
                } else {
                    self.toast(
                        format!(
                            "Local Spotify authorization failed: {}",
                            params
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown error")
                        ),
                        true,
                    );
                }
                self.settings.loading = false;
                self.load_settings();
            }
            "service.error" => {
                let err: ServiceError = serde_json::from_value(params).unwrap_or_default();
                if let Some(prompt) = local_auth_prompt(&self.capabilities, &err) {
                    self.capabilities.spotify_local_authorized = false;
                    // Keep the remedy one click away; never replace a modal
                    // the user is typing into.
                    if self.modal.is_none() {
                        self.modal = Some(prompt);
                    }
                }
                self.toast(err.text(), true);
            }
            "spotify.auth" => {
                if params.get("connected").and_then(Value::as_bool) == Some(true) {
                    self.toast("Spotify connected", false);
                } else {
                    self.toast(
                        format!(
                            "Spotify authorization failed: {}",
                            params
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown error")
                        ),
                        true,
                    );
                }
                self.load_settings();
            }
            _ => {}
        }
    }

    fn handle_response(
        &mut self,
        id: u64,
        result: Result<Value, crate::protocol::RpcError>,
        ctx: &Context,
    ) {
        let Some(pending) = self.pending.remove(&id) else {
            return;
        };
        match (pending.kind, result) {
            (PendingKind::Search { generation, query }, Ok(value)) => {
                if generation != self.browser.generation || query != self.browser.input.trim() {
                    return;
                }
                match serde_json::from_value::<SearchResponse>(value) {
                    Ok(mut response) => {
                        for group in &mut response.groups {
                            if !group.error.is_empty() {
                                self.toast(
                                    format!("{} search failed: {}", group.label, group.error),
                                    true,
                                );
                                group.error.clear();
                            }
                        }
                        self.browser.groups = response.groups;
                        self.browser.items.clear();
                        self.browser.title = format!("Search · {}", response.query);
                        self.browser.loading = false;
                        self.browser.error.clear();
                        self.browser.selected = 0;
                        self.browser.last_query = response.query;
                    }
                    Err(e) => {
                        self.browser.loading = false;
                        self.browser.error = e.to_string();
                    }
                }
            }
            (PendingKind::Browse { generation }, Ok(value)) => {
                if generation != self.browser.browse_generation {
                    return;
                }
                match serde_json::from_value::<BrowseResponse>(value) {
                    Ok(response) => {
                        self.browser.items = response.items;
                        self.browser.groups.clear();
                        self.browser.title = response.title;
                        self.browser.loading = false;
                        self.browser.error.clear();
                        self.browser.selected = 0;
                        self.browser.source = response.source;
                        self.browser.section = response.section;
                    }
                    Err(e) => {
                        self.browser.loading = false;
                        self.browser.error = e.to_string();
                    }
                }
            }
            (PendingKind::Playlists, Ok(value)) => {
                if let Ok(r) = serde_json::from_value::<PlaylistsResponse>(value) {
                    self.playlists = r.items;
                }
            }
            (PendingKind::PlaylistTracks { id, name }, Ok(value)) => {
                if let Ok(r) = serde_json::from_value::<PlaylistTracks>(value) {
                    self.browser.items = r.items;
                    self.browser.groups.clear();
                    self.browser.title = if r.name.is_empty() { name } else { r.name };
                    self.browser.source = "library".into();
                    self.browser.section = "playlist".into();
                    self.browser.loading = false;
                    self.browser.selected = 0;
                    self.tab = Tab::Browse;
                    let _ = id;
                }
            }
            (PendingKind::Settings, Ok(value)) => {
                match serde_json::from_value::<SettingsResponse>(value) {
                    Ok(r) => {
                        self.settings.values = r;
                        self.settings.loaded = true;
                        self.settings.loading = false;
                        self.settings.error.clear();
                    }
                    Err(e) => {
                        self.settings.loading = false;
                        self.settings.error = e.to_string();
                    }
                }
            }
            (PendingKind::Artwork { key }, Ok(value)) => {
                self.artwork.inflight.remove(&key);
                if let Ok(r) = serde_json::from_value::<ArtworkResponse>(value) {
                    if r.empty || r.data.is_empty() {
                        self.artwork.missing.insert(key);
                    } else {
                        let _ = self.decode_tx.send((key, r.data));
                    }
                }
            }
            (PendingKind::VisSubscribe, Ok(_)) | (PendingKind::VisStart, Ok(_)) => {
                self.vis.started = true;
                self.vis.requested_start = false;
                self.vis.inflight = false;
                self.vis.failed.clear();
                self.vis.retry_at = None;
                self.vis.stop_sent = false;
            }
            (PendingKind::VisData, Ok(value)) => {
                self.vis.inflight = false;
                if let Ok(r) = serde_json::from_value::<VisualizationData>(value) {
                    self.take_vis_frame(&r.bars);
                }
            }
            (PendingKind::Play, Ok(_)) => {}
            (PendingKind::Snapshot, Ok(value)) => {
                if let Ok(snap) = serde_json::from_value::<Snapshot>(value) {
                    self.apply_snapshot(snap, ctx);
                }
            }
            (PendingKind::Resync, Ok(value)) => {
                self.resync_inflight = false;
                if let Ok(snap) = serde_json::from_value::<Snapshot>(value) {
                    self.apply_resync(&snap.playback, snap.revision);
                }
            }
            (PendingKind::Devices, Ok(value)) => {
                if let Ok(response) = serde_json::from_value::<BrowseResponse>(value) {
                    self.browser.items = response.items;
                    self.browser.groups.clear();
                    self.browser.title = "Spotify · Devices".into();
                    self.browser.source = "spotify".into();
                    self.browser.section = "devices".into();
                    self.browser.loading = false;
                    self.tab = Tab::Browse;
                }
            }
            (PendingKind::PlaylistCreated { tracks }, Ok(value)) => {
                if let Some(id) = value.get("id").and_then(Value::as_i64) {
                    if !tracks.is_empty() {
                        let count = tracks.len();
                        self.request(
                            "playlists.add_many",
                            json!({"id": id, "tracks": tracks}),
                            Some(PendingKind::Generic {
                                label: format!("Added {count} tracks to new playlist"),
                                quiet: false,
                            }),
                        );
                    }
                    self.request("playlists.list", json!({}), Some(PendingKind::Playlists));
                }
            }
            (PendingKind::Expansion { action, label }, Ok(value)) => {
                match serde_json::from_value::<BrowseResponse>(value) {
                    Ok(response) => self.apply_expansion(action, &response.items, &label),
                    Err(e) => self.toast(format!("Cannot read {label}: {e}"), true),
                }
            }
            (PendingKind::Generic { label, quiet }, Ok(_)) => {
                if !quiet {
                    self.toast(label, false);
                }
            }
            (PendingKind::SpotifyLocalAuth, Ok(value)) => {
                if value.get("started").and_then(Value::as_bool) == Some(true) {
                    self.toast(
                        "Local Spotify authorization started · NPLAY opens your browser",
                        false,
                    );
                } else {
                    self.toast("Local Spotify authorization is already running", false);
                }
            }
            (kind, Err(err)) => {
                let label = match &kind {
                    PendingKind::Search { .. } => {
                        self.browser.loading = false;
                        self.browser.error = err.to_string();
                        "Search failed".to_string()
                    }
                    PendingKind::Browse { .. } => {
                        self.browser.loading = false;
                        self.browser.error = err.to_string();
                        "Browse failed".to_string()
                    }
                    PendingKind::Settings => {
                        self.settings.loading = false;
                        self.settings.error = err.to_string();
                        "Settings unavailable".to_string()
                    }
                    PendingKind::Play => {
                        self.pending_play = None;
                        self.request("state.snapshot", json!({}), Some(PendingKind::Snapshot));
                        "Playback failed".to_string()
                    }
                    PendingKind::VisSubscribe if err.code == -32601 => {
                        // Advertised but not understood: use the 1.0 poll.
                        self.vis.stream_unsupported = true;
                        self.vis.requested_start = false;
                        String::new()
                    }
                    PendingKind::VisStart | PendingKind::VisSubscribe | PendingKind::VisData => {
                        self.vis.started = false;
                        self.vis.inflight = false;
                        self.vis.requested_start = false;
                        self.vis.failed = err.to_string();
                        // The frame scheduler wakes the window at retry_at.
                        self.vis.retry_at = Some(Instant::now() + Duration::from_secs(4));
                        String::new()
                    }
                    PendingKind::Artwork { key } => {
                        self.artwork.inflight.remove(key);
                        String::new()
                    }
                    PendingKind::Playlists => "Playlists unavailable".to_string(),
                    PendingKind::PlaylistTracks { .. } => {
                        self.browser.loading = false;
                        self.browser.error = err.to_string();
                        "Playlist unavailable".to_string()
                    }
                    PendingKind::Snapshot => "State refresh failed".to_string(),
                    PendingKind::Resync => {
                        self.resync_inflight = false;
                        String::new()
                    }
                    PendingKind::Devices => "Spotify devices unavailable".to_string(),
                    PendingKind::PlaylistCreated { .. } => "Playlist creation failed".to_string(),
                    PendingKind::Expansion { label, .. } => format!("{label} unavailable"),
                    PendingKind::Generic { label, .. } => label.clone(),
                    PendingKind::SpotifyLocalAuth => {
                        self.spotify_local_authorizing = false;
                        "Local Spotify authorization unavailable".to_string()
                    }
                };
                if !label.is_empty() {
                    self.toast(format!("{label}: {err}"), true);
                }
            }
        }
    }

    /// Start NPLAY's local engine OAuth flow (NPLAY 1.8.1+). The browser
    /// is opened by NPLAY; the result arrives as `spotify.local_auth`.
    pub(crate) fn authorize_spotify_local(&mut self) {
        if !self.capabilities.spotify_local_authorize || self.spotify_local_authorizing {
            return;
        }
        self.spotify_local_authorizing = true;
        self.request(
            "spotify.local_authorize",
            json!({}),
            Some(PendingKind::SpotifyLocalAuth),
        );
    }

    pub(crate) fn load_settings(&mut self) {
        if self.settings.loading {
            return;
        }
        self.settings.loading = true;
        self.request("settings.get", json!({}), Some(PendingKind::Settings));
    }

    fn refresh_tray(&mut self) {
        let Some(tray) = self.tray.as_mut() else {
            return;
        };
        let title = self
            .playback
            .current
            .as_ref()
            .map(|t| t.title.clone())
            .unwrap_or_default();
        let detail = self
            .playback
            .current
            .as_ref()
            .map(|t| {
                let status = self.playback.status.to_uppercase();
                let mut parts = vec![status];
                if !t.artist.is_empty() {
                    parts.push(t.artist.clone());
                }
                if !t.album.is_empty() && t.album != t.title {
                    parts.push(t.album.clone());
                }
                parts.join(" · ")
            })
            .unwrap_or_else(|| "NPLAY frontend · stopped".into());
        tray.update(&title, &detail, self.playback.is_playing());
    }

    fn refresh_tray_icon(&mut self) {
        let palette = self.theme.palette;
        if let Some(tray) = self.tray.as_mut() {
            tray.set_palette(&palette);
        }
    }

    fn drain_tray(&mut self, ctx: &Context) {
        let mut commands = Vec::new();
        while let Ok(command) = self.tray_rx.try_recv() {
            commands.push(command);
        }
        for command in commands {
            match command {
                TrayCommand::Show => self.show_from_tray(ctx),
                TrayCommand::Toggle => self.toggle(),
                TrayCommand::Next => self.next(),
                TrayCommand::Previous => self.previous(),
                TrayCommand::Quit => ctx.send_viewport_cmd(crate::gui::ViewportCommand::Close),
                TrayCommand::Volume(delta) => self.volume_delta(delta as f64),
            }
        }
    }

    pub(crate) fn hide_to_tray(&mut self, ctx: &Context) {
        if let Some(h) = self.hypr.clone() {
            // Wayland cannot unmap a window and Hyprland has no minimize:
            // park it on NIRUAMP's special workspace instead.
            if let Some(c) = h.own_client() {
                if c.floating {
                    self.window_state.x = Some(c.at[0]);
                    self.window_state.y = Some(c.at[1]);
                }
                if self.tray.is_some() && self.prefs.tray_enabled {
                    self.hidden_to_tray = true;
                    self.stop_visualization();
                }
                h.hide(&c, self.hypr_lua);
                return;
            }
        }
        if self.tray.is_some() && self.prefs.tray_enabled {
            self.hidden_to_tray = true;
            self.stop_visualization();
            ctx.send_viewport_cmd(crate::gui::ViewportCommand::Visible(false));
        } else {
            ctx.send_viewport_cmd(crate::gui::ViewportCommand::Minimized(true));
        }
    }

    pub(crate) fn show_from_tray(&mut self, ctx: &Context) {
        self.hidden_to_tray = false;
        if let Some(h) = self.hypr.as_ref() {
            if let Some(c) = h.own_client() {
                h.show(&c, self.prefs.always_on_top, self.hypr_lua);
                ctx.request_repaint();
                return;
            }
        }
        ctx.send_viewport_cmd(crate::gui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(crate::gui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(crate::gui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    pub(crate) fn set_tray_enabled(&mut self, ctx: &Context, enabled: bool) {
        self.prefs.tray_enabled = enabled;
        if enabled && self.tray.is_none() {
            let (tx, rx) = mpsc::channel();
            match TrayHandle::spawn(tx, self.wake.clone(), &self.theme.palette) {
                Ok(tray) => {
                    self.tray = Some(tray);
                    self.tray_error = None;
                    self.refresh_tray_icon();
                    self.refresh_tray();
                }
                Err(e) => {
                    self.tray_error = Some(e.clone());
                    self.toast(format!("System tray unavailable: {e}"), true);
                }
            }
            self.tray_rx = rx;
        }
        if !enabled {
            if let Some(tray) = self.tray.take() {
                tray.shutdown();
            }
        }
        self.update_prefs(ctx);
    }

    fn update_artwork(&mut self, ctx: &Context) {
        let key = self.playback.current.as_ref().map(|t| t.key.clone());
        if key == self.artwork.current {
            return;
        }
        self.artwork.current = key.clone();
        let Some(track) = self.playback.current.as_ref() else {
            return;
        };
        if !track.has_art || !self.capabilities.artwork {
            return;
        }
        let key = track.key.clone();
        if self.artwork.cache.contains_key(&key)
            || self.artwork.missing.contains(&key)
            || self.artwork.inflight.contains(&key)
        {
            return;
        }
        self.artwork.inflight.insert(key.clone());
        self.request(
            "artwork.get",
            json!({"track": {"key": track.key}}),
            Some(PendingKind::Artwork { key }),
        );
        ctx.request_repaint();
    }

    fn maybe_visualization(&mut self, ctx: &Context) {
        if self.maybe_auvi(ctx) {
            return;
        }
        let visible = self.immersive || self.tab != Tab::Settings || self.prefs.show_visualization;
        let should = (self.prefs.show_visualization || self.immersive)
            && self.capabilities.visualization
            && visible
            && matches!(self.playback.status.as_str(), "playing" | "paused")
            && !self.hidden_to_tray
            && !ctx.input(|i| i.viewport().minimized.unwrap_or(false))
            && self.window_visible();
        self.vis.active = should;
        if !should {
            self.vis.retry_at = None;
        } else if self.vis.retry_at.is_some_and(|at| Instant::now() >= at) {
            self.vis.failed.clear();
            self.vis.retry_at = None;
        }
        if should && !self.vis.started && !self.vis.requested_start && self.vis.failed.is_empty() {
            self.vis.requested_start = true;
            self.vis.stop_sent = false;
            self.vis.transport = vis_transport(&self.capabilities, self.vis.stream_unsupported);
            match self.vis.transport {
                VisTransport::Stream => self.subscribe_visualization(),
                VisTransport::Poll => self.request(
                    "visualization.start",
                    json!({}),
                    Some(PendingKind::VisStart),
                ),
            }
        }
        if should
            && self.vis.started
            && self.vis.transport == VisTransport::Stream
            && self.vis.subscribed_fps != self.vis_fps()
        {
            // Same connection: a second subscribe replaces the parameters.
            self.subscribe_visualization();
        }
        if should && self.vis.started && self.vis.transport == VisTransport::Poll {
            if self.playback.status == "paused" {
                // Nothing to sample while paused: ease to a flat spectrum and
                // stop polling (NPLAY then stops a poll-only CAVA when idle).
                if self.vis.target.iter().any(|v| *v > 0.0) {
                    self.vis.target.iter_mut().for_each(|v| *v = 0.0);
                    self.vis.settled = false;
                }
            } else if !self.vis.inflight {
                let interval = self.vis_interval();
                // A frame that lands a few ms early still counts as due, so it
                // does not ask for an extra frame just to send this poll.
                if self.vis.last_poll.elapsed() + crate::schedule::EARLY_TOLERANCE >= interval {
                    self.vis.last_poll = Instant::now();
                    self.vis.inflight = true;
                    self.request(
                        "visualization.data",
                        json!({"bars": VIS_BARS}),
                        Some(PendingKind::VisData),
                    );
                }
            }
        }
        if !should && (self.vis.started || self.vis.requested_start) && !self.vis.stop_sent {
            self.stop_visualization();
        }
        if !self.capabilities.visualization {
            self.vis.started = false;
        }
    }

    /// The NIRUAUVI path. True while it owns the spectrum (NIRUAUVI is
    /// installed and `visualization_source` is not `nplay`).
    fn maybe_auvi(&mut self, ctx: &Context) -> bool {
        let use_auvi = self.prefs.visualization_source != "nplay" && crate::auvi::available();
        if !use_auvi {
            if self.vis.auvi_mode {
                self.vis.auvi = None;
                self.vis.auvi_mode = false;
                self.vis.target.clear();
                self.vis.displayed.clear();
                self.vis.settled = true;
            }
            return false;
        }
        let visible = self.immersive || self.tab != Tab::Settings || self.prefs.show_visualization;
        let want = (self.prefs.show_visualization || self.immersive)
            && visible
            && matches!(self.playback.status.as_str(), "playing" | "paused")
            && !self.hidden_to_tray
            && !ctx.input(|i| i.viewport().minimized.unwrap_or(false))
            && self.window_visible();
        if !self.vis.auvi_mode {
            // Leave NPLAY's CAVA path first.
            if self.vis.started || self.vis.requested_start {
                if !self.vis.stop_sent {
                    self.stop_visualization();
                }
                self.vis.requested_start = false;
            }
            self.vis.auvi_mode = true;
        }
        self.vis.active = want;
        let fps = self.vis_fps();
        if !want {
            if self.vis.auvi.take().is_some() {
                // The bars and needles fall to rest on the paint clock.
                self.vis.settled = false;
                self.vis.due.get_or_insert_with(Instant::now);
            }
            return true;
        }
        if self
            .vis
            .auvi
            .as_ref()
            .is_some_and(|f| f.ended() || f.fps != fps.max(30))
        {
            self.vis.auvi = None;
        }
        if self.vis.auvi.is_none() && self.vis.auvi_retry.is_none_or(|t| Instant::now() >= t) {
            // Frames at least 30 a second: the history then holds enough
            // moments to interpolate between at any paint rate.
            self.vis.auvi =
                crate::auvi::Feed::start(VIS_BARS as u16, fps.max(30), self.wake.clone());
            self.vis.auvi_retry = self
                .vis
                .auvi
                .is_none()
                .then(|| Instant::now() + Duration::from_secs(2));
            if self.vis.auvi.is_none() {
                ctx.request_repaint_after(Duration::from_secs(2));
            }
        }
        true
    }

    fn subscribe_visualization(&mut self) {
        let fps = self.vis_fps();
        self.vis.subscribed_fps = fps;
        self.request(
            "visualization.subscribe",
            json!({"bars": VIS_BARS, "fps": fps, "encoding": "b64"}),
            Some(PendingKind::VisSubscribe),
        );
    }

    /// End the spectrum on the server: unsubscribe the stream, or stop the
    /// 1.0 poll path so NPLAY can stop CAVA.
    pub(crate) fn stop_visualization(&mut self) {
        let method = match self.vis.transport {
            VisTransport::Stream => "visualization.unsubscribe",
            VisTransport::Poll => "visualization.stop",
        };
        self.vis.stop_sent = true;
        self.vis.started = false;
        self.vis.target.clear();
        self.vis.displayed.clear();
        self.vis.leveler.reset();
        self.vis.settled = true;
        self.request(method, json!({}), None);
    }

    /// A pushed frame from `visualization.subscribe`. During silence NPLAY
    /// sends one all-zero frame and then nothing: the last frame stays.
    fn apply_vis_frame(&mut self, bars: Vec<u8>) {
        if self.vis.transport != VisTransport::Stream || !self.vis.started || bars.is_empty() {
            return;
        }
        self.take_vis_frame(&bars);
    }

    /// Level one CAVA frame and make it the bars' new target.
    fn take_vis_frame(&mut self, raw: &[u8]) {
        let now = Instant::now();
        let dt = (now - self.vis.last_frame).as_secs_f32();
        self.vis.last_frame = now;
        let levelled = self.vis.leveler.level(raw, dt);
        if levelled.len() != self.vis.displayed.len() {
            self.vis.displayed.reset(&vec![0.0; levelled.len()]);
        }
        self.vis.target = levelled;
        self.vis.settled = false;
    }

    /// Spectrum frames per second (stream rate, poll rate, easing rate).
    pub(crate) fn vis_fps(&self) -> u32 {
        if self.reduce_motion {
            8
        } else {
            // 60 moves NIRUAUVI's spectrum more finely; NPLAY's CAVA path
            // stays at 30 at most.
            let max = if self.vis.auvi_mode { 60 } else { 30 };
            self.prefs.visualization_fps.clamp(1, max)
        }
    }

    /// After the first frame on Hyprland: a window that mapped tiled anyway
    /// (Hyprland without Lua rules, or a user rule that won) is floated into
    /// its saved geometry once, off the UI thread.
    fn hyprland_mapped(&self, h: crate::hyprland::Hyprland) {
        let size = if self.prefs.window_shade {
            (self.window_state.normal_width.max(420.0), 58.0)
        } else {
            (
                self.window_state.width.max(420.0),
                self.window_state.height.max(120.0),
            )
        };
        let position = self.window_state.x.zip(self.window_state.y);
        let pinned = self.prefs.always_on_top;
        let lua = self.hypr_lua;
        let _ = std::thread::Builder::new()
            .name("niruamp-hyprland-place".into())
            .spawn(move || {
                for _ in 0..30 {
                    if let Some(client) = h.own_client() {
                        if !client.floating || client.pinned != pinned {
                            h.float_existing(&client, size, position, pinned, lua);
                        }
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
    }

    /// The window was (possibly) moved by the compositor.
    pub(crate) fn start_drag(&mut self, ctx: &Context) {
        self.hypr_geometry_dirty = true;
        ctx.send_viewport_cmd(crate::gui::ViewportCommand::StartDrag);
    }

    /// Read the floating position back from Hyprland.
    fn read_hyprland_position(&mut self) {
        let Some(h) = self.hypr.as_ref() else {
            return;
        };
        self.hypr_geometry_dirty = false;
        self.hypr_geometry_read = Instant::now();
        if let Some(c) = h.own_client() {
            if c.floating && c.workspace.name != crate::hyprland::HIDDEN_WORKSPACE {
                self.window_state.x = Some(c.at[0]);
                self.window_state.y = Some(c.at[1]);
            }
        }
    }

    /// False when the window manager unmapped the window (another
    /// workspace), marked it hidden, or it is fully covered.
    pub(crate) fn window_visible(&self) -> bool {
        // With pausing turned off this is the 0.3 behaviour: only minimized
        // and tray-hidden count as not visible.
        !self.prefs.pause_hidden_visualization
            || self.visibility.as_ref().is_none_or(|v| v.visible())
    }

    fn probe_visibility(&mut self, _ctx: &Context) {
        if self.visibility_probed {
            return;
        }
        self.visibility_probed = true;
        // Under Hyprland the compositor knows best whether the window shows:
        // its workspace may be hidden while X still reports it mapped.
        if let Some(h) = self.hypr.clone() {
            self.hyprland_mapped(h.clone());
            if let Some(v) = crate::visibility::Visibility::spawn_hyprland(h, self.wake.clone()) {
                self.visibility = Some(v);
            }
        }
    }

    /// Spectrum frame interval: the poll period and the easing step.
    pub(crate) fn vis_interval(&self) -> Duration {
        Duration::from_secs(1) / self.vis_fps().max(1)
    }

    /// When the spectrum needs its next frame, if at all.
    fn vis_next(&self) -> Option<Instant> {
        if self.vis.auvi_mode {
            // NIRUAUVI: the even paint clock, while anything moves.
            return self.vis.due;
        }
        if !self.vis.active {
            return None;
        }
        let interval = self.vis_interval();
        let mut next: Option<Instant> = None;
        let polling = self.vis.transport == VisTransport::Poll && self.playback.status != "paused";
        if self.vis.started && polling {
            // Poll responses arrive quietly; the next poll frame (also when
            // the previous one is still in flight) shows them.
            next = Some(self.vis.last_poll + interval);
        }
        if !self.vis.settled && !self.reduce_motion {
            let mut step = self.vis.last_step + interval;
            if self.vis.transport == VisTransport::Stream || self.vis.auvi_mode {
                // Pushed frames wake the window themselves; easing frames are
                // only needed once they stop (silence), not between them.
                step = step.max(self.vis.last_frame + interval * 3 / 2);
            }
            next = Some(next.map_or(step, |n| n.min(step)));
        }
        next
    }

    fn advance_visualization(&mut self) {
        let now = Instant::now();
        if self.vis.auvi_mode {
            self.advance_auvi(now);
            return;
        }
        if self.vis.displayed.is_empty() || self.vis.target.len() != self.vis.displayed.len() {
            self.vis.settled = true;
            self.vis.last_step = now;
            return;
        }
        let dt = (now - self.vis.last_step).as_secs_f32().clamp(0.001, 0.2);
        self.vis.last_step = now;
        self.vis.settled = self.vis.displayed.step(&self.vis.target, dt);
    }

    /// NIRUAUVI's spectrum as the lock screen moves it: the heights one
    /// presentation delay behind the newest captured sound, interpolated
    /// between the frames around that moment (frames sit on their capture
    /// time, so PipeWire's uneven blocks do not show), moved through the
    /// glide and painted on an even clock while anything moves.
    fn advance_auvi(&mut self, now: Instant) {
        let dt = (now - self.vis.last_step).as_secs_f32().clamp(0.0, 0.2);
        self.vis.last_step = now;
        let n = VIS_BARS as usize;
        let at = now.checked_sub(self.vis.delay.get()).unwrap_or(now);
        let mut heights = std::mem::take(&mut self.vis.heights);
        let mut peak = [0.0f32; 2];
        let mut flowing = false;
        let mut caught_up = true;
        match self
            .vis
            .auvi
            .as_ref()
            .and_then(|f| f.sample(at, &mut heights).map(|r| (r, f.flowing(now))))
        {
            Some(((newest, pk), fl)) => {
                if let Some((t, lag)) = newest {
                    self.vis.delay.update(lag, dt);
                    caught_up = at >= t;
                }
                peak = pk;
                flowing = fl;
            }
            None => heights.clear(),
        }
        if heights.len() != n + 2 {
            heights.clear();
            heights.resize(n + 2, 0.0);
        }
        let motion = crate::config::smoothing(&self.prefs.visualization_smoothing).motion();
        if self.vis.glide.motion() != motion {
            self.vis.glide.set_motion(motion);
        }
        let still = self.vis.glide.step(&heights[..n], dt);
        for (c, m) in self.vis.meters.iter_mut().enumerate() {
            m.set(heights[n + c], peak[c]);
        }
        let a = self.vis.meters[0].step(dt);
        let b = self.vis.meters[1].step(dt);
        self.vis.heights = heights;
        self.vis
            .displayed
            .show(self.vis.glide.shown(), self.vis.glide.peaks());
        let moving = flowing || !(still && caught_up && a && b);
        self.vis.settled = !moving;
        self.vis.due =
            moving.then(|| niruauvi_core::glide::next_due(self.vis.due, now, self.vis_interval()));
    }

    fn tick_geometry(&mut self, ctx: &Context) {
        if !self.fitted_window {
            if let Some(monitor) = ctx.input(|i| i.viewport().monitor_size) {
                let inner = ctx.input(|i| i.viewport().inner_rect);
                if let Some(inner) = inner {
                    let max_w = (monitor.x * 0.96).max(400.0);
                    let max_h = (monitor.y * 0.92).max(120.0);
                    if inner.width() > max_w || inner.height() > max_h {
                        ctx.send_viewport_cmd(crate::gui::ViewportCommand::InnerSize(Vec2::new(
                            inner.width().min(max_w),
                            if self.prefs.window_shade {
                                inner.height()
                            } else {
                                inner.height().min(max_h)
                            },
                        )));
                    }
                }
                self.fitted_window = true;
            }
        }
        let now = Instant::now();
        if now.duration_since(self.last_geometry_save) < Duration::from_secs(2) {
            return;
        }
        self.last_geometry_save = now;
        if self.hypr.is_some()
            && (self.hypr_geometry_dirty
                || now.duration_since(self.hypr_geometry_read) > Duration::from_secs(30))
        {
            self.read_hyprland_position();
        }
        // Wayland reports no window position, so no inner rect either; the
        // size is the content area, and the position comes from Hyprland.
        let rect = ctx.input(|i| i.viewport().inner_rect);
        let outer = ctx.input(|i| i.viewport().outer_rect);
        if let Some(rect) = rect {
            let x = outer.map(|r| r.min.x).or(self.window_state.x);
            let y = outer.map(|r| r.min.y).or(self.window_state.y);
            let current = (
                rect.width(),
                rect.height(),
                x.unwrap_or(0.0),
                y.unwrap_or(0.0),
            );
            if self
                .last_geometry
                .map(|g| {
                    (g.0 - current.0).abs() > 1.0
                        || (g.1 - current.1).abs() > 1.0
                        || (g.2 - current.2).abs() > 1.0
                        || (g.3 - current.3).abs() > 1.0
                })
                .unwrap_or(true)
            {
                self.last_geometry = Some(current);
                if !self.prefs.window_shade {
                    self.window_state.width = rect.width();
                    self.window_state.height = rect.height();
                    self.window_state.normal_width = rect.width();
                    self.window_state.normal_height = rect.height();
                }
                self.window_state.x = x;
                self.window_state.y = y;
                let _ = self.window_state.save();
            }
        }
    }

    pub(crate) fn update_prefs(&mut self, ctx: &Context) {
        {
            if let Ok(mut p) = self.prefs_shared.lock() {
                *p = self.prefs.clone();
            }
        }
        if let Err(e) = self.prefs.save() {
            self.toast(format!("Cannot save NIRUAMP preferences: {e}"), true);
        }
        let _ = ctx;
    }

    pub(crate) fn reload_theme(&mut self, ctx: &Context) {
        match theme::resolve(&self.prefs) {
            Ok(theme) => {
                self.theme = theme;
                theme::install_style(ctx, &self.theme, &self.prefs);
                self.reduce_motion = theme::reduced_motion(&self.theme, &self.prefs);
                self.refresh_tray_icon();
                self.theme_warning.clear();
            }
            Err(e) => self.toast(format!("Theme not applied: {e}"), true),
        }
        self.update_prefs(ctx);
    }

    // -- actions ---------------------------------------------------------
    pub(crate) fn toggle(&mut self) {
        self.request(
            "playback.toggle",
            json!({}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
    }

    pub(crate) fn stop(&mut self) {
        self.request(
            "playback.stop",
            json!({}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
        self.scrub = None;
    }

    pub(crate) fn next(&mut self) {
        self.request(
            "playback.next",
            json!({}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
    }

    pub(crate) fn previous(&mut self) {
        self.request(
            "playback.previous",
            json!({}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
    }

    pub(crate) fn seek_relative(&mut self, delta: f64) {
        self.request(
            "playback.seek",
            json!({"delta": delta}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
    }

    pub(crate) fn seek_to(&mut self, position: f64) {
        self.scrub = Some(position.max(0.0));
        let now = Instant::now();
        let send = self
            .scrub_sent
            .map(|t| now.duration_since(t) > Duration::from_millis(120))
            .unwrap_or(true);
        if send {
            self.scrub_sent = Some(now);
            self.request(
                "playback.seek",
                json!({"position": position.max(0.0)}),
                Some(PendingKind::Generic {
                    label: String::new(),
                    quiet: true,
                }),
            );
        }
    }

    pub(crate) fn commit_seek(&mut self) {
        if let Some(pos) = self.scrub.take() {
            self.request(
                "playback.seek",
                json!({"position": pos}),
                Some(PendingKind::Generic {
                    label: String::new(),
                    quiet: true,
                }),
            );
        }
    }

    pub(crate) fn set_volume(&mut self, volume: f64) {
        let volume = volume.clamp(0.0, 150.0);
        self.volume_preview = Some(volume);
        let now = Instant::now();
        if self
            .volume_sent
            .map(|t| now.duration_since(t) > Duration::from_millis(110))
            .unwrap_or(true)
        {
            self.volume_sent = Some(now);
            self.request(
                "playback.volume",
                json!({"value": volume}),
                Some(PendingKind::Generic {
                    label: String::new(),
                    quiet: true,
                }),
            );
        }
    }

    pub(crate) fn commit_volume(&mut self) {
        if let Some(v) = self.volume_preview.take() {
            self.request(
                "playback.volume",
                json!({"value": v}),
                Some(PendingKind::Generic {
                    label: String::new(),
                    quiet: true,
                }),
            );
        }
    }

    pub(crate) fn volume_delta(&mut self, delta: f64) {
        let v = (self.volume_now() + delta).clamp(0.0, 150.0);
        self.set_volume(v);
        self.commit_volume();
    }

    pub(crate) fn mute(&mut self) {
        self.request(
            "playback.mute",
            json!({}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
    }

    pub(crate) fn repeat(&mut self) {
        self.request(
            "playback.repeat",
            json!({}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
    }

    pub(crate) fn shuffle(&mut self) {
        self.request(
            "playback.shuffle",
            json!({}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
    }

    pub(crate) fn play_group(&mut self, tracks: &[Track], index: usize) {
        let Some(selected) = tracks.get(index).cloned() else {
            return;
        };
        if !selected.is_track() {
            self.open_item(&selected);
            return;
        }
        let playable = playable_items(tracks);
        let position = playable
            .iter()
            .position(|t| t.key == selected.key)
            .unwrap_or(0);
        let Some(track) = playable.get(position).cloned() else {
            return;
        };
        self.playback.status = "loading".into();
        self.playback.current = Some(track.clone());
        self.playback.position = 0.0;
        self.playback.duration = track.duration;
        self.playback.context = playable.clone();
        self.playback.context_index = position as i32;
        self.received_at = Instant::now();
        self.pending_play = Some((track.key.clone(), track.title.clone(), Instant::now()));
        self.request(
            "playback.play",
            json!({"track": track, "context": playable, "index": position}),
            Some(PendingKind::Play),
        );
    }

    pub(crate) fn play_now(&mut self, track: &Track) {
        let (context, index) = self.context_for(track);
        self.play_group(&context, index);
    }

    fn context_for(&self, track: &Track) -> (Vec<Track>, usize) {
        if let Some(group) = self
            .browser
            .groups
            .iter()
            .find(|g| g.items.iter().any(|t| t.key == track.key))
        {
            let idx = group
                .items
                .iter()
                .position(|t| t.key == track.key)
                .unwrap_or(0);
            return (group.items.clone(), idx);
        }
        if let Some(idx) = self.browser.items.iter().position(|t| t.key == track.key) {
            return (self.browser.items.clone(), idx);
        }
        if let Some(idx) = self
            .playback
            .context
            .iter()
            .position(|t| t.key == track.key)
        {
            return (self.playback.context.clone(), idx);
        }
        (vec![track.clone()], 0)
    }

    pub(crate) fn queue_add(&mut self, track: &Track, next: bool) {
        if !track.is_track() {
            let action = if next {
                ExpandAction::PlayNext
            } else {
                ExpandAction::Queue
            };
            self.expand_container(track, action);
            return;
        }
        self.request(
            "queue.add",
            json!({"track": track, "next": next}),
            Some(PendingKind::Generic {
                label: if next {
                    "Queued next"
                } else {
                    "Added to queue"
                }
                .into(),
                quiet: false,
            }),
        );
    }

    pub(crate) fn queue_add_many(&mut self, tracks: &[Track], next: bool) {
        let tracks = playable_items(tracks);
        if tracks.is_empty() {
            return;
        }
        self.request(
            "queue.add_many",
            json!({"tracks": tracks, "next": next}),
            Some(PendingKind::Generic {
                label: format!("Queued {} tracks", tracks.len()),
                quiet: false,
            }),
        );
    }

    pub(crate) fn play_queue_index(&mut self, index: usize) {
        self.request(
            "queue.play",
            json!({"index": index}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
    }

    pub(crate) fn remove_queue(&mut self, index: usize) {
        self.request(
            "queue.remove",
            json!({"index": index}),
            Some(PendingKind::Generic {
                label: "Removed from queue".into(),
                quiet: false,
            }),
        );
    }

    pub(crate) fn move_queue(&mut self, index: usize, delta: i64) {
        self.request(
            "queue.move",
            json!({"index": index, "delta": delta}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
    }

    pub(crate) fn reorder_queue(&mut self, from: usize, to: usize) {
        self.queue_selected = to;
        self.request(
            "queue.reorder",
            json!({"from": from, "to": to}),
            Some(PendingKind::Generic {
                label: String::new(),
                quiet: true,
            }),
        );
    }

    pub(crate) fn clear_queue(&mut self) {
        self.request(
            "queue.clear",
            json!({}),
            Some(PendingKind::Generic {
                label: "Queue cleared".into(),
                quiet: false,
            }),
        );
    }

    pub(crate) fn save_queue(&mut self) {
        self.modal = Some(Modal::SaveQueue {
            name: "Queue".into(),
        });
    }

    pub(crate) fn open_item(&mut self, track: &Track) {
        if track.is_track() {
            self.play_now(track);
            return;
        }
        let (source, section, args) = match (track.source.as_str(), track.kind.as_str()) {
            ("local", "artist") => (
                "local",
                "artist",
                json!({"name": track.meta.get("local_artist").and_then(Value::as_str).unwrap_or(&track.title)}),
            ),
            ("local", "album") => (
                "local",
                "album",
                json!({"artist": track.meta.get("local_artist").and_then(Value::as_str).unwrap_or(""), "album": track.album}),
            ),
            ("local", "folder") => ("local", "folder", json!({"path": track.id})),
            ("navidrome", "album") => (
                "navidrome",
                "album",
                json!({"id": track.meta.get("album_id").and_then(Value::as_str).unwrap_or(&track.id)}),
            ),
            ("navidrome", "artist") => (
                "navidrome",
                "artist",
                json!({"id": track.meta.get("artist_id").and_then(Value::as_str).unwrap_or(&track.id)}),
            ),
            ("navidrome", "playlist") => (
                "navidrome",
                "playlist",
                json!({"id": track.meta.get("playlist_id").and_then(Value::as_str).unwrap_or(&track.id)}),
            ),
            ("spotify", "album") => ("spotify", "album", json!({"id": track.id})),
            ("spotify", "playlist") => ("spotify", "playlist", json!({"id": track.id})),
            ("spotify", "artist") => {
                self.browser.input = track.title.clone();
                self.start_search_source(vec!["spotify".to_string()]);
                return;
            }
            ("spotify", "device") => {
                self.request(
                    "spotify.transfer",
                    json!({"device_id": track.id, "play": false}),
                    Some(PendingKind::Generic {
                        label: format!("Spotify device · {}", track.title),
                        quiet: false,
                    }),
                );
                return;
            }
            ("sr", "program") => (
                "sr",
                "program",
                json!({"id": track.meta.get("program_id").and_then(Value::as_str).unwrap_or(&track.id)}),
            ),
            ("library", "playlist") => {
                let id = track.id.parse::<i64>().unwrap_or(0);
                self.request(
                    "playlists.tracks",
                    json!({"id": id}),
                    Some(PendingKind::PlaylistTracks {
                        id,
                        name: track.title.clone(),
                    }),
                );
                return;
            }
            _ => {
                self.toast(
                    format!("{} items are not directly playable", track.kind),
                    true,
                );
                return;
            }
        };
        self.browse(source, section, "", args);
    }

    pub(crate) fn start_search(&mut self) {
        self.start_search_source(Vec::new());
    }

    pub(crate) fn start_search_source(&mut self, sources: Vec<String>) {
        let query = self.browser.input.trim().to_string();
        if query.is_empty() {
            return;
        }
        self.browser.generation += 1;
        self.browser.loading = true;
        self.browser.error.clear();
        self.browser.history.push((
            self.browser.source.clone(),
            self.browser.section.clone(),
            self.browser.title.clone(),
        ));
        let mut params = json!({"query": query, "limit": 30});
        if !sources.is_empty() {
            if let Value::Object(ref mut map) = params {
                map.insert("sources".into(), json!(sources));
            }
        }
        self.request(
            "search",
            params,
            Some(PendingKind::Search {
                generation: self.browser.generation,
                query,
            }),
        );
        self.tab = Tab::Browse;
    }

    pub(crate) fn browse(&mut self, source: &str, section: &str, query: &str, args: Value) {
        self.browser.browse_generation += 1;
        self.browser.source = source.into();
        self.browser.section = section.into();
        self.browser.loading = true;
        self.browser.error.clear();
        self.browser.groups.clear();
        self.browser
            .history
            .push((source.into(), section.into(), self.browser.title.clone()));
        self.tab = Tab::Browse;
        let mut params = json!({"source": source, "section": section, "limit": 1000, "args": args});
        if !query.is_empty() {
            if let Value::Object(ref mut map) = params {
                map.insert("query".into(), json!(query));
            }
        }
        self.request(
            "browse",
            params,
            Some(PendingKind::Browse {
                generation: self.browser.browse_generation,
            }),
        );
    }

    pub(crate) fn default_browse(&mut self) {
        let (source, section) = match self.browser.source.as_str() {
            "local" => ("local", "all"),
            "navidrome" => ("navidrome", "newest"),
            "spotify" => ("spotify", "playlists"),
            "sr" => ("sr", "live"),
            "youtube" => ("youtube", "search"),
            "library" => ("library", "playlists"),
            "radio" => ("radio", "all"),
            _ => ("local", "all"),
        };
        self.browse(source, section, "", json!({}));
    }

    pub(crate) fn open_playlists(&mut self) {
        self.browse("library", "playlists", "", json!({}));
    }

    pub(crate) fn container_request(
        &self,
        track: &Track,
    ) -> Option<(String, String, Value, String)> {
        let meta = &track.meta;
        let value = |key: &str| meta.get(key).and_then(Value::as_str).unwrap_or("");
        let label = |noun: &str, title: &str| format!("{noun} · {title}");
        match (track.source.as_str(), track.kind.as_str()) {
            ("local", "album") => {
                let artist = if !value("local_artist").is_empty() {
                    value("local_artist").to_string()
                } else {
                    track.artist.clone()
                };
                let album = if !track.album.is_empty() {
                    track.album.clone()
                } else {
                    track.title.clone()
                };
                Some((
                    "local".into(),
                    "album".into(),
                    json!({"artist": artist, "album": album}),
                    label("album", &album),
                ))
            }
            ("local", "folder") => Some((
                "local".into(),
                "folder".into(),
                json!({"path": track.id}),
                label("folder", &track.title),
            )),
            ("navidrome", "album") => {
                let id = if value("album_id").is_empty() {
                    track.id.clone()
                } else {
                    value("album_id").to_string()
                };
                Some((
                    "navidrome".into(),
                    "album".into(),
                    json!({"id": id}),
                    label("album", &track.title),
                ))
            }
            ("navidrome", "playlist") => {
                let id = if value("playlist_id").is_empty() {
                    track.id.clone()
                } else {
                    value("playlist_id").to_string()
                };
                Some((
                    "navidrome".into(),
                    "playlist".into(),
                    json!({"id": id}),
                    label("playlist", &track.title),
                ))
            }
            ("spotify", "album") => Some((
                "spotify".into(),
                "album".into(),
                json!({"id": track.id}),
                label("album", &track.title),
            )),
            ("spotify", "playlist") => Some((
                "spotify".into(),
                "playlist".into(),
                json!({"id": track.id}),
                label("playlist", &track.title),
            )),
            ("sr", "program") => {
                let id = if value("program_id").is_empty() {
                    track.id.clone()
                } else {
                    value("program_id").to_string()
                };
                Some((
                    "sr".into(),
                    "program".into(),
                    json!({"id": id}),
                    label("programme", &track.title),
                ))
            }
            ("library", "playlist") => {
                let id = track.id.parse::<i64>().ok()?;
                Some((
                    "library".into(),
                    "playlist".into(),
                    json!({"id": id}),
                    label("playlist", &track.title),
                ))
            }
            _ => None,
        }
    }

    pub(crate) fn expand_container(&mut self, track: &Track, action: ExpandAction) -> bool {
        let Some((source, section, args, label)) = self.container_request(track) else {
            self.toast(
                format!(
                    "Open this {} first; its tracks are resolved by NPLAY",
                    track.kind
                ),
                true,
            );
            return false;
        };
        self.request(
            "browse",
            json!({"source": source, "section": section, "limit": 1000, "args": args}),
            Some(PendingKind::Expansion { action, label }),
        );
        true
    }

    pub(crate) fn apply_expansion(&mut self, action: ExpandAction, items: &[Track], label: &str) {
        let tracks = playable_items(items);
        if tracks.is_empty() {
            self.toast(format!("{label} has no playable tracks"), true);
            return;
        }
        match action {
            ExpandAction::Play => self.play_group(&tracks, 0),
            ExpandAction::Queue => self.queue_add_many(&tracks, false),
            ExpandAction::PlayNext => self.queue_add_many(&tracks, true),
            ExpandAction::AddToPlaylist(id, name) => {
                let count = tracks.len();
                self.request(
                    "playlists.add_many",
                    json!({"id": id, "tracks": tracks}),
                    Some(PendingKind::Generic {
                        label: format!("Added {count} tracks to {name}"),
                        quiet: false,
                    }),
                );
            }
            ExpandAction::NewPlaylist => {
                self.pending_new_playlist_tracks = tracks;
                self.modal = Some(Modal::NewPlaylist {
                    name: String::new(),
                });
            }
        }
    }

    pub(crate) fn add_to_playlist(&mut self, track: &Track, playlist_id: i64, name: &str) {
        if !track.is_track() {
            self.expand_container(
                track,
                ExpandAction::AddToPlaylist(playlist_id, name.to_string()),
            );
            return;
        }
        self.request(
            "playlists.add",
            json!({"id": playlist_id, "track": track}),
            Some(PendingKind::Generic {
                label: format!("Added to {name}"),
                quiet: false,
            }),
        );
    }

    pub(crate) fn open_new_playlist(&mut self, track: Option<Track>) {
        self.pending_new_playlist_tracks = track.into_iter().collect();
        self.modal = Some(Modal::NewPlaylist {
            name: String::new(),
        });
    }

    pub(crate) fn new_playlist(&mut self, name: String) {
        self.modal = None;
        let tracks = std::mem::take(&mut self.pending_new_playlist_tracks);
        self.request(
            "playlists.create",
            json!({"name": name}),
            Some(PendingKind::PlaylistCreated { tracks }),
        );
    }

    pub(crate) fn favorite(&mut self, track: &Track) {
        self.request(
            "favorites.toggle",
            json!({"track": track}),
            Some(PendingKind::Generic {
                label: format!("Favorite · {}", track.title),
                quiet: false,
            }),
        );
    }

    pub(crate) fn retry_backend(&mut self, ctx: &Context) {
        self.reconnect(ctx);
    }

    // -- browser keyboard helpers ---------------------------------------
    pub(crate) fn browser_row_count(&self) -> usize {
        if self.browser.groups.is_empty() {
            self.browser.items.len()
        } else {
            self.browser.groups.iter().map(|g| g.items.len()).sum()
        }
    }

    pub(crate) fn active_list_len(&self) -> usize {
        match self.tab {
            Tab::Playlist => self.playback.context.len(),
            Tab::Queue => self.playback.queue.len(),
            Tab::Browse => self.browser_row_count(),
            _ => 0,
        }
    }

    pub(crate) fn activate_selected(&mut self) {
        match self.tab {
            Tab::Playlist => {
                let ctx_tracks = self.playback.context.clone();
                if !ctx_tracks.is_empty() {
                    self.play_group(&ctx_tracks, self.playlist_selected);
                }
            }
            Tab::Queue => {
                if !self.playback.queue.is_empty() {
                    let idx = self.queue_selected;
                    self.play_queue_index(idx);
                }
            }
            Tab::Browse => {
                if let Some(track) = self.browser_selected_track().cloned() {
                    self.play_now(&track);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn browser_selected_track(&self) -> Option<&Track> {
        if self.browser.groups.is_empty() {
            self.browser.items.get(self.browser.selected)
        } else {
            let mut idx = self.browser.selected;
            for group in &self.browser.groups {
                if idx < group.items.len() {
                    return group.items.get(idx);
                }
                idx = idx.saturating_sub(group.items.len());
            }
            None
        }
    }

    fn handle_keys(&mut self, ctx: &Context) {
        if self.backend_error.is_some() {
            if ctx.input(|i| i.key_pressed(Key::Enter)) {
                self.retry_backend(ctx);
            }
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::F11)) {
            self.toggle_immersive(ctx);
            return;
        }
        if self.immersive && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.toggle_immersive(ctx);
            return;
        }
        if self.modal.is_some() {
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.modal = None;
            }
            return;
        }
        let focused = ctx.memory(|m| m.focused().is_some());
        // A focused text field (search, dialogs) owns the keyboard.
        let typing = self.text_input_active || ctx.text_edit_focused();
        let shift = ctx.input(|i| i.modifiers.shift);
        let alt = ctx.input(|i| i.modifiers.alt);
        let ctrl = ctx.input(|i| i.modifiers.command || i.modifiers.ctrl);
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if typing || focused {
                ctx.memory_mut(|m| m.surrender_focus(Id::NULL));
            } else if self.tab != Tab::Playlist {
                self.show_tab(Tab::Playlist, ctx);
            }
            return;
        }
        if typing {
            return;
        }
        if self.tab == Tab::Eq && self.eq_keys(ctx) {
            return;
        }
        if (ctrl && ctx.input(|i| i.key_pressed(Key::F)))
            || ctx.input(|i| i.key_pressed(Key::Slash))
        {
            // show_tab loads the landing list on first use (it was empty).
            self.show_tab(Tab::Browse, ctx);
            self.browser.focus_search = true;
        }
        if ctx.input(|i| i.key_pressed(Key::Space)) {
            self.toggle();
        }
        if ctx.input(|i| i.key_pressed(Key::S)) {
            self.stop();
        }
        if ctx.input(|i| i.key_pressed(Key::N)) {
            self.next();
        }
        if ctx.input(|i| i.key_pressed(Key::P)) {
            self.previous();
        }
        if ctx.input(|i| i.key_pressed(Key::M)) {
            self.mute();
        }
        if ctx.input(|i| i.key_pressed(Key::R)) {
            self.repeat();
        }
        if ctx.input(|i| i.key_pressed(Key::H)) {
            self.shuffle();
        }
        if ctx.input(|i| i.key_pressed(Key::V)) {
            self.prefs.show_visualization = !self.prefs.show_visualization;
            self.update_prefs(ctx);
        }
        if ctx.input(|i| i.key_pressed(Key::K)) {
            self.set_skin(self.skin().next(), ctx);
        }
        if !ctrl && ctx.input(|i| i.key_pressed(Key::F)) {
            if let Some(t) = self.playback.current.clone() {
                self.favorite(&t);
            }
        }
        if ctx.input(|i| i.key_pressed(Key::B)) {
            self.show_tab(Tab::Browse, ctx);
        }
        if ctx.input(|i| i.key_pressed(Key::Num1)) {
            self.show_tab(Tab::Playlist, ctx);
        }
        if ctx.input(|i| i.key_pressed(Key::Num2)) {
            self.show_tab(Tab::Queue, ctx);
        }
        if ctx.input(|i| i.key_pressed(Key::Num3)) {
            self.show_tab(Tab::Browse, ctx);
        }
        if ctx.input(|i| i.key_pressed(Key::Num4)) {
            self.show_tab(Tab::Settings, ctx);
        }
        if ctx.input(|i| i.key_pressed(Key::Num5)) {
            self.show_tab(Tab::About, ctx);
        }
        if ctx.input(|i| i.key_pressed(Key::E)) {
            let tab = if self.tab == Tab::Eq {
                Tab::Playlist
            } else {
                Tab::Eq
            };
            self.show_tab(tab, ctx);
        }
        if ctx.input(|i| i.key_pressed(Key::W)) {
            self.toggle_shade(ctx);
        }
        if ctx.input(|i| i.key_pressed(Key::T)) {
            self.toggle_pin(ctx);
        }
        if ctx.input(|i| i.key_pressed(Key::ArrowRight)) {
            self.seek_relative(if shift { 30.0 } else { 5.0 });
        }
        if ctx.input(|i| i.key_pressed(Key::ArrowLeft)) {
            self.seek_relative(if shift { -30.0 } else { -5.0 });
        }
        if ctx.input(|i| i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals)) {
            self.volume_delta(5.0);
        }
        if ctx.input(|i| i.key_pressed(Key::Minus)) {
            self.volume_delta(-5.0);
        }
        let del = ctx.input(|i| i.key_pressed(Key::Delete));
        let enter = ctx.input(|i| i.key_pressed(Key::Enter));
        let up = ctx.input(|i| i.key_pressed(Key::ArrowUp));
        let down = ctx.input(|i| i.key_pressed(Key::ArrowDown));
        if up || down {
            self.keyboard_nav = true;
            let delta: isize = if down { 1 } else { -1 };
            match self.tab {
                Tab::Playlist => {
                    let len = self.playback.context.len();
                    if len > 0 {
                        self.playlist_selected = (self.playlist_selected as isize + delta)
                            .clamp(0, len as isize - 1)
                            as usize;
                    }
                }
                Tab::Queue => {
                    if alt {
                        if up || down {
                            self.move_queue(self.queue_selected, delta as i64);
                        }
                    } else {
                        let len = self.playback.queue.len();
                        if len > 0 {
                            self.queue_selected = (self.queue_selected as isize + delta)
                                .clamp(0, len as isize - 1)
                                as usize;
                        }
                    }
                }
                Tab::Browse => {
                    let len = self.browser_row_count();
                    if len > 0 {
                        self.browser.selected = (self.browser.selected as isize + delta)
                            .clamp(0, len as isize - 1)
                            as usize;
                    }
                }
                _ => {}
            }
        }
        if enter && !focused {
            self.activate_selected();
        }
        if del && self.tab == Tab::Queue {
            let idx = self.queue_selected;
            if idx < self.playback.queue.len() {
                self.remove_queue(idx);
            }
        }
    }

    fn draw_title_and_body(&mut self, ctx: &Context) {
        let p = self.palette();
        crate::gui::CentralPanel::default()
            .frame(
                Frame::none()
                    .fill(p.background)
                    .inner_margin(crate::gui::Margin::same(0.0)),
            )
            .show(ctx, |ui| {
                if self.backend_error.is_some() && self.backend.is_none() {
                    self.draw_dependency_error(ui, ctx);
                    return;
                }
                let width = ui.available_width();
                let margin = self.s(8.0);
                ui.add_space(margin);
                let deck_rect = Rect::from_min_size(
                    ui.cursor().min + crate::gui::vec2(margin, 0.0),
                    crate::gui::vec2(width - margin * 2.0, self.deck_height),
                );
                let mut deck_ui = ui.child_ui(
                    deck_rect,
                    crate::gui::Layout::top_down(crate::gui::Align::Min),
                    None,
                );
                self.deck_ui(&mut deck_ui, ctx);
                self.deck_height = deck_ui.min_rect().height();
                ui.add_space(self.deck_height);
                if !self.prefs.window_shade {
                    ui.add_space(margin * 0.75);
                    let rest = ui.available_size();
                    let panel_rect = Rect::from_min_size(
                        ui.cursor().min,
                        crate::gui::vec2(width - margin * 2.0, rest.y - margin),
                    );
                    ui.allocate_ui_at_rect(panel_rect, |ui| {
                        self.panel_ui(ui, ctx);
                    });
                }
                if !self.prefs.window_shade {
                    let size = self.s(14.0);
                    let grip = Rect::from_min_size(
                        ui.max_rect().right_bottom() - crate::gui::vec2(size, size),
                        crate::gui::vec2(size, size),
                    );
                    let resp = ui.interact(
                        grip,
                        Id::new("niruamp-resize-grip"),
                        Sense {
                            click: true,
                            drag: true,
                            focusable: false,
                        },
                    );
                    if resp.dragged() {
                        let delta = ctx.input(|i| i.pointer.delta());
                        if let Some(inner) = ctx.input(|i| i.viewport().inner_rect) {
                            let target = crate::gui::vec2(
                                (inner.width() + delta.x).max(self.s(400.0)),
                                (inner.height() + delta.y).max(self.s(120.0)),
                            );
                            ctx.send_viewport_cmd(crate::gui::ViewportCommand::InnerSize(target));
                        }
                    }
                    if resp.hovered() || resp.dragged() {
                        ctx.set_cursor_icon(crate::gui::CursorIcon::ResizeSouthEast);
                    }
                    let p = self.palette();
                    for i in 0..3 {
                        let off = self.s(3.0) + i as f32 * self.s(3.0);
                        ui.painter().line_segment(
                            [
                                grip.right_bottom() - crate::gui::vec2(off, self.s(2.0)),
                                grip.right_bottom() - crate::gui::vec2(self.s(2.0), off),
                            ],
                            Stroke::new(1.0_f32, p.muted),
                        );
                    }
                }
            });
    }

    fn draw_dependency_error(&mut self, ui: &mut Ui, ctx: &Context) {
        let p = self.palette();
        let margin = self.s(16.0);
        ui.add_space(margin);
        ui.horizontal(|ui| {
            ui.add_space(margin);
            ui.vertical(|ui| {
                ui.set_max_width(ui.available_width() - margin);
                let err = self.backend_error.clone().unwrap();
                ui.label(RichText::new("NPLAY REQUIRED").size(self.s(11.0)).color(p.warning).strong());
                ui.label(RichText::new(err.title).size(self.s(22.0)).color(p.foreground).strong());
                ui.add_space(8.0);
                ui.label(RichText::new(err.message).size(self.s(14.0)).color(p.foreground));
                ui.add_space(10.0);
                Frame::none().fill(p.inset).inner_margin(crate::gui::Margin::same(12.0)).show(ui, |ui| {
                    ui.label(RichText::new(err.remedy).size(self.s(13.0)).color(p.muted));
                });
                if !err.log_tail.is_empty() {
                    ui.add_space(8.0);
                    ui.label(RichText::new("NPLAY service log").size(self.s(10.0)).color(p.muted).strong());
                    Frame::none().fill(p.inset).inner_margin(crate::gui::Margin::same(8.0)).show(ui, |ui| {
                        ui.add(crate::gui::Label::new(RichText::new(&err.log_tail).monospace().size(self.s(10.0)).color(p.muted)).wrap());
                    });
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui.add(crate::gui::Button::new(RichText::new("RETRY CONNECTION").strong())).clicked() {
                        self.retry_backend(ctx);
                    }
                    if ui.add(crate::gui::Button::new("QUIT")).clicked() {
                        ctx.send_viewport_cmd(crate::gui::ViewportCommand::Close);
                    }
                });
                ui.add_space(8.0);
                ui.label(RichText::new("NIRUAMP never bundles a second playback engine. NPLAY owns playback, queue, library and statistics.").size(self.s(11.0)).color(p.disabled));
            });
        });
    }

    fn draw_toasts(&mut self, ctx: &Context) {
        if self.toasts.is_empty() {
            return;
        }
        let now = Instant::now();
        self.toasts
            .retain(|t| now.duration_since(t.created) < Duration::from_secs(6));
        if self.toasts.is_empty() {
            return;
        }
        // The windowshade strip is too small for a toast: only errors show.
        let shade = self.prefs.window_shade && !self.immersive;
        if shade && !self.toasts.iter().any(|t| t.error) {
            return;
        }
        let p = self.palette();
        let layer = LayerId::new(Order::Foreground, Id::new("niruamp-toasts"));
        let painter = ctx.layer_painter(layer);
        let screen = ctx.screen_rect();
        let width = (screen.width() * 0.72).min(self.s(520.0));
        let mut y = screen.bottom() - self.s(18.0);
        for toast in self.toasts.iter().rev().filter(|t| !shade || t.error) {
            let age = now.duration_since(toast.created).as_secs_f32();
            let alpha = if age > 4.5 {
                ((6.0 - age) / 1.5).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let rect = Rect::from_min_size(
                crate::gui::pos2(screen.center().x - width / 2.0, y - self.s(34.0)),
                crate::gui::vec2(width, self.s(30.0)),
            );
            let fill = if toast.error { p.error } else { p.surface_hi };
            let text_color = if toast.error {
                Color32::WHITE
            } else {
                p.foreground
            };
            painter.rect_filled(
                rect,
                crate::gui::Rounding::same(2.0),
                fill.gamma_multiply(alpha),
            );
            painter.rect_stroke(
                rect,
                crate::gui::Rounding::same(2.0),
                Stroke::new(1.0_f32, p.border.gamma_multiply(alpha)),
            );
            painter.text(
                rect.left_center() + crate::gui::vec2(self.s(10.0), 0.0),
                Align2::LEFT_CENTER,
                &toast.text,
                crate::gui::FontId::proportional(self.s(12.0)),
                text_color.gamma_multiply(alpha),
            );
            y -= self.s(38.0);
        }
    }

    fn draw_modal(&mut self, ctx: &Context) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        let p = self.palette();
        let scale = self.prefs.scale;
        let s = move |v: f32| v * scale;
        let mut close = false;
        let mut submit = false;
        let mut text_focus = false;
        let is_save_queue = matches!(&modal, Modal::SaveQueue { .. });
        crate::gui::Area::new(Id::new("niruamp-modal"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                Frame::popup(&ctx.style())
                    .fill(p.panel)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .inner_margin(crate::gui::Margin::same(16.0))
                    .show(ui, |ui| {
                        ui.set_min_width(s(360.0));
                        match &mut modal {
                            Modal::NewPlaylist { name } | Modal::SaveQueue { name } => {
                                let title = if is_save_queue { "SAVE QUEUE AS PLAYLIST" } else { "NEW PLAYLIST" };
                                ui.label(RichText::new(title).strong().color(p.foreground));
                                ui.add_space(6.0);
                                let resp = ui.add(crate::gui::TextEdit::singleline(name).hint_text("Playlist name"));
                                if !resp.has_focus() && resp.ctx.memory(|m| m.focused().is_none()) {
                                    resp.request_focus();
                                }
                                text_focus |= resp.has_focus();
                                text_focus |= resp.has_focus();
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    submit = ui.button("SAVE").clicked();
                                    close = ui.button("CANCEL").clicked();
                                });
                            }
                            Modal::RenamePlaylist { name, .. } => {
                                ui.label(RichText::new("RENAME PLAYLIST").strong().color(p.foreground));
                                ui.add_space(6.0);
                                let resp = ui.add(crate::gui::TextEdit::singleline(name).hint_text("Playlist name"));
                                if !resp.has_focus() && resp.ctx.memory(|m| m.focused().is_none()) {
                                    resp.request_focus();
                                }
                                text_focus |= resp.has_focus();
                                text_focus |= resp.has_focus();
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    submit = ui.button("RENAME").clicked();
                                    close = ui.button("CANCEL").clicked();
                                });
                            }
                            Modal::Navidrome { url, user, password } => {
                                ui.label(RichText::new("CONFIGURE NAVIDROME").strong().color(p.foreground));
                                ui.label(RichText::new("Credentials are stored by NPLAY with mode 0600 and are never returned to this UI.").small().color(p.muted));
                                ui.add_space(6.0);
                                text_focus |= ui.add(crate::gui::TextEdit::singleline(url).hint_text("https://music.example.org")).has_focus();
                                text_focus |= ui.add(crate::gui::TextEdit::singleline(user).hint_text("Username")).has_focus();
                                text_focus |= ui.add(crate::gui::TextEdit::singleline(password).hint_text("Password").password(true)).has_focus();
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    submit = ui.button("CONNECT").clicked();
                                    close = ui.button("CANCEL").clicked();
                                });
                            }
                            Modal::SpotifyLocalAuth { message } => {
                                ui.label(RichText::new("AUTHORIZE LOCAL SPOTIFY PLAYBACK").strong().color(p.foreground));
                                ui.add_space(4.0);
                                ui.label(RichText::new(message.as_str()).color(p.warning));
                                ui.label(RichText::new("NPLAY opens Spotify's sign-in page in your browser once; its local engine (NIRUSPOT) then keeps the login for later starts, reboots and updates.").small().color(p.muted));
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    submit = ui
                                        .add_enabled(!self.spotify_local_authorizing, crate::gui::Button::new("AUTHORIZE LOCAL PLAYBACK"))
                                        .clicked();
                                    close = ui.button("CLOSE").clicked();
                                });
                            }
                            Modal::AddRadio { name, url } => {
                                ui.label(RichText::new("ADD CUSTOM RADIO").strong().color(p.foreground));
                                ui.add_space(6.0);
                                text_focus |= ui.add(crate::gui::TextEdit::singleline(name).hint_text("Station name")).has_focus();
                                text_focus |= ui.add(crate::gui::TextEdit::singleline(url).hint_text("https://stream.example.org/live.mp3")).has_focus();
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    submit = ui.button("ADD STATION").clicked();
                                    close = ui.button("CANCEL").clicked();
                                });
                            }
                        }
                    });
            });
        self.text_input_active = text_focus;
        // Enter in a one-field dialog (playlist name) submits it.
        let had_field_focus = ctx.memory(|m| m.focus_at_start.is_some());
        if had_field_focus
            && ctx.input(|i| i.key_pressed(Key::Enter))
            && matches!(
                modal,
                Modal::NewPlaylist { .. } | Modal::SaveQueue { .. } | Modal::RenamePlaylist { .. }
            )
        {
            submit = true;
        }
        if close {
            if matches!(modal, Modal::NewPlaylist { .. }) {
                self.pending_new_playlist_tracks.clear();
            }
            self.modal = None;
            return;
        }
        if submit {
            match modal {
                Modal::NewPlaylist { name } => {
                    let name = name.trim().to_string();
                    if name.is_empty() {
                        self.toast("Playlist name is required", true);
                        self.modal = Some(Modal::NewPlaylist { name });
                    } else {
                        self.new_playlist(name);
                    }
                }
                Modal::SaveQueue { name } => {
                    let name = name.trim().to_string();
                    if name.is_empty() {
                        self.toast("Playlist name is required", true);
                        self.modal = Some(Modal::SaveQueue { name });
                    } else {
                        self.request(
                            "queue.save",
                            json!({"name": name}),
                            Some(PendingKind::Generic {
                                label: "Queue saved as playlist".into(),
                                quiet: false,
                            }),
                        );
                        self.request("playlists.list", json!({}), Some(PendingKind::Playlists));
                    }
                }
                Modal::RenamePlaylist { id, name } => {
                    let name = name.trim().to_string();
                    if name.is_empty() {
                        self.toast("Playlist name is required", true);
                        self.modal = Some(Modal::RenamePlaylist { id, name });
                    } else {
                        self.request(
                            "playlists.rename",
                            json!({"id": id, "name": name}),
                            Some(PendingKind::Generic {
                                label: "Playlist renamed".into(),
                                quiet: false,
                            }),
                        );
                        self.request("playlists.list", json!({}), Some(PendingKind::Playlists));
                    }
                }
                Modal::Navidrome {
                    url,
                    user,
                    password,
                } => {
                    self.request(
                        "navidrome.setup",
                        json!({"url": url.trim(), "user": user.trim(), "password": password}),
                        Some(PendingKind::Generic {
                            label: "Navidrome connected".into(),
                            quiet: false,
                        }),
                    );
                    self.load_settings();
                }
                Modal::SpotifyLocalAuth { .. } => {
                    self.authorize_spotify_local();
                    self.modal = None;
                }
                Modal::AddRadio { name, url } => {
                    self.request(
                        "radio.add",
                        json!({"name": name.trim(), "url": url.trim()}),
                        Some(PendingKind::Generic {
                            label: "Radio station saved".into(),
                            quiet: false,
                        }),
                    );
                    self.modal = None;
                }
            }
        } else {
            self.modal = Some(modal);
        }
    }

    fn handle_dropped_files(&mut self, ctx: &Context) {
        let files = ctx.input(|i| i.raw.dropped_files.clone());
        if files.is_empty() || self.backend.is_none() {
            return;
        }
        let mut first = true;
        for (index, file) in files.into_iter().enumerate() {
            let mut path = file.path.clone();
            if path.is_none() {
                if let Some(bytes) = file.bytes.as_ref() {
                    let dir = crate::config::state_home().join("niruamp/drops");
                    let _ = std::fs::create_dir_all(&dir);
                    let name = if file.name.is_empty() {
                        format!("drop-{index}")
                    } else {
                        file.name.clone()
                    };
                    let safe: String = name
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    let target = dir.join(safe);
                    if std::fs::write(&target, bytes).is_ok() {
                        path = Some(target);
                    }
                }
            }
            if let Some(path) = path {
                let title = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Dropped media")
                    .to_string();
                let params = if first {
                    json!({"path": path, "title": title})
                } else {
                    json!({"path": path, "title": title, "queue": true})
                };
                let kind = if first {
                    PendingKind::Play
                } else {
                    PendingKind::Generic {
                        label: "Queued dropped file".into(),
                        quiet: false,
                    }
                };
                self.request("playback.play_external", params, Some(kind));
                first = false;
            } else if !file.name.is_empty() && file.name.starts_with("http") {
                let params = if first {
                    json!({"url": file.name})
                } else {
                    json!({"url": file.name, "queue": true})
                };
                let kind = if first {
                    PendingKind::Play
                } else {
                    PendingKind::Generic {
                        label: "Queued stream".into(),
                        quiet: false,
                    }
                };
                self.request("playback.play_external", params, Some(kind));
                first = false;
            }
        }
        if !first {
            self.toast("Dropped media sent to NPLAY", false);
        }
    }

    fn frame_inputs(&self, ctx: &Context) -> crate::schedule::FrameInputs {
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        crate::schedule::FrameInputs {
            now: Instant::now(),
            hidden: self.hidden_to_tray || minimized || !self.window_visible(),
            playing: self.playback.status == "playing",
            position: self.position_now(),
            loading: self.playback.status == "loading",
            vis_next: self.vis_next(),
            toasts: self.toasts.iter().map(|t| t.created).collect(),
            search_due: self.browser.search_due,
            vis_retry_at: self.vis.retry_at,
            screenshot: self.screenshot_path.is_some(),
        }
    }

    fn draw_screenshot_hook(&mut self, ctx: &Context) {
        let Some(path) = self.screenshot_path.clone() else {
            return;
        };
        let due = self
            .screenshot_at
            .map(|at| Instant::now() >= at)
            .unwrap_or(true);
        if due {
            eprintln!("niruamp: requesting screenshot to {}", path.display());
            ctx.send_viewport_cmd(crate::gui::ViewportCommand::Screenshot(path.clone()));
            self.toast(format!("Screenshot saved to {}", path.display()), false);
            self.screenshot_path = None;
        }
    }
}

impl NiruampApp {
    pub fn update(&mut self, ctx: &Context) {
        self.probe_visibility(ctx);
        if self.debug_fps {
            self.fps_frames += 1;
            if self.fps_start.elapsed() >= Duration::from_secs(5) {
                eprintln!(
                    "niruamp: fps={:.1} messages/s={:.1}",
                    self.fps_frames as f64 / self.fps_start.elapsed().as_secs_f64(),
                    self.debug_messages as f64 / self.fps_start.elapsed().as_secs_f64()
                );
                self.fps_frames = 0;
                self.debug_messages = 0;
                self.fps_start = Instant::now();
            }
        }
        self.drain_backend(ctx);
        self.drain_tray(ctx);
        self.handle_dropped_files(ctx);
        self.handle_keys(ctx);
        self.text_input_active = false;
        self.tick_clock();
        self.advance_visualization();
        self.trace_frame();
        if self.immersive {
            self.draw_immersive(ctx);
        } else {
            self.draw_title_and_body(ctx);
            self.draw_modal(ctx);
            self.draw_toasts(ctx);
            self.draw_screenshot_hook(ctx);
        }
        // Expired toasts are dropped here too: the fullscreen view does not
        // draw them, and a stale toast must not keep asking for frames.
        let now = Instant::now();
        self.toasts
            .retain(|t| now.duration_since(t.created) < crate::schedule::TOAST_LIFETIME);
        // One scheduler, one repaint request per frame.
        let inputs = self.frame_inputs(ctx);
        if let Some(wait) = crate::schedule::next_frame(&inputs) {
            ctx.request_repaint_after(wait);
        }
        if self.tray_pending.is_some() {
            if self.frame_count >= 2 {
                if let Some(tx) = self.tray_pending.take() {
                    match TrayHandle::spawn(tx, self.wake.clone(), &self.theme.palette) {
                        Ok(tray) => {
                            self.tray = Some(tray);
                            self.refresh_tray();
                        }
                        Err(e) => {
                            eprintln!("niruamp: system tray unavailable: {e}");
                            self.tray_error = Some(e);
                        }
                    }
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(30));
            }
        }
        if !self.startup_sound_done {
            self.startup_sound_done = true;
            if self.prefs.startup_sound {
                crate::sound::play_welcome(self.prefs.startup_sound_volume);
            }
        }
    }

    pub fn on_exit(&mut self) {
        if let Some(tray) = self.tray.take() {
            tray.shutdown();
        }
        self.read_hyprland_position();
        self.window_state.save().ok();
        self.prefs.save().ok();
        if self.vis.started || self.vis.requested_start {
            self.stop_visualization();
        }
        if let Some(b) = self.backend.take() {
            b.shutdown(self.prefs.keep_playing);
        }
    }
}

pub(crate) fn decode_artwork(data: &str) -> Result<crate::gui::ColorImage, String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|e| e.to_string())?;
    let image = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
    let image = if image.width() > ARTWORK_MAX_EDGE || image.height() > ARTWORK_MAX_EDGE {
        image.resize(
            ARTWORK_MAX_EDGE,
            ARTWORK_MAX_EDGE,
            image::imageops::FilterType::Triangle,
        )
    } else {
        image
    };
    let rgba = image.to_rgba8();
    Ok(crate::gui::ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

pub(crate) fn save_tab(prefs: &mut Preferences, tab: Tab) {
    prefs.active_tab = tab.key().to_string();
}

/// The authorize prompt for a `service.error`, when NPLAY reports that local
/// Spotify playback is not authorized and can run the authorization itself.
pub(crate) fn local_auth_prompt(caps: &Capabilities, err: &ServiceError) -> Option<Modal> {
    if !(err.is_spotify_local_unauthorized() && caps.spotify_local_authorize) {
        return None;
    }
    let message = if err.message.is_empty() {
        "Local Spotify playback is not authorized yet.".to_string()
    } else {
        err.message.clone()
    };
    Some(Modal::SpotifyLocalAuth { message })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn decodes_small_png_artwork() {
        let image = image::RgbaImage::from_pixel(8, 6, image::Rgba([10, 20, 30, 255]));
        let mut bytes = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        let decoded = decode_artwork(&encoded).unwrap();
        assert_eq!(decoded.size, [8, 6]);
        assert_eq!(decoded.pixel_count(), 48);
    }

    #[test]
    fn artwork_is_downscaled_to_a_small_texture() {
        let image = image::RgbaImage::from_pixel(1024, 768, image::Rgba([1, 2, 3, 255]));
        let mut bytes = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        let decoded = decode_artwork(&encoded).unwrap();
        assert!(decoded.size[0] <= 256 && decoded.size[1] <= 256);
        assert_eq!(decoded.size, [256, 192]);
    }

    #[test]
    fn not_authorized_error_offers_the_authorize_modal() {
        let err: ServiceError = serde_json::from_value(json!({
            "title": "Spotify playback unavailable",
            "message": "Local Spotify playback is not authorized yet · choose Spotify → Local playback → AUTHORIZE",
            "code": "spotify_local_unauthorized"
        }))
        .unwrap();
        let caps = Capabilities {
            spotify_local_authorize: true,
            ..Default::default()
        };
        match local_auth_prompt(&caps, &err) {
            Some(Modal::SpotifyLocalAuth { message }) => {
                assert!(message.starts_with("Local Spotify playback is not authorized yet"))
            }
            _ => panic!("expected the authorize modal"),
        }
        // Without the command (NPLAY <= 1.8.0) there is nothing to offer.
        assert!(local_auth_prompt(&Capabilities::default(), &err).is_none());
        let other: ServiceError =
            serde_json::from_value(json!({"title": "Spotify control unavailable"})).unwrap();
        assert!(local_auth_prompt(&caps, &other).is_none());
    }

    /// A fake NPLAY speaking protocol 1 over a real Unix socket. `mode`:
    /// "stream" (1.8 subscribe + pushed b64 frames), "old" (1.7, polls only),
    /// "broken" (advertises the stream, rejects the method).
    fn fake_nplay(mode: &'static str) -> (std::path::PathBuf, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Write};
        let dir = std::env::temp_dir().join(format!(
            "niruamp-fake-{mode}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("control.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut out = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let mut send = |v: Value| {
                let mut text = serde_json::to_string(&v).unwrap();
                text.push('\n');
                out.write_all(text.as_bytes()).unwrap();
            };
            while {
                line.clear();
                reader.read_line(&mut line).unwrap_or(0) > 0
            } {
                let req: Value = serde_json::from_str(line.trim()).unwrap();
                let id = req["id"].clone();
                match req["method"].as_str().unwrap_or("") {
                    "initialize" => send(json!({"jsonrpc": "2.0", "id": id, "result": {
                        "protocol_version": 1,
                        "capabilities": {
                            "visualization": true,
                            "visualization_stream": mode != "old",
                            "protocol_minor": if mode == "old" { 0 } else { 1 },
                        }
                    }})),
                    "visualization.subscribe" if mode == "stream" => {
                        assert_eq!(req["params"]["encoding"], "b64");
                        send(json!({"jsonrpc": "2.0", "id": id, "result": {"subscribed": true}}));
                        send(json!({"vis": "AAz/", "enc": "b64"}));
                        send(json!({"vis": "AAAA", "enc": "b64"}));
                    }
                    "visualization.data" => send(json!({"jsonrpc": "2.0", "id": id,
                        "result": {"bars": [1, 2, 3]}})),
                    _ => send(json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32601, "message": "Method not found"}})),
                }
            }
        });
        (path, handle)
    }

    fn recv(client: &crate::protocol::Client) -> Incoming {
        client
            .recv_timeout(Duration::from_secs(3))
            .expect("message from fake NPLAY")
    }

    #[test]
    fn fake_nplay_1_8_streams_and_1_7_falls_back_to_polling() {
        use crate::protocol::Client;
        use std::sync::atomic::{AtomicUsize, Ordering};
        // NPLAY 1.8: subscribe, then pushed frames routed as Vis.
        let (path, server) = fake_nplay("stream");
        let (client, snap) = Client::connect(&path).unwrap();
        assert_eq!(
            vis_transport(&snap.capabilities, false),
            VisTransport::Stream
        );
        let id = client
            .send(
                "visualization.subscribe",
                json!({"bars": VIS_BARS, "fps": 30, "encoding": "b64"}),
            )
            .unwrap();
        assert!(matches!(recv(&client), Incoming::Response { id: r, result: Ok(_) } if r == id));
        assert!(matches!(recv(&client), Incoming::Vis(ref b) if b == &vec![0, 12, 255]));
        assert!(matches!(recv(&client), Incoming::Vis(ref b) if b == &vec![0, 0, 0]));
        // The reader thread keeps the socket open; the server thread ends
        // with the test process.
        drop((client, server));

        // NPLAY 1.7: no stream capability, the poll path answers and its
        // quiet response does not wake the UI; a normal one wakes it once.
        let (path, server) = fake_nplay("old");
        let (client, snap) = Client::connect(&path).unwrap();
        assert_eq!(vis_transport(&snap.capabilities, false), VisTransport::Poll);
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = wakes.clone();
        client.set_wake(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        client.rearm_wake();
        client
            .send_quiet("visualization.data", json!({"bars": 3}))
            .unwrap();
        assert!(
            matches!(recv(&client), Incoming::Response { result: Ok(ref v), .. } if v["bars"] == json!([1, 2, 3]))
        );
        assert_eq!(wakes.load(Ordering::SeqCst), 0, "quiet poll must not wake");
        client
            .send("visualization.data", json!({"bars": 3}))
            .unwrap();
        client
            .send("visualization.data", json!({"bars": 3}))
            .unwrap();
        recv(&client);
        recv(&client);
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            1,
            "two messages, one coalesced wake"
        );
        // The reader thread keeps the socket open; the server thread ends
        // with the test process.
        drop((client, server));

        // Advertised but rejected: -32601 selects the poll path.
        let (path, server) = fake_nplay("broken");
        let (client, snap) = Client::connect(&path).unwrap();
        client
            .send("visualization.subscribe", json!({"bars": VIS_BARS}))
            .unwrap();
        let unsupported = matches!(recv(&client), Incoming::Response { result: Err(ref e), .. } if e.code == -32601);
        assert!(unsupported);
        assert_eq!(
            vis_transport(&snap.capabilities, unsupported),
            VisTransport::Poll
        );
        // The reader thread keeps the socket open; the server thread ends
        // with the test process.
        drop((client, server));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn stream_is_chosen_only_when_advertised_with_cava() {
        let mut caps = Capabilities {
            visualization: true,
            ..Default::default()
        };
        assert_eq!(vis_transport(&caps, false), VisTransport::Poll);
        caps.visualization_stream = true;
        assert_eq!(vis_transport(&caps, false), VisTransport::Stream);
        assert_eq!(vis_transport(&caps, true), VisTransport::Poll);
        caps.visualization = false;
        assert_eq!(vis_transport(&caps, false), VisTransport::Poll);
    }

    #[test]
    fn nplay_1_8_capabilities_parse() {
        let caps: Capabilities = serde_json::from_value(serde_json::json!({
            "visualization": true, "protocol_version": 1, "protocol_minor": 1,
            "visualization_stream": true, "visualization_encodings": ["json", "b64"],
            "visualization_max_fps": 30
        }))
        .unwrap();
        assert!(caps.visualization_stream);
        assert_eq!(caps.protocol_minor, 1);
        let old: Capabilities =
            serde_json::from_value(serde_json::json!({"visualization": true})).unwrap();
        assert!(!old.visualization_stream);
        assert_eq!(old.protocol_minor, 0);
    }

    #[test]
    fn artwork_cache_is_bounded_by_count_and_bytes() {
        let edge = ARTWORK_MAX_EDGE as usize;
        let full = edge * edge * 4;
        let mut lru = LruBytes::new(ARTWORK_CACHE_ITEMS, ARTWORK_CACHE_BYTES);
        for i in 0..50 {
            lru.insert(format!("k{i}"), full, i);
        }
        assert_eq!(lru.len(), ARTWORK_CACHE_ITEMS);
        assert!(lru.bytes() <= ARTWORK_CACHE_BYTES);
        assert!(lru.bytes() <= 64 * 1024 * 1024, "assignment bound");
        // Least recently used goes first; a lookup refreshes an entry.
        assert!(lru.get("k42").is_some());
        lru.insert("new".into(), full, 99);
        assert!(lru.contains_key("k42"));
        assert!(!lru.contains_key("k43"));
        // The byte budget wins over the count.
        let mut small = LruBytes::new(100, 10);
        small.insert("a".into(), 6, ());
        small.insert("b".into(), 6, ());
        assert_eq!(small.len(), 1);
        assert!(small.contains_key("b"));
        // Re-inserting a key replaces it instead of double counting.
        small.insert("b".into(), 4, ());
        assert_eq!(small.bytes(), 4);
    }

    #[test]
    fn invalid_artwork_is_reported() {
        assert!(decode_artwork("not base64!!").is_err());
    }
}
