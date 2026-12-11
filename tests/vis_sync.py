#!/usr/bin/env python3
"""Analysis and probe for tests/vis-sync.sh (inside a private PipeWire only).

  vis_sync.py wav PATH            write the test track (48 kHz stereo):
                                  a click on every whole second 1..11, then
                                  amplitude-modulated noise from 12 to 27 s
  vis_sync.py listen SECONDS OUT  hear the clicks on the null sink's monitor
                                  (CLOCK_MONOTONIC ns of every onset)
  vis_sync.py report TRACE ONSETS [CPU]
                                  compare NIRUAMP_TRACE with what was heard

Report: the LED clock against the heard clicks (error, jumps), the visual
latency from a click to the bars (half of their rise), the jerk during the
noise (mean |second difference| on a 120 Hz sample-and-hold grid, i.e. what
the screen shows; `jerk` of the mean bar, `bar_jerk` per bar) and the paint
interval.
"""
import ctypes
import json
import math
import random
import struct
import sys
import time
import wave

RATE = 48000


def write_wav(path):
    random.seed(7)
    n = RATE * 28
    out = bytearray()
    for i in range(n):
        t = i / RATE
        k, f = divmod(i, RATE)
        x = 0.0
        if 1 <= k <= 11 and f < RATE * 4 // 1000:
            env = 0.5 - 0.5 * math.cos(2 * math.pi * f / (RATE * 0.004))
            x = 0.6 * env * math.sin(2 * math.pi * 2000 * f / RATE)
        elif 12 <= t < 27:
            x = (0.12 + 0.1 * math.sin(2 * math.pi * 2.5 * t)) * random.uniform(-1, 1)
        v = int(max(-1, min(1, x)) * 32767)
        out += struct.pack("<hh", v, v)
    w = wave.open(path, "wb")
    w.setnchannels(2)
    w.setsampwidth(2)
    w.setframerate(RATE)
    w.writeframes(bytes(out))
    w.close()


class Spec(ctypes.Structure):
    _fields_ = [("format", ctypes.c_int), ("rate", ctypes.c_uint32), ("channels", ctypes.c_uint8)]


class Attr(ctypes.Structure):
    _fields_ = [(n, ctypes.c_uint32) for n in ("maxlength", "tlength", "prebuf", "minreq", "fragsize")]


def listen(secs, out):
    lib = ctypes.CDLL("libpulse-simple.so.0")
    lib.pa_simple_new.restype = ctypes.c_void_p
    lib.pa_simple_get_latency.restype = ctypes.c_uint64
    lib.pa_simple_get_latency.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_int)]
    lib.pa_simple_read.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_int)]
    frag = 128
    err = ctypes.c_int(0)
    s = lib.pa_simple_new(None, b"vis-probe", 2, b"niruamp_null.monitor", b"probe",
                          ctypes.byref(Spec(5, RATE, 2)), None,
                          ctypes.byref(Attr(0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, frag * 8)),
                          ctypes.byref(err))
    if not s:
        raise SystemExit("probe: cannot record")
    buf = (ctypes.c_float * (frag * 2))()
    onsets, quiet, end = [], 1.0, time.monotonic() + secs
    while time.monotonic() < end:
        lib.pa_simple_read(s, buf, frag * 8, ctypes.byref(err))
        t = time.clock_gettime_ns(time.CLOCK_MONOTONIC)
        lat = lib.pa_simple_get_latency(s, ctypes.byref(err))
        first = t - lat * 1000 - frag * 1_000_000_000 // RATE
        x = buf[0::2]
        for i, v in enumerate(x):
            a = abs(v)
            if a > 0.3 and quiet > 0.5:
                onsets.append(first + i * 1_000_000_000 // RATE)
                quiet = 0.0
            elif a < 0.01:
                quiet += 1 / RATE
            elif a > 0.3:
                quiet = 0.0
    json.dump(onsets, open(out, "w"))


def report(trace_path, onsets_path, cpu=None):
    rows = []
    for line in open(trace_path):
        p = line.split()
        if len(p) >= 5:
            rows.append((int(p[0]), float(p[1]), float(p[2]), float(p[3]), p[4], [float(x) for x in p[5:]]))
    onsets = json.load(open(onsets_path))
    playing = [r for r in rows if r[4] == "playing"]
    if not playing or not onsets:
        sys.exit("report: nothing to compare (no playing frames or no clicks heard)")

    def at(t, col):
        """Linear interpolation of a trace column at t."""
        lo = max((r for r in rows if r[0] <= t), key=lambda r: r[0], default=None)
        hi = min((r for r in rows if r[0] > t), key=lambda r: r[0], default=None)
        if lo is None or hi is None:
            return None
        u = (t - lo[0]) / (hi[0] - lo[0])
        return lo[col] + (hi[col] - lo[col]) * u

    clock = []
    lat = []
    for t in onsets:
        shown = at(t, 2)
        if shown is None:
            continue
        k = round(shown)
        clock.append(shown - k)
        base = min((r[1] for r in rows if t - 100e6 <= r[0] <= t), default=0.0)
        win = [r for r in rows if t <= r[0] <= t + 300e6]
        if not win:
            continue
        top = max(r[1] for r in win)
        if top - base < 0.02:
            continue
        half = base + 0.5 * (top - base)
        cross = next(r[0] for r in win if r[1] >= half)
        lat.append((cross - t) / 1e6)
    # Jumps of the LED clock between painted frames while playing.
    jumps = []
    end = max(r[3] for r in playing) - 0.3
    for a, b in zip(playing, playing[1:]):
        if b[3] >= end:
            continue
        d = (b[2] - a[2]) - (b[0] - a[0]) / 1e9
        if b[0] - a[0] < 1.5e9:
            jumps.append(d)
    big = [abs(d) for d in jumps if abs(d) > 0.02]
    # The noise: from 12.5 s to 26.5 s of the track, as the screen shows it.
    t12 = onsets[0] + int(11.5e9)
    seg = [r for r in rows if t12 <= r[0] <= t12 + int(14e9)]
    jerk = bar_jerk = None
    gaps = []
    if len(seg) > 10:
        grid, i = [], 0
        t = seg[0][0]
        while t < seg[-1][0]:
            while i + 1 < len(seg) and seg[i + 1][0] <= t:
                i += 1
            grid.append(seg[i])
            t += int(1e9 / 120)
        d2 = [abs(grid[j + 1][1] - 2 * grid[j][1] + grid[j - 1][1]) for j in range(1, len(grid) - 1)]
        jerk = sum(d2) / len(d2)
        nb = min(len(g[5]) for g in grid)
        if nb:
            tot = 0.0
            for j in range(1, len(grid) - 1):
                a, b, c = grid[j - 1][5], grid[j][5], grid[j + 1][5]
                tot += sum(abs(c[k] - 2 * b[k] + a[k]) for k in range(nb)) / nb
            bar_jerk = tot / (len(grid) - 2)
        gaps = [(b[0] - a[0]) / 1e6 for a, b in zip(seg, seg[1:])]

    def stats(v):
        if not v:
            return None
        s = sorted(abs(x) for x in v)
        return {"n": len(s), "mean": round(sum(s) / len(s), 4), "p95": round(s[min(len(s) - 1, int(len(s) * .95))], 4),
                "max": round(s[-1], 4)}

    mean_gap = sum(gaps) / len(gaps) if gaps else 0
    rep = {
        "clock_error_s": stats(clock),
        "clock_jumps_over_20ms": len(big),
        "clock_largest_jump_s": round(max(big), 3) if big else 0.0,
        "visual_latency_ms": stats(lat),
        "jerk": round(jerk, 5) if jerk is not None else None,
        "bar_jerk": round(bar_jerk, 5) if bar_jerk is not None else None,
        "paint_interval_ms": {"mean": round(mean_gap, 2),
                              "sd": round(math.sqrt(sum((g - mean_gap) ** 2 for g in gaps) / len(gaps)), 2) if gaps else None},
    }
    if cpu:
        rep["cpu_percent"] = float(cpu)
    print(json.dumps(rep))


if __name__ == "__main__":
    m = sys.argv[1]
    if m == "wav":
        write_wav(sys.argv[2])
    elif m == "listen":
        listen(float(sys.argv[2]), sys.argv[3])
    else:
        report(sys.argv[2], sys.argv[3], sys.argv[4] if len(sys.argv) > 4 else None)
