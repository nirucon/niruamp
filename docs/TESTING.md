# Testing NIRUAMP

## Automated suites

```sh
# Frontend
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release --locked

# The equalizer in a private PipeWire + WirePlumber (null sink, no devices)
tests/eq-null-sink.sh target/release/niruamp

# Backend (NPLAY repository)
python3 -m compileall -q nplay
python3 -m unittest discover -s tests -v
```

The Rust suite covers wire-model invariants, time formatting, PNG artwork
decoding, standalone/builtin/custom/sparse appearance resolution, light-theme
contrast derivation, malformed appearance recovery, malformed custom-theme
rejection and live debounced theme reload (inotify), plus (0.4.0) the frame
scheduler deadlines, spectrum easing settling, pushed `vis` frame parsing
(json/b64), transport selection against a fake NPLAY on a real Unix socket
(1.8 stream, 1.7 poll, stream advertised but rejected) with quiet/coalesced
wakes, X11 visibility transitions (and a real unmap when `DISPLAY` points at an
X server, e.g. Xvfb), the blocking single-instance listener, preference
defaults and the artwork LRU bounds, plus (0.5.2) the NPLAY 1.8.1 Spotify
local-authorization capabilities and `service.error` parsing, and the
not-authorized error → AUTHORIZE dialog decision (hidden without the
capability).

Energy: run with `NIRUAMP_DEBUG_FPS=1` to print frames/s, NPLAY messages/s and
the repainted pixels and paint time per frame every 5 s; `scripts/measure.py`
samples CPU and RSS.

Spectrum levels (0.7): `src/spectrum.rs` has unit tests for the leveler (quiet
and loud material reach the same typical height, loud frames are compressed
below the top, silence keeps the reference) and the gravity/peak-cap bars
(accelerating fall, cap hold, settling). An ignored test prints the before/after
height percentiles for raw CAVA captures (32 bars, 8-bit):

```sh
NIRUAMP_VIS_CAPTURES="/abs/quiet.cava /abs/loud.cava" \
  cargo test spectrum_report -- --ignored --nocapture
```

Captures can be made without an audio server: run `cava` with NPLAY's
configuration plus `[input] method = fifo` and feed it a track with
`ffmpeg -re -i TRACK -f s16le -ac 2 -ar 44100 - > FIFO`.

The NPLAY suite (1.7.1+) covers the existing player/providers/statistics/theme tests plus
the control service: handshake and capability discovery, protocol rejection,
snapshot/event ordering, bulk queueing, playlists, external queueing, artwork
redaction, invalid/oversized frames, socket/directory permissions, second
service behaviour, graceful shutdown, idle exit, and local playback through the
real NPLAY `Player` code with a deterministic mpv IPC harness.

## End-to-end test (0.6)

```sh
sh tests/xvfb.sh target/release/niruamp [NPLAY-COMMAND]
```

Starts a private Xvfb (display `NIRUAMP_TEST_DISPLAY`, default 64), a
sandboxed NPLAY service with offline sources only, `tools/fake-mpv` and
`tools/fake-cava`, and checks: first frame under 1 s, memory under 20 MB, no
idle CPU, Space/N/+/- through NPLAY's state, right-click → Add to queue,
Delete in the queue, windowshade height, search and Enter, a settings check
box saved to `config.toml`, dragging the title strip, no CPU while unmapped,
and the close button. CI runs it against NPLAY 1.8.2 from source.

## Deterministic transport harness

`tools/fake-mpv` implements the subset of mpv JSON IPC NPLAY uses. It does not
decode audio and is not a player. It exercises the real NPLAY
`MpvStartCoordinator`/`Player` boundary and lets CI verify `loading → playing →
paused → seek → stopped`, position advancement and UI state without audio
hardware.

```sh
mkdir -p /tmp/niruamp-test-bin
ln -sf "$PWD/tools/fake-mpv" /tmp/niruamp-test-bin/mpv
PATH=/tmp/niruamp-test-bin:$PATH NPLAY_DEV_PATH=/path/to/nplay niruamp
```

Run the backend playback integration test alone:

```sh
# from the NPLAY checkout
python3 -m unittest tests.test_service.ServiceTests.test_local_playback_through_real_mpv_boundary_with_fake_ipc -v
```

`tools/fake-cava` is a synthetic bar-output harness used **only** to measure the
cost of the visualization drawing/polling path. It is not audio capture and its
output must not be presented as real CAVA visualization.

### Local Spotify authorization (0.5.2 + NPLAY 1.8.1)

NPLAY ships `tools/fake-librespot` (records its argv, prints a consent URL with
`--enable-oauth` and then caches a fake `credentials.json`). With it on a
private PATH, a recording `$BROWSER` and temporary HOME/XDG directories, the
Settings → Sources → Spotify → Local playback row can be exercised under Xvfb
without a Spotify account: "not authorized" → AUTHORIZE LOCAL → "authorizing ·
complete it in your browser" → toasts → "authorized" / REAUTHORIZE LOCAL; the
fake receiver was started with `--enable-oauth`, the URL reached `$BROWSER`,
and the receiver stopped with the service's idle exit after NIRUAMP closed.
The NPLAY suite (`tests/test_librespot_lifecycle.py`) covers the backend side.

## Manual desktop checks

```sh
# Build/run under Xvfb when no desktop session is available.
sudo apt-get install -y xvfb xdotool ffmpeg   # CI/dev machine
Xvfb :98 -screen 0 1280x900x24 &
DISPLAY=:98 NPLAY_DEV_PATH=/path/to/nplay target/release/niruamp
```

Useful checks:

1. Launch from the installed desktop entry (or `~/.local/bin/niruamp`).
2. Search `/`, type a query, verify results appear asynchronously and late
   responses do not replace a newer query.
3. Queue a group, switch to Queue, remove/move/reorder and clear.
4. Right-click a track and add it to a playlist; create/rename/delete playlists.
5. Toggle windowshade (`W`), always-on-top (`T`), resize and restart to verify
   geometry persistence.
6. Change the NIRUX theme in `~/.config/niruwm/config.toml` while running;
   verify live apply. Repeat with a sparse custom theme, malformed
   `appearance.toml`, and the standalone `classic` setting.
7. Press Tab repeatedly; verify a visible focus ring, then Enter activates the
   focused control. Typing in search must not trigger transport shortcuts.
8. In Queue, drag a row to another position and verify the order changes through
   `queue.reorder`.
9. Browse Local → Albums, right-click an album and exercise Play album, Play
   album next, Add album to queue, Open album, Add album to playlist and New
   playlist. The queue/context/playlist must contain the album's tracks, never
   the album row itself. Repeat for an artist (Open only), a playlist/folder/
   programme, and a Spotify device (Connect only).
10. Drag the bottom-right resize grip and verify the undecorated window resizes.
11. Minimize to the tray (NIRUX/NIRUBAR SNI host), restore by clicking the icon,
    and exercise play/pause, next/previous and quit from the tray menu. Without a
    tray host, minimize must fall back to a normal minimized window. Change the
    NIRUX theme and verify the tray icon colours follow it.
12. Log in, launch with the welcome sound on and verify one short, quiet sound
    (35 %); quit and launch again and verify silence until the next login.
    Settings → Appearance → Welcome sound → Off silences it; TRY previews the
    chosen level.
13. Press `K` three times: Classic, Phosphor, Hi-Fi Deck and back; restart and
    verify the skin is kept. Change the NIRUX theme and verify all three skins
    follow its accent.
7. Stop NPLAY (`kill` the service) and verify the connection-lost screen;
   press Retry and verify a fresh service connects.
8. Launch `niruamp` a second time; verify the first window is activated and no
   second audio engine starts.
9. Drag a local media file/stream URL onto the window; verify it plays/queues.
10. Test at 800×600, 1366×768, 1920×1080 and a scaled display; confirm no
    clipped controls. The window is clamped once at startup to the monitor work
    area with a small margin.

Screenshots can be captured by the running release build:

```sh
NIRUAMP_SCREENSHOT=/tmp/niruamp.png NIRUAMP_SCREENSHOT_DELAY=3 \
  target/release/niruamp
```

`NIRUAMP_SCREENSHOT_DELAY` is a development aid; the screenshot request is
saved as PNG from the canvas.

## Lifecycle matrix

| Scenario | Expected | Automated / manual coverage |
|---|---|---|
| Backend absent, installed `nplay` | Launch compatible service, connect | Covered by service tests and release UI run |
| Backend absent, `nplay` missing | Graphical dependency screen with remedy | Covered manually; screenshot in validation report |
| Backend present | Attach without spawning another engine | Covered by second-service test |
| GUI start/exit | Preferences/geometry saved; owned service stopped unless keep-playing | Manual GUI exit; service shutdown test |
| GUI crash | Owned service exits after `--idle-exit` | Service idle-exit test |
| Backend crash/restart | Actionable error; Retry reconnects | Manual kill/Retry; service tests |
| Two GUI launches | Second activates first; one player | Manual; single-instance socket |
| Minimize to tray / restore | Window hidden, SNI item active, Activate restores | Local D-Bus: SNI name registered, hide + Activate/show verified |
| No tray host | Normal minimized window | Code fallback; pending real desktop check |
| Terminal NPLAY alone | Fully standalone | Full NPLAY suite passes without Rust/GUI |
| Terminal + GUI simultaneously | One authoritative state via the service | Protocol design; terminal attach is a documented supported client |
| Slow/dead client | Bounded queues; playback unaffected | Service queue/outstanding bounds; no playback stall test under load yet |
| Stale socket | Replaced after lock/ownership check | Service test for live endpoint; stale path handled in code |

## Resource measurement

```sh
scripts/measure.py 45 <frontend-pid> <backend-pid> [<helper-pid>...]
```

The script samples `/proc/PID/stat` for CPU ticks and `/proc/PID/status` for
peak RSS. Measure a sustained interval, not one sample. On the validation host
the display was Xvfb with llvmpipe software rendering; hardware GPU cost will be
lower. CAVA/mpv harnesses are called out explicitly in the report.

## Not covered by automation

- Real NIRUBAR tray icon/menu rendering (SNI registration and Activate were
  verified under a local D-Bus session; visual tray/menu testing is pending a
  NIRUX desktop).
- Real mpv audio output, real CAVA audio capture, PulseAudio/PipeWire sessions.
- Live Navidrome, Sveriges Radio, YouTube, Spotify and custom stream accounts.
- A real NIRUX/NIRUWM session, mixed-DPI monitors, WM tiling rules or tray
  behaviour (there is no tray icon).
- Actual desktop-entry activation by a desktop environment; the installed
  entry and release binary were verified separately.

These are stated as not live-verified rather than claimed as passing.
