# NIRUAMP

Winamp-inspired graphical frontend for NPLAY, written in Rust.

**Status: alpha** · Part of the [NIRUX](https://github.com/nirucon/nirux) suite · [MIT License](LICENSE)

![NIRUAMP, Classic skin](docs/screenshots/main.png)

| Phosphor | Hi-Fi Deck |
|---|---|
| ![Phosphor skin](docs/screenshots/skin-phosphor.png) | ![Hi-Fi Deck skin](docs/screenshots/skin-hifi.png) |

More screenshots: [light theme](docs/screenshots/main-light.png),
[search](docs/screenshots/search.png), [settings](docs/screenshots/settings.png),
[windowshade](docs/screenshots/windowshade.png).

## About

NIRUAMP is the classic, compact player window I missed: a hardware-panel deck,
LED time, spectrum display and a dense playlist, in the spirit of Winamp but
with original vector artwork and live NIRUX theming. Three original skins
(Classic, Phosphor and Hi-Fi Deck) all take their colours from the current
theme. It is not affiliated with Winamp.

**NIRUAMP is a frontend only and cannot run without
[NPLAY](https://github.com/nirucon/nplay).** NPLAY owns playback, queue,
providers, library, statistics, notifications and MPRIS; NIRUAMP talks to
NPLAY's local control service over a private Unix socket. NPLAY remains a
complete standalone terminal player with or without NIRUAMP and NIRUX.

NIRUAMP is a small X11 program: it runs in the NIRUX session (NIRUWM) and,
through XWayland, on Wayland desktops such as Omarchy/Hyprland. Since 0.6 it
draws with its own software canvas (x11rb, tiny-skia, MIT-SHM) instead of
egui and OpenGL: about 8 MB of memory instead of 120 MB, a first frame in
about 15 ms, and no CPU at all while nothing changes.

## Features

- Winamp-style deck: LED clock, seek and volume, transport, shuffle/repeat
  lamps, attached playlist and queue panels, windowshade mode,
  always-on-top, a compact title bar and remembered geometry.
- Three skins, switched with `K`, the skin button or Settings and
  remembered: **Classic** (the hardware panel), **Phosphor** (a green CRT
  operator console with scanlines and a glowing seven-segment clock) and
  **Hi-Fi Deck** (a brushed-metal cassette deck with a tape window, a VFD
  analyser and two analogue VU meters). All three follow the theme's accent
  and foreground, and are drawn in code: no bitmaps from other products.
- Fullscreen visual mode (`F11`): black screen, centred track, artist and
  album, themed CAVA bars and progress.
- With NIRUAUVI installed (NIRUX installs it), the spectrum and the Hi-Fi
  Deck's VU meters come from NIRUAUVI's shared analysis service: one capture
  shared with the lock screen and the other visualisers, real left and right
  levels on the meters with VU ballistics (0 VU at -14 dBFS RMS), and no
  frames at all in silence. `visualization_source = "nplay"` keeps NPLAY's
  CAVA stream. With NIRUAUVI the spectrum is drawn on an even repaint clock
  at up to 60 fps (60/30/20/15 in Settings): every frame is placed by the
  time its audio was captured and the bars glide between them, so they keep
  pace with what is heard (about 10 ms behind at 30 fps in the sync test)
  instead of stepping when frames arrive in bursts. Settings → Smoothing
  (`visualization_smoothing`: `calm`, default, `balanced` or `direct`) sets
  how much the bars are smoothed.
- The LED clock runs from the position NPLAY sampled, at the moment NPLAY
  sampled it (not when the message arrived), and glides to a new position
  of less than a second instead of jumping back and forth on every update;
  a seek, a pause or a new track shows at once. With NPLAY 2.3 and NIRUSPOT
  0.3 the Spotify position is what the local receiver plays.
- Real CAVA visualization at up to 30 fps (30/20/15 in Settings), pushed by
  NPLAY 1.8's visualization stream; it pauses (and NPLAY stops CAVA) while
  the window is hidden, covered, minimized or in the tray. Levels are shown
  on a decibel scale around a slowly adapting reference, so quiet and loud
  masters both fill the display without pinning at the top; bars fall with
  gravity and leave short-lived peak caps. No fake bars: a clear
  "unavailable" state otherwise.
- Async federated search across local music, Navidrome, Sveriges Radio,
  YouTube, Spotify and custom radio, with stale-result protection.
- Browse artists, albums, folders, playlists, favorites, history, radio,
  provider albums/playlists/artists and Spotify devices.
- Queue play/add/remove/drag-reorder/clear/save, local playlists, favorites,
  ratings, custom radio, and drag-and-drop of local media and streams.
  Containers (albums, playlists, folders) always resolve to playable tracks.
- Optional theme-aware tray icon (StatusNotifierItem): minimize to tray,
  menu, middle-click play/pause, scroll for volume.
- Theme **Auto**: follows NIRUX in the NIRUX session and Omarchy elsewhere,
  live; NIRUAMP Classic as the standalone fallback.
- Frugal: one frame scheduler, only the changed part of the window is
  redrawn, nothing at all while idle or hidden, no polling threads; measured
  below and in [docs/VALIDATION.md](docs/VALIDATION.md).
- A short welcome sound on the first start after login, at 35 % by default
  (Settings: off, 20, 35, 50, 75 or 100 %); later starts in the same login
  are silent.
- Session handoff (NIRUX `nirux handoff HOST`, NIRULINK): the song comes
  over at the same second with its queue and volume, and the music on the
  other machine pauses. Needs NPLAY 2.1.
- A 10-band graphic equalizer with a preamp and presets (the **EQ** tab,
  `E`), for everything NPLAY plays: local files, Navidrome, radio, YouTube
  and Spotify through NIRUSPOT. It runs as a PipeWire filter that only
  NPLAY's streams pass through, keeps working after the window closes, and
  costs nothing while it is off or flat. See [Equalizer](#equalizer).

## Requirements

- Linux, x86_64, an X11 display (XWayland on Wayland desktops). Verified on
  Debian 13 with NIRUX; Omarchy 4 (Hyprland) through XWayland.
- **NPLAY 1.7.3 or newer** with its prerequisites (`mpv`, Python 3).
  NPLAY 1.8.0+ is recommended (visualization stream instead of polling, about
  a third of NPLAY's CPU), and 1.8.1+ adds **Settings → Sources → Spotify →
  AUTHORIZE LOCAL**.
- The prebuilt binary is static (musl): no glibc version, GL, EGL or
  xkbcommon libraries are needed. Building from source needs Rust 1.85+.
- Optional: PipeWire 1.0+ with its filter-chain module and WirePlumber 0.5
  (the equalizer), `cava` (visualization), `yt-dlp`, Navidrome
  credentials, Spotify Premium, a StatusNotifierItem tray host. Local
  Spotify playback uses NPLAY's engine NIRUSPOT (NPLAY 2.1.1+; NIRUX and
  NPLAY's installer install it), or a distribution `librespot`.

## Installation

### With NIRUX

NIRUAMP is an optional extra, not part of a normal `nirux install`:

```sh
nirux extras install niruamp
nirux extras update            # later: update selected extras to the pinned version
```

This installs or updates the pinned NPLAY first, then NIRUAMP. In NIRUX,
`nirux manual niruamp` opens the short tour in the NIRUX manual.

### Standalone

Install NPLAY first, then:

```sh
git clone https://github.com/nirucon/niruamp.git
cd niruamp
./install.sh
niruamp
```

The installer refuses to continue when NPLAY is missing or older than 1.7.3
(`NIRUAMP_SKIP_NPLAY_CHECK=1` skips that, for packaging experiments only). It
downloads the published x86_64 release binary when possible and builds with
cargo otherwise, then installs `~/.local/bin/niruamp`, a desktop entry and an
icon. The downloaded binary is checked against the release's `SHA256SUMS`.

```sh
./install.sh --prebuilt  # only the published, verified binary
./install.sh --source    # always build with cargo (also --build)
```

Manual install of the release binary:

```sh
sha256sum -c --ignore-missing SHA256SUMS
install -m755 niruamp ~/.local/bin/niruamp
```

On Omarchy/Arch the steps are the same; see [docs/WAYLAND.md](docs/WAYLAND.md).

## Usage

```sh
niruamp                  # start, or activate the running window
niruamp --class NAME     # another WM_CLASS (default: niruamp)
niruamp --version
niruamp --help
niruamp eq-apply         # apply the equalizer saved in config.toml
```

NIRUAMP connects to `$XDG_RUNTIME_DIR/nplay/control.sock` and starts the
installed `nplay --serve` itself when no compatible service is running. A GUI
never stops a service it did not start; a service it started stops on normal
exit unless **Keep playing after GUI exit** is on (applies to the next service
launch). You can also run the backend by hand:

```sh
nplay --serve
nplay --serve --service-socket /path/to/socket --idle-exit 25
```

| Key | Action |
|---|---|
| `Space` | Play / pause |
| `N` / `P` | Next / previous |
| `S` | Stop |
| `Left` / `Right` | Seek 5 s (`Shift`: 30 s) |
| `+` / `-` / `M` | Volume / mute |
| `R` / `H` | Repeat / shuffle |
| `V` | Visualization on / off |
| `E` | Equalizer panel (again: back to the playlist) |
| `K` | Next skin (Classic, Phosphor, Hi-Fi Deck) |
| `/` or `Ctrl+F` | Search |
| `B` | Browse |
| `F` | Favorite the current track |
| `1` … `5` | Playlist / queue / browse / settings / about |
| `W` / `T` | Windowshade / always-on-top |
| `F11` | Fullscreen visual mode (`Esc` or `F11` leaves it) |
| `Tab` / `Shift+Tab`, `Enter` | Move focus, activate the focused control |
| `Up` / `Down` | Move selection |
| `Alt+Up` / `Alt+Down` | Reorder the queue |
| `Delete` | Remove the selected queue item |
| `Esc` | Back / leave a text field |

In the EQ panel, `Left` / `Right` pick a slider (preamp or band), `Up` /
`Down` change it by 1 dB (`PageUp` / `PageDown` by 3 dB), `Delete` sets it to
0 dB, `Shift+Delete` sets everything flat and `O` switches the EQ on or off.
Drag a slider, scroll on it, or double-click it to reset it.

Shortcuts never steal typing from text fields. Right-click a track for queue,
playlist, favorite and detail actions. Drag local media onto the window to
play it; extra files are queued. Minimize hides to the tray when a tray host
exists; left-click the tray icon to restore.

## Equalizer

The **EQ** tab (`E`) has ten bands at 31, 62, 125, 250, 500 Hz, 1, 2, 4, 8
and 16 kHz (peaking filters, Q 1.4, -12 to +12 dB), a preamp (-12 to +6 dB),
presets (Flat, Bass boost, Treble boost, Vocal, Loudness, Rock, Electronic,
Classical), **AUTO GAIN** (lowers the preamp so the strongest boost stays
under 0 dB and cannot clip), **FLAT** and an on/off switch. The curve above
the sliders is the real response of the filters.

How it works, in short: NPLAY has no equalizer, so NIRUAMP equalizes in
PipeWire. While the EQ is on and not flat, a small helper (`niruamp
eq-host`, started by NIRUAMP) runs a PipeWire filter-chain sink called
**NIRUAMP EQ** whose output follows your default output device, and points
NPLAY's playback streams (its mpv players and NIRUSPOT) at it. Other
applications are never moved. Gains change live, without dropouts. When the
EQ is switched off or set flat, the streams go back to where they were and
the filter stops: nothing is loaded and the audio path is bit for bit the
one without NIRUAMP. The helper keeps running when the window closes, so the
EQ stays on while NPLAY plays; NIRUAMP applies the saved EQ again when it
starts (for example after a login).

It needs PipeWire with the filter-chain module (part of PipeWire) and
WirePlumber 0.5. Without them the EQ panel says what is missing and nothing
else happens. Limits: only NPLAY's own players are equalized (the Spotify
desktop app or a browser are not), and while the EQ runs NPLAY's music goes
to the default output device, even if you had sent NPLAY to another device
(that choice comes back when the EQ is switched off). Details, tests and
measurements: [docs/EQ.md](docs/EQ.md).

## Configuration

Settings are changed in the app (`4` or the settings tab) and saved to
`~/.config/niruamp/config.toml`: theme, skin, scale, always-on-top, keep
playing, visualization on/off and frame rate, pausing the hidden
visualization, the welcome sound and its level, tray, reduced motion,
remaining time, the equalizer (`[eq]`: `enabled`, `preamp`, `bands`,
`preset`), and the `nplay_bin` to start (the NPLAY executable, default
`nplay`). [config.example.toml](config.example.toml) lists every key with
its default.

| Key | Default | Meaning |
|---|---|---|
| `skin` | `"classic"` | `classic`, `phosphor` or `hifi` |
| `startup_sound` | `true` | Play the welcome sound on the first start after login |
| `startup_sound_volume` | `35` | Its level, percent of full scale (1 to 100) |

The welcome sound remembers that it has played in
`$XDG_RUNTIME_DIR/niruamp/welcome-played`, which goes away at logout. It is
played by `pw-play`, `paplay`, `ffplay` or `mpv`, whichever is found first,
at the same loudness in each (`paplay` and `mpv` use a cubic volume scale and
get the matching value).

With **Theme → Auto** the palette comes from NIRUX (`~/.config/niruwm/config.toml`,
custom `~/.config/niruwm/themes/NAME.toml`, `appearance.toml` overrides) or,
outside the NIRUX session, the current Omarchy theme. The full resolution
order is in [docs/WAYLAND.md](docs/WAYLAND.md#theme-resolution).

Fonts: with Nirufont installed (NIRUX installs it), the text is drawn in
Nirufont Sans and Nirufont Mono and the transport, EQ, playlist and window
buttons use the Nirufont icons (Solid for the transport and for an active
button). Without Nirufont the embedded Ubuntu Light and Hack faces and the
icons drawn in code are used, as before. A NIRUX `font_path` in
`appearance.toml` still wins for the text; icons it lacks then come from
Nirufont Icons when installed.

Environment variables:

| Variable | Effect |
|---|---|
| `NPLAY_SERVICE_SOCKET=PATH` | Connect to an existing NPLAY control socket |
| `NPLAY_DEV_PATH=/path/to/nplay` | Use an NPLAY source checkout instead of the installed one |
| `NIRUAMP_SKIP_STARTUP_SOUND` | Never play the welcome sound (any value) |
| `NIRUAMP_DEBUG_FPS` | Print frames/s, NPLAY messages/s and repainted pixels every 5 s |
| `NIRUAMP_TIMING` | Print the time to the first frame |
| `NIRUAMP_SCREENSHOT=PATH` | Save a PNG of the window (`NIRUAMP_SCREENSHOT_DELAY` seconds after start) |
| `NIRUAMP_NO_SHM` | Present with `PutImage` instead of MIT-SHM |
| `NIRUAMP_NO_NIRUFONT` | Ignore an installed Nirufont: embedded fonts and drawn icons (any value) |

## Files and paths

| Path | Purpose |
|---|---|
| `~/.local/bin/niruamp` | The binary |
| `~/.local/share/applications/niruamp.desktop` | Desktop entry |
| `~/.local/share/icons/hicolor/scalable/apps/niruamp.svg` | Icon |
| `~/.config/niruamp/config.toml` | Preferences |
| `~/.local/state/niruamp/window.toml` | Window geometry and state |
| `$XDG_RUNTIME_DIR/niruamp/welcome-played` | The welcome sound has played in this login |
| `$XDG_RUNTIME_DIR/niruamp/eq.sock`, `eq.lock`, `eq-filter.conf` | The equalizer helper's socket, lock and filter configuration |
| `~/.local/state/niruamp/eq-host.log` | The equalizer helper's log |
| `$XDG_RUNTIME_DIR/nplay/control.sock` | NPLAY control service socket |

Navidrome and Spotify credentials stay in NPLAY's `0600` secrets file; NIRUAMP
never reads or displays them.

## Troubleshooting

- **"NPLAY is missing or too old".** Install or update NPLAY (1.7.3+); with
  NIRUX, `nirux extras install niruamp` does it for you.
- **No spectrum.** Install `niruauvi` (or `cava`). Visualization depends on what CAVA can
  capture from your audio setup; live radio and YouTube depend on that too.
- **"EQ unavailable".** The message names the cause: PipeWire tools or the
  filter-chain module missing, or WirePlumber not running. The helper's log
  is `~/.local/state/niruamp/eq-host.log`.
- **No tray icon.** Tray support needs a StatusNotifierItem host; without one,
  minimize gives a normal minimized window.
- **Position or always-on-top is not kept on a Wayland desktop.** NIRUAMP
  runs through XWayland there; Hyprland is asked directly (floating rule,
  pin, tray workspace), other compositors decide placement themselves.
  Details in [docs/WAYLAND.md](docs/WAYLAND.md).

Known limits:

- The equalizer covers NPLAY's players only (mpv and NIRUSPOT), not the
  Spotify desktop app or other programs. No `.wsz` skins: the three built-in
  skins are drawn in code.
- Without NIRUAUVI, CAVA's output is mono, so the Hi-Fi Deck's two VU meters
  show the low and high halves of the spectrum, not left and right.
- Live radio cannot seek; some source-specific operations are backend limits
  and show as disabled.

## Performance

Measured on othala in a private Xvfb with a sandboxed NPLAY 1.8.2 (fake mpv
and CAVA harness, 30 fps spectrum), `tests/xvfb.sh` and a sampling script:

| | 0.5.2 (egui, OpenGL) | 0.6.0 (x11rb canvas) |
|---|---|---|
| Window shown after start | 118 ms | 28 ms (first frame 13 to 17 ms) |
| Memory (RSS) | 120 MB | 8 MB |
| Threads | 33 | 6 (8 with the tray) |
| CPU, stopped or paused without spectrum | 0 % | 0 % |
| CPU, playing with the spectrum | 305 % (llvmpipe in Xvfb) | 2 to 3 % |
| CPU, window on another workspace | 0 % | 0 % |

On real hardware 0.5.2 measured 124 MB, about 85 MB of it GL mappings.

0.7.0 per skin, measured in a private Xvfb with NPLAY 2.0.1 and real CAVA
fed by a test track (30 fps spectrum, one core):

| | Classic | Phosphor | Hi-Fi Deck |
|---|---|---|---|
| CPU, playing with the spectrum | 3.6 to 3.9 % (0.6.0: 3.9 to 4.0 %) | 5.8 % | 7.5 % |
| CPU, paused, silent or hidden | 0 % | 0 % | 0 % |
| Memory (RSS) | 11 MB | 11 MB | 13 MB |

Only the parts that moved are repainted (the bars, the needles, the reels);
the skin textures are generated once per size.

## Uninstall

With NIRUX: `nirux extras uninstall niruamp` runs the uninstaller below from the pinned release (add `--purge` to pass it on).

```sh
./uninstall.sh          # keeps NIRUAMP preferences and all NPLAY data
./uninstall.sh --purge  # also removes ~/.config/niruamp and ~/.local/state/niruamp
```

NPLAY is never modified by the uninstaller.

## Building from source

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release --locked
sh tests/xvfb.sh target/release/niruamp   # end-to-end in a private Xvfb (needs NPLAY)
```

NPLAY's service and regression tests live in the NPLAY repository
(`python3 -m unittest discover -s tests -v`). Layout:

- `src/main.rs`, `src/shell.rs`: start-up and the event loop (X events, an
  eventfd for worker threads and the frame deadline in one `poll`)
- `src/x.rs`: the X11 window, EWMH requests, clipboard, file drops, MIT-SHM
- `src/gui/`: the canvas GUI (layout, widgets, text, damage-tracked painting)
- `src/app.rs`: application state, commands, lifecycle, keyboard, layout
- `src/protocol.rs`: JSON-RPC client, framing, reconnect-safe event stream
- `src/platform.rs`: backend discovery/spawn, ownership, single instance
- `src/theme.rs`: NIRUX and Omarchy appearance, watcher
- `src/hyprland.rs`, `src/omarchy.rs`: Hyprland and Omarchy integration
- `src/views/`: deck, playlist/queue, browser, settings, immersive mode

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/PROTOCOL.md](docs/PROTOCOL.md),
[docs/TESTING.md](docs/TESTING.md) (fake mpv/CAVA harness, Xvfb screenshots)
and [docs/VALIDATION.md](docs/VALIDATION.md) (what was and was not live-tested,
CPU/RSS measurements). Release history: [CHANGELOG.md](CHANGELOG.md).

## Status, disclaimer and how it's made

**Status: alpha.** It installs, runs and is integrated on NIRUX (X11) and on Omarchy/Hyprland (through XWayland), but it is young: live playback with real accounts and providers has been tested less than the automated harness, and some features (EQ, skins) are deliberately missing.

NIRUX and every niru* project are made by me, Nicklas Rudolfsson
([@nirucon](https://github.com/nirucon)), for me. They are tailored to my own
needs, preferences and workflows, on my own machines. If they fit yours too,
that's a nice bonus.

- **Free and open source.** Anyone is free to use, study, change and share
  it under the [MIT License](LICENSE).
- **No guarantees.** There is no warranty of any kind. Use it at your own
  risk, read what you install and keep backups of anything that matters.
- **How it's made.** Some of these projects I built from scratch by hand. In
  more recent releases I have used Claude, Anthropic's AI, to do much of the
  heavy lifting under my direction: I decide what to build and how it should
  behave, and I test it on my own machines. It saves me a lot of time, and
  the result is quite OK.
- **Alpha, beta, dev, and maybe forever.** Most things here are alpha, beta
  or dev, and may stay that way. Maybe one day there will be a real stable
  release, but given how fast development moves, and how I am as a person,
  maybe never :)

| Label | Meaning |
|---|---|
| dev | Under active construction; may not build, install or work yet. |
| alpha | Works on my machines, but incomplete or rough; expect breaking changes. |
| beta | In daily use on my machines and mostly complete; rough edges remain. |

## License

MIT License, see [LICENSE](LICENSE). Copyright (c) 2026 Nicklas Rudolfsson.
Original artwork and icons are drawn in code; with Nirufont installed the
icons come from Nirufont Icons (SIL Open Font License, part of NIRUX).
