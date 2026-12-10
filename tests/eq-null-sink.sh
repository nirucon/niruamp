#!/usr/bin/env bash
# The equalizer end to end, in a PRIVATE PipeWire + WirePlumber with a null
# sink. Never touches the user's own audio server, devices or config: every
# path (runtime, config, state) is a fresh temporary directory, all hardware
# monitors are off, and only processes this script starts are stopped.
#
#   tests/eq-null-sink.sh [BINARY]       (default target/release/niruamp)
#
# It plays a fake NPLAY stream (mpv started by a parent process named
# `nplay`, playing 125 Hz + 1 kHz + 4 kHz) and an unrelated stream (707 Hz),
# turns the EQ on (+12 dB at 1 kHz, -12 dB at 125 Hz), checks the routing
# and measures the spectrum on the real sink's monitor, changes a gain live,
# sets the EQ flat again, and checks that the helper leaves no orphan after
# SIGTERM and SIGKILL. It also measures the helper's idle wakeups and RSS.
set -euo pipefail
HERE=$(cd "$(dirname "$0")/.." && pwd)
BIN=$(readlink -f "${1:-$HERE/target/release/niruamp}")
for t in pipewire wireplumber pw-cat pw-dump pw-cli pw-metadata pw-link python3; do
  command -v "$t" >/dev/null || { echo "SKIP: $t missing"; exit 0; }
done
RT=$(mktemp -d "${TMPDIR:-/tmp}/niruamp-eq.XXXXXX")
chmod 700 "$RT"
PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || :; done
  [ -n "${HOSTPID:-}" ] && kill "$HOSTPID" 2>/dev/null || :
  wait 2>/dev/null || :
  rm -rf "$RT"
}
trap cleanup EXIT
FAILS=0
ok()   { echo "ok   $*"; }
bad()  { echo "FAIL $*"; FAILS=$((FAILS + 1)); }

cat > "$RT/pw.conf" <<'CONF'
context.properties = {
  core.daemon = true
  core.name = pipewire-0
  support.dbus = false
  default.clock.rate = 48000
  module.x11.bell = false
}
context.spa-libs = {
  audio.convert.* = audioconvert/libspa-audioconvert
  support.*       = support/libspa-support
}
context.modules = [
  { name = libpipewire-module-protocol-native }
  { name = libpipewire-module-access }
  { name = libpipewire-module-profiler }
  { name = libpipewire-module-metadata }
  { name = libpipewire-module-client-node }
  { name = libpipewire-module-client-device }
  { name = libpipewire-module-adapter }
  { name = libpipewire-module-link-factory }
  { name = libpipewire-module-session-manager }
  { name = libpipewire-module-spa-node-factory }
  { name = libpipewire-module-protocol-pulse
    args = { server.address = [ "unix:native" ] } }
]
context.objects = [
  { factory = adapter
    args = {
      factory.name     = support.null-audio-sink
      node.name        = eqtest_null
      node.description = "EQ test null sink"
      media.class      = Audio/Sink
      audio.position   = [ FL FR ]
      node.driver      = true
      priority.driver  = 1000
      priority.session = 1000
    }
  }
  { factory = adapter
    args = {
      factory.name     = support.null-audio-sink
      node.name        = eqtest_other
      node.description = "EQ test second sink"
      media.class      = Audio/Sink
      audio.position   = [ FL FR ]
      priority.driver  = 500
      priority.session = 500
    }
  }
]
CONF
mkdir -p "$RT/cfg/wireplumber/wireplumber.conf.d" "$RT/cfg/niruamp" "$RT/state" "$RT/bin"
cat > "$RT/cfg/wireplumber/wireplumber.conf.d/90-eq-test.conf" <<'CONF'
wireplumber.profiles = {
  main = {
    monitor.alsa = disabled
    monitor.alsa-midi = disabled
    monitor.bluez = disabled
    monitor.bluez-midi = disabled
    monitor.v4l2 = disabled
    monitor.libcamera = disabled
    support.dbus = disabled
    support.reserve-device = disabled
    support.portal-permissionstore = disabled
    support.logind = disabled
  }
}
CONF
# One private environment for everything below.
export HOME="$RT" XDG_RUNTIME_DIR="$RT" PIPEWIRE_RUNTIME_DIR="$RT" \
  XDG_CONFIG_HOME="$RT/cfg" XDG_STATE_HOME="$RT/state" XDG_CACHE_HOME="$RT/cache" \
  PULSE_RUNTIME_PATH="$RT/pulse" PULSE_SERVER="unix:$RT/pulse/native"
unset PIPEWIRE_REMOTE DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS
printf 'pcm.!default { type null }\nctl.!default { type hw card 0 }\n' > "$RT/asound.conf"
export ALSA_CONFIG_PATH="$RT/asound.conf"

PIPEWIRE_CONFIG_DIR="$RT" pipewire -c "$RT/pw.conf" >"$RT/pw.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 50); do [ -S "$RT/pipewire-0" ] && break; sleep 0.1; done
[ -S "$RT/pipewire-0" ] || { cat "$RT/pw.log"; echo "FAIL: private PipeWire did not start"; exit 1; }
wireplumber >"$RT/wp.log" 2>&1 &
PIDS+=($!)

# Signals: the "NPLAY" mix and the unrelated tone, 60 s each, 48 kHz.
python3 -I - "$RT" <<'PY'
import sys, wave, math, array
rt = sys.argv[1]; r = 48000; n = r * 60
def write(name, freqs, amp):
    a = array.array("h")
    w = [2 * math.pi * f / r for f in freqs]
    for i in range(n):
        s = int(32767 * amp * sum(math.sin(x * i) for x in w))
        a.append(s); a.append(s)
    f = wave.open(f"{rt}/{name}", "wb")
    f.setnchannels(2); f.setsampwidth(2); f.setframerate(r)
    f.writeframes(a.tobytes()); f.close()
write("nplay.wav", [125, 1000, 4000], 0.06)
write("other.wav", [707], 0.06)
PY

# A parent named "nplay" that starts the player, as NPLAY does.
if command -v mpv >/dev/null; then
  PLAYER="mpv --no-video --really-quiet --no-config --ao=pipewire --loop-file=inf"
else
  ln -s "$(command -v pw-cat)" "$RT/bin/mpv"
  PLAYER="$RT/bin/mpv --playback"
fi
printf '#!/bin/bash\n"$@" &\nwait\n' > "$RT/bin/nplay"
chmod +x "$RT/bin/nplay"
"$RT/bin/nplay" $PLAYER "$RT/nplay.wav" >/dev/null 2>&1 &
NPLAYPID=$!
PIDS+=($!)
pw-play "$RT/other.wav" >/dev/null 2>&1 &
OTHERPID=$!
PIDS+=($!)

# Graph helpers (pw-dump + python).
graph() {
  pw-dump 2>/dev/null | python3 -I -c '
import json, sys
mode = sys.argv[1]
d = json.load(sys.stdin)
nodes = {o["id"]: (o.get("info") or {}).get("props") or {} for o in d if o["type"].endswith(":Node")}
clients = {o["id"]: (o.get("info") or {}).get("props") or {} for o in d if o["type"].endswith(":Client")}
def binary(p):
    c = clients.get(p.get("client.id"), {})
    return p.get("application.process.binary") or c.get("application.process.binary") or ""
def name(i):
    return nodes.get(i, {}).get("node.name", "?")
links = []
for o in d:
    if o["type"].endswith(":Link") and o.get("info"):
        i = o["info"]
        links.append((i["output-node-id"], i["input-node-id"]))
if mode == "sinkof":
    want = sys.argv[2]
    for i, p in nodes.items():
        if p.get("media.class") == "Stream/Output/Audio" and binary(p) == want:
            print(",".join(sorted({name(b) for a, b in links if a == i})) or "-")
            break
    else:
        print("none")
elif mode == "sinkofname":
    want = sys.argv[2]
    for i, p in nodes.items():
        if p.get("media.class") == "Stream/Output/Audio" and want in (p.get("node.name"), p.get("application.name")):
            print(",".join(sorted({name(b) for a, b in links if a == i})) or "-")
            break
    else:
        print("none")
elif mode == "node":
    print(sum(1 for p in nodes.values() if p.get("node.name") == sys.argv[2]))
elif mode == "eqout":
    print(",".join(sorted({name(b) for a, b in links if name(a) == "niruamp_eq.output"})) or "-")
elif mode == "streams":
    print(sum(1 for p in nodes.values() if p.get("media.class") == "Stream/Output/Audio"))
elif mode == "latency":
    outs = [k for k, v in nodes.items() if v.get("node.name") in ("niruamp_eq", "niruamp_eq.output")]
    for o in d:
        p = (o.get("info") or {}).get("props") or {}
        if o["type"].endswith(":Port") and p.get("node.id") in outs:
            for l in (o["info"].get("params") or {}).get("Latency", []):
                print(nodes[p["node.id"]].get("node.name"), p.get("port.name"), json.dumps(l))
' "$@"
}
waitfor() { # waitfor SECONDS CMD...: until CMD prints something truthy
  local end=$((SECONDS + $1)); shift
  until "$@"; do [ $SECONDS -ge $end ] && return 1; sleep 0.1; done
}
mpv_on() { [ "$(graph sinkof mpv)" = "$1" ]; }
other_on() { [ "$(graph sinkof pw-cat)" = "$1" ]; }

waitfor 10 mpv_on eqtest_null || bad "the NPLAY stream did not start ($(graph sinkof mpv))"
waitfor 5 other_on eqtest_null || bad "the other stream did not start"

capture() { # capture NAME: 3 s of the real sink's monitor
  timeout -s INT 3.6 pw-record --target eqtest_null -P '{ stream.capture.sink = true }' \
    --rate 48000 --channels 2 --format s16 "$RT/$1.wav" >/dev/null 2>&1 || :
}
set_eq() { # set_eq ENABLED PREAMP B0..B9
  local en=$1 pre=$2; shift 2
  local bands; bands=$(IFS=,; echo "$*")
  printf '[eq]\nenabled = %s\npreamp = %s\nbands = [%s]\npreset = "custom"\n' \
    "$en" "$pre" "$bands" > "$RT/cfg/niruamp/config.toml"
  "$BIN" eq-apply
}
host_pid() { pgrep -u "$(id -u)" -f "^$BIN eq-host" | head -1 || :; }
filter_pid() { pgrep -u "$(id -u)" -f "^pipewire -c $RT/niruamp/eq-filter.conf" | head -1 || :; }

measure() { # measure SECONDS: wakeups and RSS of the helper and its children
python3 -I - "$HOSTPID" "$1" <<'PY'
import os, sys, time
def ctx(pid):
    total = 0
    for t in os.listdir(f"/proc/{pid}/task"):
        for line in open(f"/proc/{pid}/task/{t}/status"):
            if line.startswith(("voluntary_ctxt", "nonvoluntary_ctxt")):
                total += int(line.split()[1])
    return total
def rss(pid):
    for line in open(f"/proc/{pid}/status"):
        if line.startswith("VmRSS"):
            return int(line.split()[1])
def kids(pid):
    out = []
    for p in os.listdir("/proc"):
        if p.isdigit():
            try:
                st = open(f"/proc/{p}/stat").read()
                if int(st[st.rfind(")") + 2:].split()[1]) == int(pid):
                    out.append((p, st[st.find("(") + 1:st.rfind(")")]))
            except OSError:
                pass
    return out
host = sys.argv[1]
procs = [("eq-host", host)] + [(name, p) for p, name in kids(host)]
a = {p: ctx(p) for _, p in procs}
time.sleep(float(sys.argv[2]))
for name, p in procs:
    print(f"     {name:12s} pid {p}: {(ctx(p) - a[p]) / float(sys.argv[2]):.1f} wakeups/s, RSS {rss(p) / 1024:.1f} MiB")
PY
}

echo "== flat: nothing loaded"
capture flat1
[ "$(graph node niruamp_eq)" = 0 ] && ok "flat: no niruamp_eq node" || bad "flat: an EQ node exists"
[ -z "$(host_pid)" ] && ok "flat: no helper" || bad "flat: a helper runs"
set_eq false 0 0 0 0 0 0 0 0 0 0 0 >/dev/null
[ -z "$(host_pid)" ] && ok "flat eq-apply starts nothing" || bad "flat eq-apply started a helper"

echo "== EQ on: +12 dB at 1 kHz, -12 dB at 125 Hz"
T0=$(date +%s.%N)
REPLY=$(set_eq true 0 0 0 -12 0 0 12 0 0 0 0)
T1=$(date +%s.%N)
echo "     reply $REPLY (start $(python3 -I -c "print(round(($T1-$T0)*1000))" ) ms)"
case $REPLY in *'"active":true'*) ok "helper active";; *) bad "helper not active: $REPLY"; cat "$RT/state/niruamp/eq-host.log" || :;; esac
HOSTPID=$(host_pid)
waitfor 5 mpv_on niruamp_eq && ok "NPLAY's mpv -> niruamp_eq" || bad "NPLAY's mpv on $(graph sinkof mpv)"
other_on eqtest_null && ok "unrelated stream stays on eqtest_null" || bad "unrelated stream on $(graph sinkof pw-cat)"
[ "$(graph eqout)" = eqtest_null ] && ok "EQ output follows the default sink (eqtest_null)" || bad "EQ output on $(graph eqout)"
sleep 0.5
capture eq12
FPID=$(filter_pid)

sleep 1.5 # WirePlumber saves its state after a timeout
if [ -s "$RT/state/wireplumber/stream-properties" ] && grep -q target "$RT/state/wireplumber/stream-properties"; then
  bad "WirePlumber stored a stream target: $(grep target "$RT/state/wireplumber/stream-properties")"
else
  ok "WirePlumber stored no stream target (restore-stream untouched)"
fi
graph latency | sed "s/^/     latency /" | head -8

echo "== idle cost of the helper (10 s, music playing through the EQ)"
measure 10

echo "== live gain change: 1 kHz to +6 dB (no restart)"
set_eq true 0 0 0 -12 0 0 6 0 0 0 0 >/dev/null
[ "$(filter_pid)" = "$FPID" ] && ok "same filter process ($FPID): changed live" || bad "the filter restarted"
sleep 0.3
capture eq6

echo "== Spotify (NIRUSPOT) through pipewire-pulse"
SPOT=$(command -v niruspot || ls "$(getent passwd "$(id -un)" | cut -d: -f6)/.local/bin/niruspot" 2>/dev/null || :)
if [ -n "$SPOT" ]; then
  env "PULSE_PROP_application.name=NPLAY · Spotify" PULSE_PROP_media.role=music \
    "$RT/bin/nplay" "$SPOT" --test-tone 5 >"$RT/spot.log" 2>&1 &
  PIDS+=($!)
  if waitfor 4 bash -c '[ "$(pw-dump 2>/dev/null | grep -c "\"application.process.binary\": \"niruspot\"")" -gt 0 ]'; then
    sleep 0.5
    [ "$(graph sinkof niruspot)" = niruamp_eq ] && ok "NIRUSPOT -> niruamp_eq" || bad "NIRUSPOT on $(graph sinkof niruspot)"
  else
    bad "NIRUSPOT stream did not appear: $(cat "$RT/spot.log")"
  fi
else
  echo "     (niruspot not installed: skipped)"
fi

echo "== NPLAY 2.2.1 stream tag: a tagged stream outside NPLAY's process tree"
# NPLAY tags its players with nplay.stream = true (PIPEWIRE_PROPS for the
# native API, PULSE_PROP_nplay.stream for Pulse clients). Started from this
# shell, so only the tag can identify them.
env PIPEWIRE_PROPS='{ nplay.stream = true node.name = tagged_native }' \
  pw-play "$RT/nplay.wav" >/dev/null 2>&1 &
PIDS+=($!); TAGPID=$!
# The Pulse client: mpv through pipewire-pulse as NPLAY starts it (tag in
# the environment), else pacat.
if command -v mpv >/dev/null; then
  env PULSE_PROP_nplay.stream=true mpv --no-video --really-quiet --no-config --ao=pulse \
    --audio-client-name=tagged_pulse --loop-file=inf "$RT/nplay.wav" >/dev/null 2>&1 &
  PIDS+=($!); TAGPULSE=$!
elif command -v pacat >/dev/null; then
  env PULSE_PROP_nplay.stream=true PULSE_PROP_application.name=tagged_pulse \
    pacat --file-format=wav "$RT/nplay.wav" >/dev/null 2>&1 &
  PIDS+=($!); TAGPULSE=$!
fi
on_by_name() { [ "$(graph sinkofname "$1")" = "$2" ]; }
waitfor 5 on_by_name tagged_native niruamp_eq && ok "tagged native stream -> niruamp_eq" || bad "tagged native stream on $(graph sinkofname tagged_native)"
if [ -n "${TAGPULSE:-}" ]; then
  waitfor 5 on_by_name tagged_pulse niruamp_eq && ok "tagged Pulse stream -> niruamp_eq" || bad "tagged Pulse stream on $(graph sinkofname tagged_pulse)"
  kill "$TAGPULSE" 2>/dev/null || :
else
  echo "     (mpv and pacat missing: Pulse tag skipped)"
fi
kill "$TAGPID" 2>/dev/null || :
waitfor 3 other_on eqtest_null && ok "untagged unrelated stream still on eqtest_null" || bad "unrelated stream on $(graph sinkof pw-cat)"

echo "== flat again: streams back, filter gone"
REPLY=$(set_eq true 0 0 0 0 0 0 0 0 0 0 0)
case $REPLY in *'"ok":true'*) ok "flat accepted";; *) bad "flat: $REPLY";; esac
mpv_on eqtest_null && ok "NPLAY's mpv back on eqtest_null (immediately after the reply)" || bad "mpv on $(graph sinkof mpv)"
waitfor 3 bash -c "! kill -0 $HOSTPID 2>/dev/null" && ok "helper exited" || bad "helper still runs"
waitfor 3 bash -c "[ -z \"\$(pgrep -f '^pipewire -c $RT/niruamp/eq-filter.conf')\" ]" && ok "filter process gone" || bad "filter still runs"
waitfor 3 bash -c "[ \"\$(pw-dump 2>/dev/null | grep -c '\"node.name\": \"niruamp_eq')\" = 0 ]" && ok "no niruamp_eq node" || bad "EQ node left"
pw-metadata -n default 2>/dev/null | grep -q target && bad "metadata left: $(pw-metadata -n default | grep target)" || ok "no target metadata left"
[ ! -e "$RT/niruamp/eq.sock" ] && ok "socket removed" || bad "socket left"
sleep 0.3
capture flat2

echo "== SIGTERM restores"
set_eq true 0 0 0 -12 0 0 12 0 0 0 0 >/dev/null
HOSTPID=$(host_pid); FPID=$(filter_pid)
waitfor 5 mpv_on niruamp_eq || bad "not routed before SIGTERM"
kill -TERM "$HOSTPID"
waitfor 3 bash -c "! kill -0 $HOSTPID 2>/dev/null" && ok "SIGTERM: helper exited" || bad "SIGTERM: helper runs"
waitfor 3 bash -c "! kill -0 $FPID 2>/dev/null" && ok "SIGTERM: filter gone" || bad "SIGTERM: filter left"
waitfor 3 mpv_on eqtest_null && ok "SIGTERM: mpv back on eqtest_null" || bad "SIGTERM: mpv on $(graph sinkof mpv)"
pw-metadata -n default 2>/dev/null | grep -q target && bad "SIGTERM: metadata left" || ok "SIGTERM: no metadata left"

echo "== SIGKILL leaves no orphan"
set_eq true 0 0 0 -12 0 0 12 0 0 0 0 >/dev/null
HOSTPID=$(host_pid); FPID=$(filter_pid)
MONPID=$(pgrep -P "$HOSTPID" -x pw-dump || :)
waitfor 5 mpv_on niruamp_eq || bad "not routed before SIGKILL"
kill -KILL "$HOSTPID"
waitfor 3 bash -c "! kill -0 $FPID 2>/dev/null" && ok "SIGKILL: filter died with the helper" || bad "SIGKILL: orphan filter $FPID"
[ -n "$MONPID" ] && { waitfor 3 bash -c "! kill -0 $MONPID 2>/dev/null" && ok "SIGKILL: pw-dump died too" || bad "SIGKILL: orphan pw-dump"; }
waitfor 3 mpv_on eqtest_null && ok "SIGKILL: WirePlumber fell back to eqtest_null" || bad "SIGKILL: mpv on $(graph sinkof mpv)"
REPLY=$(set_eq true 0 0 0 -12 0 0 12 0 0 0 0)
case $REPLY in *'"active":true'*) ok "a new helper starts after SIGKILL (stale socket)";; *) bad "restart after SIGKILL: $REPLY";; esac
waitfor 5 mpv_on niruamp_eq && ok "and routes again" || bad "not routed after restart"
HOSTPID=$(host_pid)
set_eq false 0 0 0 -12 0 0 12 0 0 0 0 >/dev/null
waitfor 3 bash -c "! kill -0 $HOSTPID 2>/dev/null" && ok "off: helper exited" || bad "off: helper runs"
mpv_on eqtest_null && ok "off: mpv on eqtest_null" || bad "off: mpv on $(graph sinkof mpv)"

echo "== a target the user chose is kept and put back"
SERIAL=$(pw-dump 2>/dev/null | python3 -I -c '
import json, sys
for o in json.load(sys.stdin):
    p = (o.get("info") or {}).get("props") or {}
    if p.get("node.name") == "eqtest_other": print(p["object.serial"])')
MPVID=$(pw-dump 2>/dev/null | python3 -I -c '
import json, sys
d = json.load(sys.stdin)
c = {o["id"]: (o.get("info") or {}).get("props") or {} for o in d if o["type"].endswith(":Client")}
for o in d:
    p = (o.get("info") or {}).get("props") or {}
    if p.get("media.class") == "Stream/Output/Audio" and c.get(p.get("client.id"), {}).get("application.process.binary") == "mpv": print(o["id"])')
pw-metadata -n default "$MPVID" target.object "$SERIAL" Spa:Id >/dev/null
waitfor 3 mpv_on eqtest_other && ok "user moved mpv to eqtest_other" || bad "user move failed: $(graph sinkof mpv)"
set_eq true 0 0 0 -12 0 0 12 0 0 0 0 >/dev/null
HOSTPID=$(host_pid)
waitfor 5 mpv_on niruamp_eq && ok "EQ on: mpv -> niruamp_eq" || bad "EQ on: mpv on $(graph sinkof mpv)"
set_eq false 0 0 0 -12 0 0 12 0 0 0 0 >/dev/null
waitfor 3 mpv_on eqtest_other && ok "EQ off: mpv back on the user's eqtest_other" || bad "EQ off: mpv on $(graph sinkof mpv)"
waitfor 3 bash -c "! kill -0 $HOSTPID 2>/dev/null" || bad "helper runs"
pw-metadata -n default -d "$MPVID" target.object >/dev/null
waitfor 3 mpv_on eqtest_null || bad "mpv not back on the default"
sleep 1.5
if grep -q niruamp_eq "$RT/state/wireplumber/stream-properties" 2>/dev/null; then
  bad "WirePlumber state mentions niruamp_eq: $(grep niruamp_eq "$RT/state/wireplumber/stream-properties")"
else
  ok "WirePlumber state never names niruamp_eq as a target"
fi

echo "== idle cost with nothing playing (EQ on, players stopped)"
pkill -P "$NPLAYPID" 2>/dev/null || :; kill "$NPLAYPID" "$OTHERPID" 2>/dev/null || :
set_eq true 0 0 0 -12 0 0 12 0 0 0 0 >/dev/null
HOSTPID=$(host_pid)
sleep 8 # past WirePlumber's suspend timeout (5 s)
measure 10
set_eq false 0 0 0 -12 0 0 12 0 0 0 0 >/dev/null
waitfor 3 bash -c "! kill -0 $HOSTPID 2>/dev/null" && ok "off: helper exited" || bad "off: helper runs"

echo "== spectrum (Goertzel, left channel, dB against the first flat capture)"
python3 -I - "$RT" <<'PY' || FAILS=$((FAILS + 1))
import sys, wave, array, math
rt = sys.argv[1]
def level(name, f):
    w = wave.open(f"{rt}/{name}.wav"); n = w.getnframes()
    a = array.array("h", w.readframes(n))[0::2]
    a = a[4800:4800 + 96000]           # 2 s after a 0.1 s settle
    if len(a) < 48000:
        return None
    k = 2 * math.cos(2 * math.pi * f / 48000); s1 = s2 = 0.0
    for x in a:
        s0 = x + k * s1 - s2; s2 = s1; s1 = s0
    p = s1 * s1 + s2 * s2 - k * s1 * s2
    return 10 * math.log10(max(p, 1e-9))
freqs = [125, 707, 1000, 4000]
base = {f: level("flat1", f) for f in freqs}
if any(v is None for v in base.values()):
    print("FAIL no audio captured"); sys.exit(1)
expect = {"eq12": {125: -12, 707: 0, 1000: 12, 4000: 0.3},
          "eq6":  {125: -12, 707: 0, 1000: 6, 4000: 0.15},
          "flat2": {125: 0, 707: 0, 1000: 0, 4000: 0}}
fail = 0
for cap, want in expect.items():
    row = []
    for f in freqs:
        v = level(cap, f)
        d = None if v is None else v - base[f]
        tol = 1.5 if cap != "flat2" else 0.5
        good = d is not None and abs(d - want[f]) <= tol
        fail += not good
        row.append(f"{f} Hz {d:+6.2f} dB (want {want[f]:+.1f})" + ("" if good else " FAIL"))
    print(f"     {cap:6s} " + " | ".join(row))
print("ok   spectral change as expected" if not fail else "FAIL spectrum")
sys.exit(1 if fail else 0)
PY

echo "host log:"; sed 's/^/     /' "$RT/state/niruamp/eq-host.log" 2>/dev/null | tail -8 || :
if [ "$FAILS" = 0 ]; then echo "eq-null-sink: ok"; else echo "eq-null-sink: $FAILS failure(s)"; exit 1; fi
