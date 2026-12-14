"""S1 harness: spawn s1-gpui --measure N times, report median/p95 of each metric.

Usage: python3 -I measure.py [runs] [warmups]
"""
import json, os, statistics, subprocess, sys, time

BIN = os.path.join(os.path.dirname(os.path.abspath(__file__)), "target/release/s1-gpui")
runs = int(sys.argv[1]) if len(sys.argv) > 1 else 20
warmups = int(sys.argv[2]) if len(sys.argv) > 2 else 3

results = []
failures = []
stalls = []
for i in range(warmups + runs):
    env = dict(os.environ, OTWORZ_SPAWN_UNIX_NS=str(time.time_ns()))
    r = subprocess.run([BIN, "--measure"], env=env, capture_output=True, text=True, timeout=60)
    line = next((l for l in r.stdout.splitlines() if l.startswith("{")), None)
    if line and '"stalled"' in line:
        stalls.append((i, line))
        continue
    if r.returncode != 0 or line is None:
        failures.append((i, r.returncode, r.stderr[-500:]))
        continue
    if i >= warmups:
        results.append(json.loads(line))

def pct(values, p):
    v = sorted(values)
    return v[round((len(v) - 1) * p)]

print(f"runs={runs} warmups={warmups} ok={len(results)} failures={len(failures)} stalls={len(stalls)}")
for st in stalls:
    print("STALLED run", st)
for f in failures:
    print("FAILED run", f)
for key in results[0]:
    vals = [r[key] for r in results if r[key] is not None]
    if vals:
        print(f"{key:28} median={statistics.median(vals):>14.3f}  p95={pct(vals, 0.95):>14.3f}  min={min(vals):>14.3f}")
