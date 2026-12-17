"""Client position trace for the rubber banding work (ProjectNP, 2026-12-15).

Attaches with frida to the running BlightedNewWorld.exe and reads memory only: no hook, no write.

  ctrace.py scan X Y Z          find every x, y, z float triple near the server's place
                                (adjacent floats, or 16 bytes apart as in a 3x4 matrix);
                                writes candidates.json
  ctrace.py refine X Y Z        keep the candidates that now read near the new place
  ctrace.py show                print what each candidate reads now
  ctrace.py trace OUT.csv [S]   sample every candidate about every 2 ms for S seconds
                                (default 120) and write each change with the local time

Run it with the capture app's Python: python.exe -I ctrace.py ...
"""

import csv
import json
import os
import struct
import sys
import time

import frida

PROCESS = "BlightedNewWorld.exe"
HERE = os.path.dirname(os.path.abspath(__file__))
CANDIDATES = os.path.join(HERE, "candidates.json")
TOLERANCE_M = 0.5

AGENT = r"""
function f32(p) { try { return p.readFloat(); } catch (e) { return NaN; } }
function near(a, b, tol) { return Math.abs(a - b) <= tol; }
// The distinct top three bytes (little endian bytes 1..3) of every f32 in [v - tol, v + tol].
function prefixes(v, tol) {
  const out = new Set();
  const buf = new ArrayBuffer(4), view = new DataView(buf);
  for (let x = v - tol; x <= v + tol; x += tol / 2000) {
    view.setFloat32(0, x, true);
    const b = new Uint8Array(buf);
    out.add(('0' + b[1].toString(16)).slice(-2) + ' ' + ('0' + b[2].toString(16)).slice(-2) + ' ' + ('0' + b[3].toString(16)).slice(-2));
  }
  return Array.from(out);
}
const LAYOUTS = [["adjacent", 4], ["matrix", 16]];
// Scans a copied block of n floats; writes the float index and layout (1 adjacent, 4 matrix)
// of each x, y, z match to out (pairs of u32); returns the match count.
const cm = new CModule(`
int scan(const float *p, unsigned int n, float xlo, float xhi, float ylo, float yhi,
         float zlo, float zhi, unsigned int *out, int max) {
  int found = 0;
  for (unsigned int i = 0; i + 8 < n; i++) {
    float x = p[i];
    if (x < xlo || x > xhi) continue;
    if (p[i+1] >= ylo && p[i+1] <= yhi && p[i+2] >= zlo && p[i+2] <= zhi && found < max) {
      out[2*found] = i; out[2*found+1] = 1; found++;
    }
    if (p[i+4] >= ylo && p[i+4] <= yhi && p[i+8] >= zlo && p[i+8] <= zhi && found < max) {
      out[2*found] = i; out[2*found+1] = 4; found++;
    }
  }
  return found;
}
`);
const cscan = new NativeFunction(cm.scan, 'int', ['pointer', 'uint', 'float', 'float', 'float', 'float', 'float', 'float', 'pointer', 'int']);
const CHUNK = 16 * 1048576;
const MAX = 4096;
const outBuf = Memory.alloc(MAX * 8);
const inBuf = Memory.alloc(CHUNK + 64);
rpc.exports = {
  scan(x, y, z, tol) {
    const found = [];
    const ranges = Process.enumerateRanges({protection: 'rw-', coalesce: false})
      .filter(r => !r.file);
    let bytes = 0, failed = 0;
    for (const r of ranges) {
      for (let off = 0; off < r.size; off += CHUNK) {
        // Overlap 32 bytes so a triple across two chunks is still seen.
        const len = Math.min(CHUNK + 32, r.size - off);
        const base = r.base.add(off);
        let data;
        try { data = base.readByteArray(len); } catch (e) { failed++; continue; }
        bytes += len;
        inBuf.writeByteArray(data);
        const n = cscan(inBuf, Math.floor(len / 4), x - tol, x + tol, y - tol, y + tol, z - tol, z + tol, outBuf, MAX);
        for (let k = 0; k < n; k++) {
          const idx = outBuf.add(8 * k).readU32(), stride = outBuf.add(8 * k + 4).readU32() * 4;
          const a = base.add(idx * 4);
          found.push({addr: a.toString(), layout: stride === 4 ? "adjacent" : "matrix", stride: stride,
                      x: f32(a), y: f32(a.add(stride)), z: f32(a.add(2 * stride))});
        }
      }
    }
    return {found: found, scanned_mb: Math.round(bytes / 1048576), failed: failed};
  },
  read(cands) {
    return cands.map(c => { const p = ptr(c.addr); return [f32(p), f32(p.add(c.stride)), f32(p.add(2 * c.stride))]; });
  },
  trace(cands, seconds) {
    const ps = cands.map(c => [ptr(c.addr), c.stride]);
    const end = Date.now() + seconds * 1000;
    let last = null, batch = [];
    while (Date.now() < end) {
      const now = Date.now();
      const row = [];
      for (const [p, s] of ps) { row.push(f32(p), f32(p.add(s)), f32(p.add(2 * s))); }
      const key = row.join(',');
      if (key !== last) { batch.push([now].concat(row)); last = key; }
      if (batch.length >= 500) { send({rows: batch}); batch = []; }
      Thread.sleep(0.002);
    }
    send({rows: batch});
    return true;
  }
};
"""


def attach():
    session = frida.attach(PROCESS)
    script = session.create_script(AGENT)
    rows = []
    script.on("message", lambda m, d: rows.extend(m["payload"]["rows"]) if m.get("type") == "send" else print(m))
    script.load()
    return session, script, rows


def load():
    with open(CANDIDATES) as f:
        return json.load(f)


def save(cands):
    with open(CANDIDATES, "w") as f:
        json.dump(cands, f, indent=1)


def main():
    cmd = sys.argv[1]
    session, script, rows = attach()
    api = script.exports_sync
    try:
        if cmd == "scan":
            x, y, z = map(float, sys.argv[2:5])
            t = time.time()
            out = api.scan(x, y, z, TOLERANCE_M)
            seen = {}
            for c in out["found"]:
                seen.setdefault((c["addr"], c["stride"]), c)
            out["found"] = list(seen.values())
            save(out["found"])
            print(f"scanned {out['scanned_mb']} MB in {time.time() - t:.0f} s ({out['failed']} blocks unreadable): {len(out['found'])} candidates")
            for c in out["found"][:40]:
                print(c)
        elif cmd == "refine":
            x, y, z = map(float, sys.argv[2:5])
            cands = load()
            now = api.read(cands)
            keep = [dict(c, x=v[0], y=v[1], z=v[2]) for c, v in zip(cands, now)
                    if None not in v and abs(v[0] - x) <= TOLERANCE_M and abs(v[1] - y) <= TOLERANCE_M and abs(v[2] - z) <= TOLERANCE_M]
            save(keep)
            print(f"{len(keep)} of {len(cands)} candidates still match")
            for c in keep:
                print(c)
        elif cmd == "show":
            cands = load()
            for c, v in zip(cands, api.read(cands)):
                print(c["addr"], c["layout"], [round(a, 3) for a in v])
        elif cmd == "trace":
            out, seconds = sys.argv[2], float(sys.argv[3]) if len(sys.argv) > 3 else 120.0
            cands = load()
            print(f"tracing {len(cands)} candidates for {seconds:.0f} s")
            api.trace(cands, seconds)
            time.sleep(0.5)
            with open(out, "w", newline="") as f:
                w = csv.writer(f)
                w.writerow(["unix_ms"] + [f"{i}_{a}" for i in range(len(cands)) for a in "xyz"])
                w.writerows(rows)
            print(f"wrote {len(rows)} rows to {out}")
    finally:
        session.detach()


if __name__ == "__main__":
    main()
