// SPDX-License-Identifier: AGPL-3.0-or-later
// The performance page's data: merging samples, picking colours, summing tiles, and the number
// formats and axis steps of the charts. No DOM here, so node --test can check it.

// Series colours, in this fixed order (a validated categorical palette, stepped for a dark
// surface). A server keeps its colour on every chart: the colour follows the server, by its place
// in the stack, not its place in one chart.
export const SERIES_COLORS = [
  "#338ced", // blue
  "#e76624", // orange
  "#00a888", // aqua
  "#d28e05", // yellow
  "#e24d8b", // magenta
  "#0aac23", // green
  "#9887ef", // violet
  "#eb6263", // red
];
// Colour for any server past the eighth.
export const OTHER_COLOR = "#8a8170";

export const RANGES = [
  { id: "5m", label: "5 min", ms: 5 * 60 * 1000 },
  { id: "15m", label: "15 min", ms: 15 * 60 * 1000 },
  { id: "1h", label: "1 hour", ms: 60 * 60 * 1000 },
];

// A fresh store of samples.
export function emptyStore() {
  return { servers: new Map(), order: [], nowMs: 0, intervalMs: 2000, historyMs: 3600000, budgetMs: 33 };
}

// Adds an answer of GET /api/perf to `store` and drops samples older than its history.
export function merge(store, view) {
  store.nowMs = Math.max(store.nowMs, view.now_ms || 0);
  store.intervalMs = view.interval_ms ?? store.intervalMs;
  store.historyMs = view.history_ms ?? store.historyMs;
  store.budgetMs = view.budget_ms ?? store.budgetMs;
  for (const server of view.servers || []) {
    let known = store.servers.get(server.name);
    if (!known) {
      known = { name: server.name, kind: server.kind, points: [] };
      store.servers.set(server.name, known);
      store.order.push(server.name);
    }
    known.kind = server.kind;
    const last = known.points.length ? known.points[known.points.length - 1].t : 0;
    for (const point of server.points) {
      if (point.t > last) known.points.push(point);
    }
  }
  const oldest = store.nowMs - store.historyMs;
  for (const [name, server] of store.servers) {
    const keep = server.points.findIndex((point) => point.t >= oldest);
    if (keep === -1) {
      store.servers.delete(name);
      store.order = store.order.filter((other) => other !== name);
    } else if (keep > 0) {
      server.points.splice(0, keep);
    }
  }
  return store;
}

// The newest sample time in `store`, for the next ?after=.
export function lastTime(store) {
  let last = 0;
  for (const server of store.servers.values()) {
    const point = server.points[server.points.length - 1];
    if (point && point.t > last) last = point.t;
  }
  return last;
}

// The colour of each server, by its place in `order`.
export function colorsOf(order) {
  return new Map(order.map((name, index) => [name, SERIES_COLORS[index] ?? OTHER_COLOR]));
}

// The newest sample of a server, or null.
export function latest(server) {
  return server && server.points.length ? server.points[server.points.length - 1] : null;
}

// The [t, value] pairs of `field` from `from` on; a missing value is null (a gap in the line).
export function seriesOf(server, field, from = 0) {
  return server.points.filter((point) => point.t >= from).map((point) => [point.t, point[field] ?? null]);
}

// The servers of `store` of one kind, in stack order.
export function serversOfKind(store, kind) {
  return store.order.map((name) => store.servers.get(name)).filter((server) => server && server.kind === kind);
}

// The headline numbers, from each server's newest sample.
export function tiles(store) {
  const servers = store.order.map((name) => store.servers.get(name)).filter(Boolean);
  const now = servers.map(latest).filter(Boolean);
  const sims = serversOfKind(store, "sim").map(latest).filter(Boolean);
  const director = serversOfKind(store, "director").map(latest).find(Boolean);
  const gateway = serversOfKind(store, "gateway").map(latest).find(Boolean);
  const sum = (values) => {
    const known = values.filter((value) => value !== undefined && value !== null);
    return known.length ? known.reduce((a, b) => a + b, 0) : null;
  };
  const max = (values) => {
    const known = values.filter((value) => value !== undefined && value !== null);
    return known.length ? Math.max(...known) : null;
  };
  return {
    players: director?.players ?? sum(sims.map((point) => point.players)),
    worstTickP99: max(sims.map((point) => point.tick_p99_ms)),
    worstTickAvg: max(sims.map((point) => point.tick_avg_ms)),
    lateTicks: sum(sims.map((point) => point.late_s)),
    bytesIn: gateway?.bytes_in_s ?? null,
    bytesOut: gateway?.bytes_out_s ?? null,
    connections: gateway?.connections ?? null,
    roundTrip: gateway?.round_trip_ms ?? null,
    cpu: sum(now.map((point) => point.cpu)),
    memory: sum(now.map((point) => point.mem)),
    down: servers.filter((server) => latest(server)?.up === false).map((server) => server.name),
  };
}

// A round axis top at or above `value` (1, 2 or 5 times a power of ten), and its steps. With
// `binary`, the steps are round in the 1024-based unit the value is shown in (KiB, MiB, GiB).
export function niceScale(value, steps = 4, binary = false) {
  if (!(value > 0)) return { max: 1, step: 0.25 };
  if (binary && value >= 1024) {
    const unit = 1024 ** Math.min(4, Math.floor(Math.log(value) / Math.log(1024)));
    const scaled = niceScale(value / unit, steps);
    return { max: scaled.max * unit, step: scaled.step * unit };
  }
  const raw = value / steps;
  const power = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * power).find((candidate) => candidate >= raw);
  return { max: Math.ceil(value / step - 1e-9) * step, step };
}

// The largest non-null value of several series, or 0.
export function maxOf(seriesList, floor = 0) {
  let max = floor;
  for (const series of seriesList) {
    for (const [, value] of series.points) if (value !== null && value > max) max = value;
  }
  return max;
}

// The pair nearest to time `t` in a series, or null.
export function nearest(points, t) {
  let best = null;
  for (const pair of points) {
    if (best === null || Math.abs(pair[0] - t) < Math.abs(best[0] - t)) best = pair;
  }
  return best;
}

export function formatMs(value) {
  if (value === null || value === undefined) return "–";
  if (value === 0) return "0 ms";
  if (value >= 100) return `${Math.round(value)} ms`;
  if (value >= 10) return `${value.toFixed(1)} ms`;
  return `${value.toFixed(2)} ms`;
}

export function formatRate(bytesPerSecond) {
  if (bytesPerSecond === null || bytesPerSecond === undefined) return "–";
  const units = ["B/s", "KB/s", "MB/s", "GB/s"];
  let value = bytesPerSecond;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value >= 100 || unit === 0 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

export function formatCount(value, digits = 0) {
  if (value === null || value === undefined) return "–";
  return value.toLocaleString("en-US", { maximumFractionDigits: digits, minimumFractionDigits: 0 });
}

// The x-axis label of a time.
export function formatTime(ms) {
  const date = new Date(ms);
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

// How a tick time stands against the budget: good, warning (over 75 %) or critical (over it).
export function tickStatus(ms, budgetMs) {
  if (ms === null || ms === undefined) return null;
  if (ms > budgetMs) return "critical";
  if (ms > budgetMs * 0.75) return "warning";
  return "good";
}
