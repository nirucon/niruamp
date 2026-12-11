#!/usr/bin/env bash
# Timing of the spectrum and the LED clock against what is heard, in a
# private PipeWire with a null sink (tests/pw-env.sh) and a private Xvfb: the
# user's audio, display and session are never touched.
#
#   tests/vis-sync.sh NIRUAMP NPLAY [NIRUAUVI] [DISPLAY_NUMBER] [FPS]
#
# NPLAY plays a test track (clicks on whole seconds, then modulated noise)
# through mpv into the null sink; NIRUAUVI's service analyses the monitor;
# NIRUAMP (NIRUAMP_TRACE) logs every painted frame; tests/vis_sync.py hears
# the clicks and reports the clock error and jumps, the visual latency, the
# jerk of the bars and NIRUAMP's CPU (one JSON line). VIS_SYNC_KEEP=DIR keeps
# the trace and the onsets; VIS_SYNC_LATENCY=N/RATE sets the player's
# PipeWire quantum.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
AMP=$(readlink -f "$1")
NPLAY=$(readlink -f "$2")
AUVI=$(readlink -f "${3:-$(command -v niruauvi)}")
DNUM=${4:-1093}
FPS=${5:-30}
for t in Xvfb mpv python3; do command -v "$t" >/dev/null || { echo "SKIP: $t missing"; exit 77; }; done
export AMP NPLAY AUVI DNUM HERE FPS VIS_SYNC_KEEP=${VIS_SYNC_KEEP:-} VIS_SYNC_LATENCY=${VIS_SYNC_LATENCY:-}
"$HERE/pw-env.sh" bash -c '
set -euo pipefail
SB=$PW_ENV_DIR/sb
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || :; done; wait 2>/dev/null || :; }
trap cleanup EXIT
export HOME=$SB/home XDG_CONFIG_HOME=$SB/config XDG_DATA_HOME=$SB/data XDG_STATE_HOME=$SB/state XDG_CACHE_HOME=$SB/cache
mkdir -p "$HOME/Music/Test" "$XDG_CONFIG_HOME/nplay" "$XDG_CONFIG_HOME/niruamp" "$SB/bin"
unset WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS HYPRLAND_INSTANCE_SIGNATURE || :
python3 -I "$HERE/vis_sync.py" wav "$HOME/Music/Test/01 Sync.wav"
cat > "$XDG_CONFIG_HOME/nplay/config.ini" <<EOC
[general]
music_dirs = $HOME/Music
youtube_enabled = false
sr_enabled = false
custom_radio_enabled = false
navidrome_enabled = false
statistics_enabled = false
track_notifications = false
mpris_enabled = false
EOC
printf "startup_sound = false\ntray_enabled = false\nvisualization_fps = %s\n" "$FPS" > "$XDG_CONFIG_HOME/niruamp/config.toml"
Xvfb ":$DNUM" -screen 0 1280x900x24 -nolisten tcp >/dev/null 2>&1 & PIDS+=($!)
export DISPLAY=":$DNUM"
"$AUVI" daemon >"$SB/auvi.log" 2>&1 & PIDS+=($!)
export NIRUAUVI_BIN=$AUVI
sleep 1
"$NPLAY" --scan >/dev/null 2>&1 || :
SOCK=$XDG_RUNTIME_DIR/nplay/control.sock
# VIS_SYNC_LATENCY=4630/44100 plays the track in 105 ms blocks, as the
# Spotify receiver did before NIRUSPOT 0.3.0.
if [ -n "$VIS_SYNC_LATENCY" ]; then
  PIPEWIRE_LATENCY=$VIS_SYNC_LATENCY "$NPLAY" --serve --service-socket "$SOCK" >"$SB/serve.log" 2>&1 & PIDS+=($!)
else
  "$NPLAY" --serve --service-socket "$SOCK" >"$SB/serve.log" 2>&1 & PIDS+=($!)
fi
for _ in $(seq 100); do [ -S "$SOCK" ] && break; sleep 0.1; done
export NPLAY_SERVICE_SOCKET=$SOCK
NIRUAMP_TRACE=$SB/trace.txt "$AMP" >"$SB/amp.log" 2>&1 & APID=$!; PIDS+=($APID)
sleep 2.5
python3 -I "$HERE/vis_sync.py" listen 29 "$SB/onsets.json" & L=$!
sleep 0.3
python3 -I - "$SOCK" <<PY
import json, socket, sys
s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); f = s.makefile("rw")
def call(m, p, i):
    f.write(json.dumps({"jsonrpc": "2.0", "id": i, "method": m, "params": p}) + "\n"); f.flush()
    while True:
        r = json.loads(f.readline())
        if r.get("id") == i:
            return r.get("result", r.get("error"))
call("initialize", {"client": {"name": "vis-sync", "version": "1"}, "protocol_versions": [1]}, 1)
items = call("browse", {"source": "local", "section": "all", "limit": 50}, 2)["items"]
tr = [t for t in items if t.get("kind") == "track"]
call("playback.play", {"track": tr[0], "context": tr, "index": 0}, 3)
PY
t0=$(awk "{print \$14+\$15}" /proc/$APID/stat)
s0=$(date +%s.%N)
wait $L
t1=$(awk "{print \$14+\$15}" /proc/$APID/stat)
s1=$(date +%s.%N)
cpu=$(python3 -c "import os; print(round(($t1-$t0)/os.sysconf(\"SC_CLK_TCK\")/($s1-$s0)*100, 2))")
python3 -I "$HERE/vis_sync.py" report "$SB/trace.txt" "$SB/onsets.json" "$cpu"
if [ -n "${VIS_SYNC_KEEP:-}" ]; then cp "$SB/trace.txt" "$SB/onsets.json" "$VIS_SYNC_KEEP/"; fi
'
