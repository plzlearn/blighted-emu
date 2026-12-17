"""Lines up a client position trace (ctrace.py trace) with the server's own states of the same
session (own_gap example CSV), and prints the gap between them.

  python3 align.py trace.csv gaps.csv date(YYYY-MM-DD) out.csv

The server's own state N carries its place for the client's input record N. The client made that
record at about (arrival time at the server - d), where d holds the network delay and the clock
difference between the PC and the server; d is fitted. Each trace column is one copy of the
client's position in memory; the best-fitting copy is the client's own body.
"""
import bisect
import csv
import datetime
import math
import sys

trace_path, gaps_path, day, out_path = sys.argv[1:5]

rows = list(csv.reader(open(trace_path)))
head = rows[0]
ncols = (len(head) - 1) // 3
t_ms = [int(r[0]) for r in rows[1:]]
def fl(v):
    return float(v) if v else float("nan")


cols = []
for c in range(ncols):
    cols.append([(fl(r[1 + 3 * c]), fl(r[2 + 3 * c]), fl(r[3 + 3 * c])) for r in rows[1:]])

day0 = datetime.datetime.strptime(day, "%Y-%m-%d").replace(tzinfo=datetime.timezone.utc)
base_ms = int(day0.timestamp() * 1000)


def ms_of(hms):
    h, m, s = hms.split(":")
    return base_ms + int((int(h) * 3600 + int(m) * 60 + float(s)) * 1000 + 0.5)


states = []
for r in csv.DictReader(open(gaps_path)):
    t = ms_of(r["time"])
    if t < t_ms[0] - 5000 or t > t_ms[-1] + 5000:
        continue
    states.append({
        "t": t,
        "arrive": t - int(r["lag_ms"]),
        "n": int(r["number"]),
        "s": (float(r["server_x"]), float(r["server_y"]), float(r["server_z"])),
        "layers": r["layers"],
    })


def at(col, when):
    i = bisect.bisect_right(t_ms, when) - 1
    if i < 0 or i >= len(t_ms):
        return None
    return cols[col][i]


# Moving states only for the fit (a still body fits every d).
moving = [s for a, s in zip(states, states[1:]) if math.dist(a["s"][:2], s["s"][:2]) > 0.02]
fit_set = moving[::5]


def score(col, d):
    errs = []
    for s in fit_set:
        p = at(col, s["arrive"] - d)
        if p is None:
            continue
        e = math.dist(p[:2], s["s"][:2])
        if e == e:
            errs.append(e)
    if len(errs) < 50:
        return float("inf")
    errs.sort()
    return errs[len(errs) // 2]


best = []
for col in range(ncols):
    coarse = min((score(col, d), d) for d in range(-5000, 5001, 100))
    fine = min((score(col, d), d) for d in range(coarse[1] - 150, coarse[1] + 151, 5))
    best.append((fine[0], fine[1], col))
best.sort()
print("moving states", len(moving), "of", len(states))
for med, d, col in best[:12]:
    print(f"copy {col:2d} ({head[1 + 3 * col][:-2]}): median flat gap {med:.3f} m at d = {d} ms")

med, d, col = best[0]
with open(out_path, "w", newline="") as f:
    w = csv.writer(f)
    w.writerow(["utc", "number", "gap_flat", "gap_z", "server_x", "server_y", "server_z",
                "client_x", "client_y", "client_z", "server_speed", "layers"])
    prev = None
    for s in states:
        p = at(col, s["arrive"] - d)
        if p is None:
            continue
        sp = 0.0 if prev is None or s["t"] == prev["t"] else math.dist(s["s"][:2], prev["s"][:2]) / ((s["t"] - prev["t"]) / 1000)
        prev = s
        utc = datetime.datetime.fromtimestamp(s["t"] / 1000, datetime.timezone.utc).strftime("%H:%M:%S.%f")[:-3]
        w.writerow([utc, s["n"], f"{math.dist(p[:2], s['s'][:2]):.3f}", f"{p[2] - s['s'][2]:+.3f}",
                    *(f"{v:.3f}" for v in s["s"]), *(f"{v:.3f}" for v in p), f"{sp:.2f}", s["layers"]])
print("wrote", out_path, "with copy", col, "d", d)
