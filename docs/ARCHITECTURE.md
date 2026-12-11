# NIRUAMP architecture

## Boundary

NIRUAMP is a graphical presentation layer. NPLAY is the required playback
engine and owns the authoritative queue, transport, providers, library,
artwork acquisition, listening statistics, notifications and MPRIS. The
frontend never starts mpv, the Spotify engine (niruspot or librespot), a scanner or a statistics pipeline.

The two programs meet at NPLAY's versioned local service (protocol 1, shipped in
NPLAY 1.7.1). See [PROTOCOL.md](PROTOCOL.md).

```
NIRUAMP (Rust, x11rb)                  NPLAY
┌────────────────────┐   Unix socket  ┌─────────────────────────────┐
│ views / app state  │◄──────────────►│ nplay/service (JSON-RPC)    │
│ protocol client    │  snapshot+events│ App / queue / providers     │
│ theme resolver     │                │ mpv IPC · Spotify · SQLite  │
│ artwork decoder    │                │ MPRIS · statistics · CAVA   │
└────────────────────┘                └─────────────────────────────┘
```

One backend session has one queue and one MPRIS owner. A terminal NPLAY and
NIRUAMP can attach to the same service. NPLAY remains fully standalone.

## Rust modules

| Module | Responsibility |
|---|---|
| `main.rs` | Arguments, single-instance claim, backend acquisition, window creation |
| `shell.rs` | Event loop: X events, eventfd wake-ups, frame deadline, damage, viewport commands |
| `x.rs` | X11 window, keyboard map, EWMH requests, clipboard, XDND drops, MIT-SHM present |
| `gui/` | Canvas GUI: egui-shaped layout and widgets, text (ab_glyph), tiny-skia painting |
| `app.rs` | State, commands, event handling, optimistic loading, keyboard, top-level layout, modals/toasts |
| `protocol.rs` | Newline-delimited JSON-RPC client, handshake, reader/writer threads, bounded wakeups |
| `platform.rs` | Socket discovery, `nplay --serve` launch, ownership, instance socket |
| `model.rs` | Typed wire models (tracks, playback, browse/search/settings) |
| `config.rs` | NIRUAMP preferences and window state in XDG directories (0600, atomic) |
| `theme.rs` | NIRUX appearance resolution, builtin/custom themes, font/spacing, watcher |
| `views/deck.rs` | Title strip, artwork, LED clock, spectrum, seek/volume, transport, shade, per skin |
| `skin.rs` | Skins (Classic, Phosphor, Hi-Fi Deck): palette transforms from the theme, cached textures, VU meter, cassette |
| `spectrum.rs` | CAVA levels for display: decibel leveler with a slow reference, gravity fall, peak caps |
| `views/playlist.rs` | Dense rows, playlist/queue panels, context menus |
| `views/browser.rs` | Async search, source sections, landing and result lists |
| `views/settings.rs` | Appearance/playback/source/library/system settings, about |
| `views/common.rs` | Original bevel/inset primitives, vector icons, 7-segment digits, marquee, slider |
| `eq/mod.rs` | Equalizer settings, presets, biquad response, filter-chain config, NPLAY stream matching, the window's client of the helper |
| `eq/host.rs` | `niruamp eq-host`: the detached helper that runs the PipeWire filter-chain and routes NPLAY's streams ([EQ.md](EQ.md)) |
| `views/eq.rs` | The EQ panel: sliders, curve, presets, keys |

## State synchronisation

1. Handshake (`initialize`) returns a full snapshot and validates protocol 1.
2. The client sends `state.subscribe`; the response is another snapshot that
   closes the gap between handshake and subscription.
3. `state.changed` carries a monotonic revision and a full playback/source/
   capability view. Out-of-order or older revisions are ignored.
4. Responses are correlated by request id. Provider calls run in the backend's
   worker threads, never on the UI thread.
5. A lost connection replaces the UI with an actionable dependency screen; Retry
   re-discovers or relaunches NPLAY. The frontend never opens its own player.
6. Playback commands are optimistic only for the requested track/context. A
   success event commits the authoritative state; a backend error requests a
   fresh snapshot and shows the error.

Search and browse requests carry generation numbers and queries. Late responses
for an older query are discarded. Routine state events never move keyboard
selection or steal text focus.

## Rendering and repaint policy

- One attached window contains a custom deck and a panel (playlist, queue,
  browser, settings, about). Attached panels avoid cross-window focus and WM
  policy differences.
- The titlebar is client-drawn for the narrow Winamp strip; dragging uses the
  native move request, and always-on-top uses the viewport window level.
- One frame scheduler (`src/schedule.rs`): every reason to draw without input
  (LED clock on the next whole second, spectrum step, toast fade, search
  debounce, visualizer retry, loading, screenshot) is reduced to one deadline,
  and `update` requests exactly one repaint per frame; the event loop sleeps
  in `poll` until that deadline, an X event or a worker's eventfd wake-up.
- Each frame builds a list of shapes; only the area where it differs from
  the previous frame is painted and sent to the X server (MIT-SHM, or
  `PutImage` without it). A spectrum frame repaints the spectrum, not the
  window.
- Messages from NPLAY wake the UI through the protocol reader, coalesced to one
  wake per frame. The 1.0 `visualization.data` poll response is quiet: the next
  poll frame shows it.
- Idle/paused: no periodic repaint. Input, backend notifications, theme changes
  and instance activation wake the UI. A window hidden to the tray, minimized,
  or (by default) unmapped/fully obscured schedules no frames at all.
- Playing: one clock frame per second. The LED only renders whole seconds;
  position is interpolated locally between authoritative samples
  (`src/clock.rs`: anchored at NPLAY's `sampled_at`, small corrections are
  slewed at most 10 % over up to 2 s; a second or more, a seek, a pause or a
  new track snaps).
- Visualization with NIRUAUVI (`src/auvi.rs`): a reader thread takes every
  frame from the shared service into a short history stamped with capture
  times; the UI samples that history a little behind real time (the
  measured delivery lag plus a margin) on an even repaint clock of up to
  60 fps and glides between frames (niruauvi-core `glide`).
- Visualization: NPLAY 1.8's push stream (`visualization.subscribe`, b64) or,
  with NPLAY 1.7, polls at the same rate; at most 30 fps (Settings: 30/20/15,
  reduced motion 8), levelled by `src/spectrum.rs` (a decibel scale around a slowly
  tracked 85th-percentile reference, soft knee near the top), fast attack,
  gravity fall and peak caps that settle and stop on
  a flat spectrum. The spectrum stops (unsubscribe/stop, so NPLAY stops CAVA)
  when disabled, minimized, in the tray, or when the window cannot be seen:
  `src/visibility.rs` watches Map/Unmap, `_NET_WM_STATE_HIDDEN` and
  VisibilityNotify on its own X connection, blocking in `wait_for_event`.
  No synthetic bars are generated.
- Background threads block instead of polling: the instance socket in
  `accept`, the theme watcher in `poll` on inotify, the X visibility watcher in
  `wait_for_event`, the RPC reader/writer on the socket and channel.
- Lists use `show_rows` virtualization in playlist, queue, browse and grouped
  search results.
- Container rows (album, playlist, folder, programme) are resolved through
  NPLAY's browse commands before Play/Queue/Playlist actions. The frontend never
  sends a container as a track to the service; NPLAY also rejects such rows at
  the playback/queue/playlist boundary.
- Custom controls participate in the focus chain (Tab) and draw a visible focus
  ring; Enter activates the focused control. Rows are selected with Up/Down and
  are deliberately not part of the tab chain.
- Windowshade changes the viewport size and draws a compact 58-point deck.
- A bottom-right grip resizes the undecorated window.
- An optional StatusNotifierItem tray lives on its own D-Bus thread. Menu
  actions cross a bounded channel to the GUI thread; the GUI never blocks on
  D-Bus. Hiding to tray suspends visualization and stops CAVA delivery. The
  framed play icon is generated from the active palette and refreshed on theme
  changes.
- Artwork decoding/downscaling runs in a worker thread to at most 256×256;
  textures live in an LRU bounded by 8 entries and 16 MiB of RGBA. The backend
  artwork cache is bounded separately.

## Appearance resolution

Resolution follows NIRUX:

1. `theme` in `$XDG_CONFIG_HOME/niruwm/config.toml`.
2. `$XDG_CONFIG_HOME/niruwm/themes/NAME.toml` if present (custom theme wins).
3. Otherwise a compiled builtin palette (Noir, Nord, Satie, Carl Larsson,
   Forest Vigil, Blood of Urdr, Root and Stone, Blue Horizon, The Norns, Winter
   Nights).
4. A valid schema-1 `appearance.toml` can override semantic roles and supply
   font size/path, spacing, focus width and reduced-motion. Colour overrides
   are not applied when a custom theme file exists, matching NIRUX precedence.
5. Missing derived roles are computed with contrast-preserving blends. Light
   themes get dark success/warning/error roles; dark themes get light ones.
6. Invalid `appearance.toml` is ignored with a warning. A malformed custom theme
   keeps the previous working appearance. A watcher debounces filesystem changes
   and applies a new valid theme live.

Manual `classic` is the standalone NIRUAMP fallback and deliberately ignores
NIRUX colour overrides.

## Lifecycle and ownership

- Single GUI instance: a private instance socket activates the existing window.
- Backend discovery first. If absent, NIRUAMP launches installed `nplay --serve`
  with an idle-exit boundary. It never downloads dependencies at launch.
- `owned=true` only when this process launched the service. On normal exit an
  owned service receives `service.shutdown` unless keep-playing is enabled.
  Attached services are never stopped by the GUI.
- A service exits on its own when launched with `--idle-exit` and the GUI
  disconnects/crashes, preventing orphaned audio.
- A second service cannot take the endpoint lock and exits without disturbing
  the live socket. Stale sockets are replaced only after ownership checks.
- Minimize-to-tray is best-effort: without a D-Bus SNI host it falls back to a
  normal minimized window. Closing the window quits NIRUAMP; quit is also in the
  tray menu.
- Preferences and window state live in `~/.config/niruamp` and
  `~/.local/state/niruamp`; playback/session/library data remain NPLAY's.

## Security

- Unix socket under the user's private runtime directory; mode 0600; directory
  0700; per-user advisory lock; ownership validation.
- Protocol frames are bounded. Client queues and outstanding requests are
  bounded. Slow clients cannot stall playback.
- Track objects are redacted: no paths, stream URLs, tokens, cover URLs or
  arbitrary metadata. Playback/artwork use bounded backend-track references.
- Artwork is limited to catalogue tracks and capped in size; no arbitrary file
  read or URL fetch is exposed.
- Credentials/OAuth live only in NPLAY's 0600 secrets file and never appear in
  protocol responses, logs or the GUI.

## Welcome sound

The optional welcome sound is a one-shot UI effect, not media. The Ogg Vorbis
asset is embedded in the frontend, written once to the user cache and played by
`pw-play`, `paplay`, `ffplay` or `mpv` for its short duration, at
`startup_sound_volume` percent (35 by default; `paplay` and `mpv` get the cube
root because their volume scale is cubic, so every player sounds the same). It
plays on the first start after login only: `$XDG_RUNTIME_DIR/niruamp/welcome-played`
holds the boot id and `XDG_SESSION_ID` it played in. It never enters NPLAY's
queue, statistics, MPRIS or playback state and can be turned off in Settings.
This avoids introducing a second media engine or a persistent audio helper.

## Skins

A skin is a palette transform plus deck drawing. `Skin::palette` derives the
whole window's palette from the resolved theme: Classic keeps it, Phosphor
builds a green CRT palette whose phosphor is pulled toward a colourful theme
accent (a grey accent leaves it green) with the accent for highlights, and
Hi-Fi Deck uses graphite panels with the theme accent for lamps and a VFD
colour tinted the same way. The deck layout and heights are the same in every
skin; only the display and the housing differ. Textures (brushed metal at the
deck's size, the CRT glass at the tube's size) are generated once and kept in
a small cache; gradients are drawn as whole-pixel bands. Animated parts keep a
constant number of shapes per frame, and `gui::damage_rects` repaints only the
rects that changed, so an idle or paused deck draws nothing.

## Deliberate tradeoffs

- No `.wsz` skins: they would displace theme integration. The built-in skins
  are original and theme-coloured.
- The equalizer is real DSP in PipeWire, not in NPLAY (which has none): a
  filter-chain that only NPLAY's streams are routed through while it is on
  and not flat ([EQ.md](EQ.md)). ReplayGain and seek semantics are those
  NPLAY supports. Disabled states are exposed instead of pretending.
- Local playlists/favorites/ratings reuse NPLAY's SQLite store so terminal and
  GUI remain consistent.
- The visualizer deliberately has an honest unavailable state when CAVA is not
  installed. Resource testing may use a synthetic CAVA harness, clearly labelled.
