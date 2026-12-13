// SPDX-License-Identifier: AGPL-3.0-or-later
import assert from "node:assert/strict";
import test from "node:test";

import {
  OTHER_COLOR,
  SERIES_COLORS,
  colorsOf,
  emptyStore,
  formatMs,
  formatRate,
  lastTime,
  merge,
  nearest,
  niceScale,
  seriesOf,
  tickStatus,
  tiles,
} from "./perf-model.js";

const view = (nowMs, servers) => ({ now_ms: nowMs, interval_ms: 2000, history_ms: 10000, budget_ms: 33, servers });

test("merge appends only newer points and drops what is older than the history", () => {
  const store = emptyStore();
  merge(store, view(4000, [{ name: "sim-1", kind: "sim", points: [{ t: 2000 }, { t: 4000 }] }]));
  merge(store, view(6000, [{ name: "sim-1", kind: "sim", points: [{ t: 4000 }, { t: 6000 }] }]));
  assert.deepEqual(store.servers.get("sim-1").points.map((point) => point.t), [2000, 4000, 6000]);
  assert.equal(lastTime(store), 6000);
  merge(store, view(15000, [{ name: "edge", kind: "other", points: [{ t: 15000 }] }]));
  assert.deepEqual(store.servers.get("sim-1").points.map((point) => point.t), [6000]);
  merge(store, view(30000, [{ name: "edge", kind: "other", points: [{ t: 30000 }] }]));
  assert.equal(store.servers.has("sim-1"), false);
  assert.deepEqual(store.order, ["edge"]);
});

test("a server keeps its colour by its place in the stack", () => {
  const colors = colorsOf(["edge", "director", "social", "sim-tutorial", "sim-1", "sim-2", "gateway", "x", "y"]);
  assert.equal(colors.get("edge"), SERIES_COLORS[0]);
  assert.equal(colors.get("sim-1"), SERIES_COLORS[4]);
  assert.equal(colors.get("y"), OTHER_COLOR);
});

test("missing values are gaps in a series", () => {
  const server = { points: [{ t: 1, players: 2 }, { t: 2 }, { t: 3, players: 0 }] };
  assert.deepEqual(seriesOf(server, "players", 2), [
    [2, null],
    [3, 0],
  ]);
  assert.deepEqual(nearest(seriesOf(server, "players"), 2.4), [2, null]);
});

test("tiles take the director's players and the worst sim tick", () => {
  const store = emptyStore();
  merge(
    store,
    view(2000, [
      { name: "director", kind: "director", points: [{ t: 2000, up: true, players: 5, cpu: 1, mem: 100 }] },
      { name: "sim-1", kind: "sim", points: [{ t: 2000, up: true, players: 3, tick_p99_ms: 10, late_s: 0.5, cpu: 50, mem: 1000 }] },
      { name: "sim-2", kind: "sim", points: [{ t: 2000, up: false }] },
      { name: "gateway", kind: "gateway", points: [{ t: 2000, up: true, bytes_in_s: 10, connections: 4 }] },
    ]),
  );
  const result = tiles(store);
  assert.equal(result.players, 5);
  assert.equal(result.worstTickP99, 10);
  assert.equal(result.lateTicks, 0.5);
  assert.equal(result.connections, 4);
  assert.equal(result.cpu, 51);
  assert.equal(result.memory, 1100);
  assert.deepEqual(result.down, ["sim-2"]);
});

test("axis tops are round numbers", () => {
  assert.deepEqual(niceScale(33), { max: 40, step: 10 });
  assert.deepEqual(niceScale(7.3), { max: 8, step: 2 });
  assert.deepEqual(niceScale(0), { max: 1, step: 0.25 });
  assert.deepEqual(niceScale(1.2 * 1024 ** 3, 4, true), { max: 1.5 * 1024 ** 3, step: 0.5 * 1024 ** 3 });
  assert.deepEqual(niceScale(14 * 1024, 4, true), { max: 15 * 1024, step: 5 * 1024 });
});

test("formats and tick status", () => {
  assert.equal(formatMs(1.234), "1.23 ms");
  assert.equal(formatMs(null), "–");
  assert.equal(formatMs(0), "0 ms");
  assert.equal(formatRate(2048), "2.0 KB/s");
  assert.equal(formatRate(500), "500 B/s");
  assert.equal(tickStatus(10, 33), "good");
  assert.equal(tickStatus(30, 33), "warning");
  assert.equal(tickStatus(40, 33), "critical");
});
