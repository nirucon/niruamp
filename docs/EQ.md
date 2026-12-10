# The NIRUAMP equalizer

NIRUAMP 0.9 has a 10-band graphic equalizer with a preamp for everything
NPLAY plays: local files, Navidrome, radio and YouTube (all played by mpv)
and Spotify (played by NPLAY's engine NIRUSPOT). NPLAY itself has no
equalizer and is not changed: NIRUAMP equalizes at the PipeWire layer.

## What it does

| | |
|---|---|
| Bands | 31, 62, 125, 250, 500 Hz, 1, 2, 4, 8, 16 kHz; peaking biquads, Q 1.4, -12 to +12 dB |
| Preamp | -12 to +6 dB, a plain gain before the bands |
| Presets | Flat, Bass boost, Treble boost, Vocal, Loudness, Rock, Electronic, Classical (each with a preamp that keeps its peak within 1 dB of full scale) |
| AUTO GAIN | Sets the preamp to minus the highest point of the curve, so boosts cannot clip |
| Default | Off and flat: nothing is loaded, nothing is routed |
| Saved in | `~/.config/niruamp/config.toml`, table `[eq]` (`enabled`, `preamp`, `bands`, `preset`) |

The panel is the **EQ** tab (`E`). Mouse: drag a slider, scroll on it, or
double-click it to reset it. Keys: `Left` / `Right` pick the slider, `Up` /
`Down` 1 dB, `PageUp` / `PageDown` 3 dB, `Delete` sets the slider to 0 dB,
`Shift+Delete` sets everything flat, `O` switches the EQ on or off. The curve
above the sliders is computed with the same biquad formula PipeWire uses.

## How it works

```
NPLAY's mpv / NIRUSPOT --> NIRUAMP EQ (filter-chain sink) --> default sink --> speakers
other applications --------------------------------------> default sink
```

1. **Only while needed.** The EQ is *active* when it is switched on and at
   least one gain (bands or preamp) is not 0 dB. Only then does anything
   run. Off or flat means no process, no PipeWire node, no routing: the audio
   path is exactly the one without NIRUAMP.
2. **The helper.** When the EQ becomes active, NIRUAMP starts `niruamp
   eq-host` (the same binary) in its own session. One instance per user: it
   takes a lock (`$XDG_RUNTIME_DIR/niruamp/eq.lock`) and listens on
   `$XDG_RUNTIME_DIR/niruamp/eq.sock` (mode 0600). The window sends it the
   EQ settings as one JSON line and gets the state back (active, how many
   NPLAY streams pass through it, or an error). The helper outlives the
   window, so the EQ keeps working while NPLAY plays with NIRUAMP closed.
   When NIRUAMP starts it applies the saved EQ again, which starts the
   helper after a login. `niruamp eq-apply` does the same from a script.
3. **The filter.** The helper writes `$XDG_RUNTIME_DIR/niruamp/eq-filter.conf`
   and runs `pipewire -c` on it: `libpipewire-module-filter-chain` with a
   builtin `linear` node (the preamp) and ten builtin `bq_peaking` biquads in
   a chain, duplicated per channel (stereo). Its capture side is a virtual
   sink, node name `niruamp_eq`, description "NIRUAMP EQ", with session
   priority 1 so it never becomes the default sink. Its playback side
   (`niruamp_eq.output`, passive) has no target, so WirePlumber links it to
   the default sink and moves it when the default changes, for example when
   headphones are plugged in.
4. **Finding NPLAY's streams.** The helper runs `pw-dump --monitor` and
   reads its output with a blocking read: it is woken only when the graph
   changes. A playback stream (`Stream/Output/Audio`) is NPLAY's when
   - it carries the property `nplay.stream = true` (on the node or its
     client). NPLAY 2.2.1 and newer tags every player it starts: mpv,
     NIRUSPOT and librespot get `PIPEWIRE_PROPS='{ nplay.stream = true }'`
     (PipeWire's native API, merged into a value the user set) and
     `PULSE_PROP_nplay.stream=true` (Pulse clients) in their environment,
     and mpv names its stream `NPLAY` (`--audio-client-name`). This is the
     reliable way: no `/proc` lookups, and it works whatever process starts
     the player. For older NPLAY releases the helper falls back to the next
     two rules:
   - its `application.name` starts with `NPLAY` (NIRUSPOT and librespot
     started by NPLAY name their stream "NPLAY · Spotify"), or
   - its process (`application.process.id` of the node or of its client,
     else the client's `pipewire.sec.pid`) is `mpv`, `niruspot` or
     `librespot` and has a process called `nplay` among its ancestors in
     `/proc` (NPLAY starts its players as its own children).

   Everything else, including an mpv started from a terminal, is left alone.
   A stream whose application chose a device in its own properties
   (`target.object` or `node.target` on the node) is left alone too.
5. **Routing.** The helper sets `target.object` for each NPLAY stream in
   WirePlumber's `default` metadata (`pw-metadata -n default ID
   target.object niruamp_eq Spa:String`); WirePlumber relinks the stream to
   the EQ sink. The value is the sink's *name* on purpose: WirePlumber's
   state-stream script remembers a moved stream's target per media role,
   but only when the value is a serial. With the name nothing is stored, so
   other players with the same role (`media.role` Music) are never pulled
   into the EQ, and WirePlumber's state file never names `niruamp_eq`. If
   the stream already had a target (a device the user chose, for example
   with pavucontrol), the helper remembers it and puts it back afterwards.
6. **Live gains.** A change is one `pw-cli set-param <niruamp_eq id> Props
   '{ params = [ "pre:Mult" … "b0:Gain" … "b9:Gain" … ] }'`. The filter's
   control ports change in place: no restart, no relinking, no dropout. The
   window coalesces changes while a slider is dragged and saves
   `config.toml` when the drag ends.
7. **Back to flat.** When the EQ is switched off or set flat, the helper
   first restores each stream's metadata (deletes `target.object`, or puts
   the earlier value back), so the streams go back to the default sink or
   the device they had; then it stops the filter and exits. It answers the
   window only after the streams are back.
8. **No orphans.** The filter and `pw-dump` are started with
   `PR_SET_PDEATHSIG` (SIGTERM), so they die with the helper even when it is
   killed with SIGKILL. WirePlumber then falls back to the default sink for
   the streams (their metadata still names a sink that is gone). SIGTERM,
   SIGINT and SIGHUP restore the streams before exiting. A new helper
   removes a stale socket and starts normally.
9. **Zero wakeups while idle.** All helper threads block: on the graph pipe,
   on the socket, in `sigwait`, and in `waitpid` for the filter. There is no
   timer or polling loop. With nothing playing, the filter's graph is
   suspended by WirePlumber and the filter process sleeps as well.

## Requirements

- PipeWire 1.0 or newer (tested with 1.4.2) with
  `libpipewire-module-filter-chain` and its builtin plugin, which ship with
  PipeWire itself (Debian: `pipewire`; Arch and Void: `pipewire`).
- WirePlumber 0.5 (tested with 0.5.8). WirePlumber 0.4 uses other metadata
  keys and is not supported.
- `pipewire`, `pw-dump`, `pw-cli` and `pw-metadata` in `PATH` (all part of
  PipeWire's tools; `pactl` is not needed).

If something is missing, the EQ panel shows "EQ unavailable" with the cause
(missing tools, WirePlumber not running, the filter-chain module not loading)
and nothing else happens. The helper's log is
`~/.local/state/niruamp/eq-host.log`.

## Limits

- Only NPLAY's players are equalized: mpv started by NPLAY and NIRUSPOT (or
  librespot) started by NPLAY. The Spotify desktop app, a browser and other
  players are not (they are never moved, by design).
- While the EQ is active, NPLAY's music plays on the default output device.
  If NPLAY's stream had been sent to another device, that device is used
  again when the EQ is switched off, but not while it is on.
- A new stream starts on its normal sink and is moved within a few
  milliseconds of appearing; NPLAY starts mpv paused, so in practice nothing
  is heard unequalized, but the first buffer of a stream may be.
- The EQ is applied when NIRUAMP starts (or `niruamp eq-apply` runs). After
  a login in which NIRUAMP is never opened, NPLAY plays without the EQ.
- The helper keeps running (idle, suspended) while the EQ is on and NPLAY is
  not playing, until the EQ is switched off or set flat.
- NPLAY's visualization (CAVA) records the default sink's monitor, so the
  spectrum shows the equalized sound.
- The EQ processes in floating point inside PipeWire. Strong boosts can
  still clip at the device: use AUTO GAIN or a lower preamp.

## What a later NPLAY or NIRUSPOT release could do better

- **Mark the streams.** Done in NPLAY 2.2.1 and NIRUAMP 0.9.1 (see "Finding
  NPLAY's streams" above). `tests/eq-null-sink.sh` checks that a tagged
  native stream and a tagged Pulse stream started outside NPLAY's process
  tree are routed through the EQ, and that an untagged one is not.
- **Play into the EQ directly.** NPLAY could start mpv with
  `--audio-device=pipewire/niruamp_eq` (and NIRUSPOT with
  `--device niruamp_eq`) while the EQ is on. Then no metadata is needed,
  no stream ever starts outside the EQ, and a device the user chose for
  NPLAY could be kept by pointing the EQ's output at it.
- **An EQ in NPLAY.** NPLAY could own the EQ as a setting (`equalizer:
  true` in its capabilities, an `eq.set` method) and apply it with mpv's
  `af=lavfi=[equalizer...]` for mpv sources and with a biquad stage in
  NIRUSPOT. That would make the EQ work without NIRUAMP and without
  PipeWire, follow handoffs between machines, and survive logins without
  the window. NIRUAMP's panel would then send `eq.set` when the capability
  is advertised and keep the PipeWire path as the fallback.

## Tests and measurements

Unit tests (`cargo test`): settings range and rounding, flat and off never
activating, presets in range and recognised, the biquad math (+12 dB at the
centre, under 1 dB two octaves away), AUTO GAIN, the generated filter
configuration (ten `bq_peaking` nodes in a chain, the sink, no target, a
balanced graph), the `set-param` pod, `/proc/PID/stat` and `pw-metadata`
parsing, stream matching (NPLAY's mpv, a terminal mpv, NIRUSPOT through
pipewire-pulse, other programs under NPLAY, capture streams, the EQ's own
output), the helper's replies and the TOML round trip.

`tests/eq-null-sink.sh target/release/niruamp` runs everything in a private
PipeWire with pipewire-pulse and a private WirePlumber (all hardware
monitors off, a null sink, private runtime, config and state directories).
It plays a fake NPLAY stream (mpv started by a parent process called
`nplay`, 125 Hz + 1 kHz + 4 kHz) and an unrelated `pw-play` stream (707 Hz),
then checks routing, spectrum, live changes and cleanup. Results on othala
(Debian, PipeWire 1.4.2, WirePlumber 0.5.8, 2026-12-10):

| Check | Result |
|---|---|
| Flat or off | no helper, no node, `eq-apply` starts nothing |
| EQ on (+12 dB at 1 kHz, -12 dB at 125 Hz), start to answer | 56 ms, NPLAY's mpv on `niruamp_eq`, `pw-play` stays on the null sink, EQ output on the default sink |
| Measured on the sink monitor (Goertzel) | 125 Hz -11.87 dB, 1 kHz +11.87 dB, 4 kHz +0.51 dB, unrelated 707 Hz 0.00 dB |
| Live change of 1 kHz to +6 dB | same filter process (no restart), 1 kHz +5.87 dB |
| NIRUSPOT `--test-tone` under the fake `nplay` | routed to `niruamp_eq` |
| Back to flat | 0.00 dB at every frequency, streams back, helper, filter, node, metadata and socket gone |
| SIGTERM | streams restored, filter gone, no metadata left |
| SIGKILL | filter and `pw-dump` die with the helper, WirePlumber falls back to the default sink, a new helper starts normally |
| A device the user chose | kept: back on it when the EQ goes off |
| WirePlumber state | never stores `niruamp_eq` as a target |
| Helper while music plays through the EQ | 0.0 wakeups/s, RSS 6.1 MiB (`pw-dump` 0.0/s, 6.0 MiB; filter process 23.4/s, 9.7 MiB) |
| Everything with nothing playing | 0.0 wakeups/s for the helper, `pw-dump` and the filter |
| Added latency | the filter-chain ports report 0 (`Latency` params: 0 quantum, 0 ns); the filter runs in the same graph cycle as the sink |
