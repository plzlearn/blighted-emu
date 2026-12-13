// SPDX-License-Identifier: AGPL-3.0-or-later
// The performance dashboard: headline tiles, line charts per sim and per server (tick times,
// players, bandwidth, CPU, memory), and a table of every server's newest numbers.
import { api, element, toast } from "./api.js";
import { formatBytes, formatPercent } from "./console-model.js";
import {
  RANGES,
  colorsOf,
  emptyStore,
  formatCount,
  formatMs,
  formatRate,
  formatTime,
  lastTime,
  latest,
  maxOf,
  merge,
  nearest,
  niceScale,
  seriesOf,
  serversOfKind,
  tickStatus,
  tiles,
} from "./perf-model.js";

const STATUS_LABEL = { good: "OK", warning: "High", critical: "Over budget" };
const STATUS_ICON = { good: "●", warning: "▲", critical: "■" };
const PART_COLORS = ["#338ced", "#e76624", "#00a888", "#d28e05", "#e24d8b"];

export function mountPerformance(root) {
  let store = emptyStore();
  let range = RANGES[1];
  let timer = 0;
  let stopped = false;

  const rangeButtons = RANGES.map((candidate) =>
    element(
      "button",
      {
        type: "button",
        class: "seg",
        "aria-pressed": String(candidate === range),
        onclick: () => {
          range = candidate;
          for (const button of rangeButtons) button.setAttribute("aria-pressed", String(button.dataset.range === range.id));
          render();
        },
        "data-range": candidate.id,
      },
      candidate.label,
    ),
  );

  const banner = element("div", { class: "banner warn hidden" });
  const tileRow = element("div", { class: "tiles" });
  const charts = {
    tickAvg: chart("Tick time, mean per sim", "Mean milliseconds per tick since the last read. The dashed line is the tick budget.", formatMs),
    tickP99: chart("Tick time, 99th percentile per sim", "The histogram bucket that 99 % of ticks fit in.", formatMs),
    players: chart("Players per sim", null, (value) => formatCount(value)),
    bandwidth: chart("Gateway bandwidth", "Bytes per second to and from clients.", formatRate),
    cpu: chart("CPU per server", "% of one core.", formatPercent),
    memory: chart("Memory per server", "Resident memory.", formatBytes),
  };
  const tableBody = element("tbody");
  const partsBody = element("div", { class: "parts-list" });

  root.append(
    element(
      "div",
      { class: "page-head" },
      element("h1", {}, "Performance"),
      element("div", { class: "spacer" }),
      element("div", { class: "seg-group", role: "group", "aria-label": "Time range" }, ...rangeButtons),
    ),
    banner,
    tileRow,
    element("div", { class: "grid-2 even" }, charts.tickAvg.card, charts.tickP99.card),
    element("div", { class: "grid-2 even" }, charts.players.card, charts.bandwidth.card),
    element("div", { class: "grid-2 even" }, charts.cpu.card, charts.memory.card),
    element(
      "div",
      { class: "card" },
      element("div", { class: "card-head" }, element("h2", {}, "Servers now")),
      element(
        "table",
        {},
        element(
          "thead",
          {},
          element(
            "tr",
            {},
            element("th", {}, "Server"),
            element("th", {}, "Status"),
            element("th", { class: "num" }, "CPU"),
            element("th", { class: "num" }, "Memory"),
            element("th", { class: "num" }, "Players"),
            element("th", { class: "num" }, "Tick mean"),
            element("th", { class: "num" }, "Tick p99"),
            element("th", { class: "num" }, "Late ticks/s"),
            element("th", {}, "More"),
          ),
        ),
        tableBody,
      ),
    ),
    element(
      "div",
      { class: "card" },
      element(
        "div",
        { class: "card-head" },
        element("h2", {}, "Where a tick goes"),
        element("span", { class: "muted" }, "mean ms per tick, by part, since the last read"),
      ),
      partsBody,
    ),
  );

  async function poll() {
    if (stopped) return;
    try {
      const after = lastTime(store);
      const view = await api(`/api/perf${after ? `?after=${after}` : ""}`);
      merge(store, view);
      banner.classList.add("hidden");
      render();
    } catch (failure) {
      if (failure.status === 404) {
        banner.textContent = "The performance dashboard is off: add a [performance] section to config/np-panel.toml.";
        banner.classList.remove("hidden");
      } else if (failure.status !== 401) {
        toast(failure.message, true);
      }
    }
    if (!stopped) timer = setTimeout(poll, store.intervalMs || 2000);
  }

  function render() {
    const colors = colorsOf(store.order);
    const to = store.nowMs || Date.now();
    const from = to - Math.min(range.ms, store.historyMs);
    const sims = serversOfKind(store, "sim");
    const all = store.order.map((name) => store.servers.get(name));
    const base = { interval: store.intervalMs };
    const lines = (servers, field) =>
      servers.map((server) => ({ name: server.name, color: colors.get(server.name), points: seriesOf(server, field, from) }));

    renderTiles();
    charts.tickAvg.draw(lines(sims, "tick_avg_ms"), from, to, { ...base, budget: store.budgetMs });
    charts.tickP99.draw(lines(sims, "tick_p99_ms"), from, to, { ...base, budget: store.budgetMs });
    charts.players.draw(lines(sims, "players"), from, to, { ...base, min: 4, integer: true });
    const gateway = serversOfKind(store, "gateway")[0];
    charts.bandwidth.draw(
      gateway
        ? [
            { name: "to clients", color: "#338ced", points: seriesOf(gateway, "bytes_out_s", from) },
            { name: "from clients", color: "#e76624", points: seriesOf(gateway, "bytes_in_s", from) },
          ]
        : [],
      from,
      to,
      { ...base, min: 1024, binary: true },
    );
    charts.cpu.draw(lines(all, "cpu"), from, to, { ...base, min: 10 });
    charts.memory.draw(lines(all, "mem"), from, to, { ...base, min: 64 * 1024 * 1024, binary: true });
    renderTable(all, colors);
    renderParts(sims, colors);
  }

  function renderTiles() {
    const now = tiles(store);
    const status = tickStatus(now.worstTickP99, store.budgetMs);
    tileRow.replaceChildren(
      tile("Players online", formatCount(now.players)),
      tile(
        "Worst tick p99",
        formatMs(now.worstTickP99),
        status ? `${STATUS_ICON[status]} ${STATUS_LABEL[status]} · budget ${formatMs(store.budgetMs)}` : `budget ${formatMs(store.budgetMs)}`,
        status,
      ),
      tile("Late ticks", now.lateTicks === null ? "–" : `${formatCount(now.lateTicks, 2)}/s`, "all sims"),
      tile("Bandwidth out", formatRate(now.bytesOut), `in ${formatRate(now.bytesIn)}`),
      tile(
        "Connections",
        formatCount(now.connections),
        now.roundTrip === null ? null : `round trip ${formatMs(now.roundTrip)}`,
      ),
      tile("CPU, all servers", formatPercent(now.cpu), "of one core"),
      tile("Memory, all servers", formatBytes(now.memory)),
    );
    if (now.down.length) {
      banner.textContent = `Metrics page not answering: ${now.down.join(", ")}.`;
      banner.classList.remove("hidden");
    }
  }

  function renderTable(all, colors) {
    tableBody.replaceChildren(
      ...all.map((server) => {
        const point = latest(server) || {};
        const status = tickStatus(point.tick_p99_ms, store.budgetMs);
        return element(
          "tr",
          {},
          element("td", {}, element("span", { class: "swatch", style: `background:${colors.get(server.name)}` }), server.name),
          element("td", {}, upCell(point)),
          element("td", { class: "num" }, formatPercent(point.cpu)),
          element("td", { class: "num" }, formatBytes(point.mem)),
          element("td", { class: "num" }, formatCount(point.players)),
          element("td", { class: "num" }, formatMs(point.tick_avg_ms)),
          element(
            "td",
            { class: `num ${status ? `status-${status}` : ""}` },
            status && status !== "good" ? `${STATUS_ICON[status]} ` : "",
            formatMs(point.tick_p99_ms),
          ),
          element("td", { class: "num" }, point.late_s === undefined ? "–" : formatCount(point.late_s, 2)),
          element("td", { class: "muted" }, more(server.kind, point)),
        );
      }),
    );
  }

  function renderParts(sims, colors) {
    const rows = sims
      .map((server) => ({ server, point: latest(server) }))
      .filter(({ point }) => point && point.parts);
    if (!rows.length) {
      partsBody.replaceChildren(element("p", { class: "muted" }, "No tick has been measured yet."));
      return;
    }
    const scale = Math.max(store.budgetMs, ...rows.map(({ point }) => Object.values(point.parts).reduce((a, b) => a + b, 0)));
    const names = Object.keys(rows[0].point.parts);
    partsBody.replaceChildren(
      element(
        "div",
        { class: "legend" },
        ...names.map((name, index) => element("span", {}, element("span", { class: "swatch", style: `background:${PART_COLORS[index % PART_COLORS.length]}` }), name)),
      ),
      ...rows.map(({ server, point }) => {
        const total = Object.values(point.parts).reduce((a, b) => a + b, 0);
        return element(
          "div",
          { class: "parts-row" },
          element("span", {}, element("span", { class: "swatch", style: `background:${colors.get(server.name)}` }), server.name),
          element(
            "div",
            { class: "parts-bar", role: "img", "aria-label": names.map((name) => `${name} ${formatMs(point.parts[name])}`).join(", ") },
            ...names.map((name, index) =>
              element("span", {
                style: `width:${(point.parts[name] / scale) * 100}%;background:${PART_COLORS[index % PART_COLORS.length]}`,
                title: `${name}: ${formatMs(point.parts[name])}`,
              }),
            ),
            element("span", { class: "budget-mark", style: `left:${(store.budgetMs / scale) * 100}%`, title: `budget ${formatMs(store.budgetMs)}` }),
          ),
          element("span", { class: "num" }, formatMs(total)),
        );
      }),
    );
  }

  const onResize = () => render();
  window.addEventListener("resize", onResize);
  poll();
  return () => {
    stopped = true;
    clearTimeout(timer);
    window.removeEventListener("resize", onResize);
  };
}

function tile(label, value, note, status) {
  return element(
    "div",
    { class: `tile ${status ? `status-${status}` : ""}` },
    element("div", { class: "tile-label" }, label),
    element("div", { class: "tile-value" }, value),
    note ? element("div", { class: "tile-note" }, note) : null,
  );
}

function upCell(point) {
  if (point.up === true) return [element("span", { class: "dot up" }), "up"];
  if (point.up === false) return [element("span", { class: "dot down" }), "no metrics"];
  return point.cpu !== undefined ? [element("span", { class: "dot up" }), "running"] : element("span", { class: "muted" }, "–");
}

function more(kind, point) {
  if (kind === "sim") {
    return point.mobs === undefined ? "" : `${formatCount(point.mobs_awake)} of ${formatCount(point.mobs)} mobs awake`;
  }
  if (kind === "gateway") {
    const parts = [];
    if (point.connections !== undefined) parts.push(`${formatCount(point.connections)} connections`);
    if (point.round_trip_ms !== undefined) parts.push(`round trip ${formatMs(point.round_trip_ms)}`);
    if (point.datagrams_out_s !== undefined) parts.push(`${formatCount(point.datagrams_out_s)} datagrams/s out`);
    return parts.join(" · ");
  }
  if (kind === "director") {
    return `${formatCount(point.sims)} sims · ${formatCount(point.instances)} instances · ${formatCount(point.queued)} queued`;
  }
  return "";
}

// A line chart card: a legend, a canvas, and a crosshair tooltip on hover.
function chart(title, note, format) {
  const legend = element("div", { class: "legend" });
  const canvas = element("canvas", { class: "chart", role: "img", "aria-label": title });
  const tip = element("div", { class: "chart-tip hidden" });
  const empty = element("div", { class: "chart-empty muted hidden" }, "No samples yet.");
  const wrap = element("div", { class: "chart-wrap" }, canvas, tip, empty);
  const card = element(
    "div",
    { class: "card" },
    element("div", { class: "card-head" }, element("h2", {}, title)),
    note ? element("div", { class: "chart-note muted" }, note) : null,
    legend,
    wrap,
  );
  let state = null;

  const PAD = { left: 64, right: 12, top: 10, bottom: 22 };

  function draw(series, from, to, options = {}) {
    state = { series, from, to, options };
    legend.replaceChildren(
      ...(series.length > 1
        ? series.map((line) => element("span", {}, element("span", { class: "swatch", style: `background:${line.color}` }), line.name))
        : []),
    );
    const hasData = series.some((line) => line.points.some(([, value]) => value !== null));
    empty.classList.toggle("hidden", hasData);
    const ratio = window.devicePixelRatio || 1;
    const width = wrap.clientWidth || 400;
    const height = 200;
    canvas.width = Math.round(width * ratio);
    canvas.height = Math.round(height * ratio);
    canvas.style.width = `${width}px`;
    canvas.style.height = `${height}px`;
    const context = canvas.getContext("2d");
    context.setTransform(ratio, 0, 0, ratio, 0, 0);
    context.clearRect(0, 0, width, height);
    const top = maxOf(series, Math.max(options.min || 0, options.budget ? options.budget * 1.1 : 0));
    const scale = niceScale(top, 4, options.binary);
    if (options.integer && scale.step < 1) {
      scale.step = 1;
      scale.max = Math.max(1, Math.ceil(scale.max));
    }
    state.scale = scale;
    state.size = { width, height };
    const x = (t) => PAD.left + ((t - from) / Math.max(1, to - from)) * (width - PAD.left - PAD.right);
    const y = (value) => PAD.top + (1 - value / scale.max) * (height - PAD.top - PAD.bottom);
    state.x = x;
    state.y = y;

    // Grid and axis labels: recessive.
    context.font = "11px 'Segoe UI', system-ui, sans-serif";
    context.fillStyle = "#a89a80";
    context.strokeStyle = "#2e281f";
    context.lineWidth = 1;
    context.textAlign = "right";
    context.textBaseline = "middle";
    for (let value = 0; value <= scale.max + 1e-9; value += scale.step) {
      const row = Math.round(y(value)) + 0.5;
      context.beginPath();
      context.moveTo(PAD.left, row);
      context.lineTo(width - PAD.right, row);
      context.stroke();
      context.fillText(format(value), PAD.left - 6, row);
    }
    context.textAlign = "center";
    context.textBaseline = "top";
    const span = to - from;
    const tickEvery = span <= 6 * 60e3 ? 60e3 : span <= 20 * 60e3 ? 5 * 60e3 : 10 * 60e3;
    for (let t = Math.ceil(from / tickEvery) * tickEvery; t <= to; t += tickEvery) {
      context.fillText(formatTime(t), x(t), height - PAD.bottom + 6);
    }

    if (options.budget) {
      context.save();
      context.strokeStyle = "#dc3c3d";
      context.setLineDash([5, 4]);
      context.beginPath();
      context.moveTo(PAD.left, Math.round(y(options.budget)) + 0.5);
      context.lineTo(width - PAD.right, Math.round(y(options.budget)) + 0.5);
      context.stroke();
      context.restore();
      context.fillStyle = "#e9dfc8";
      context.textAlign = "right";
      context.textBaseline = "bottom";
      context.fillText(`budget ${format(options.budget)}`, width - PAD.right, y(options.budget) - 3);
    }

    // Lines: 2px, broken where a value is missing.
    context.lineWidth = 2;
    context.lineJoin = "round";
    context.lineCap = "round";
    for (const line of series) {
      context.strokeStyle = line.color;
      context.beginPath();
      let drawing = false;
      for (const [t, value] of line.points) {
        if (value === null) {
          drawing = false;
          continue;
        }
        if (drawing) context.lineTo(x(t), y(value));
        else context.moveTo(x(t), y(value));
        drawing = true;
      }
      context.stroke();
    }
  }

  function hover(event) {
    if (!state || !state.x) return;
    const box = canvas.getBoundingClientRect();
    const px = event.clientX - box.left;
    const { from, to, series, size } = state;
    if (px < PAD.left || px > size.width - PAD.right) {
      leave();
      return;
    }
    const t = from + ((px - PAD.left) / (size.width - PAD.left - PAD.right)) * (to - from);
    // Only samples near the pointer: past the data the tooltip goes away.
    const reach = Math.max((state.options.interval || 2000) * 1.5, (to - from) / (size.width - PAD.left - PAD.right) * 6);
    const rows = series
      .map((line) => ({ line, pair: nearest(line.points, t) }))
      .filter(({ pair }) => pair && Math.abs(pair[0] - t) <= reach);
    if (!rows.length) {
      leave();
      return;
    }
    const at = rows[0].pair[0];
    draw(state.series, state.from, state.to, state.options);
    const context = canvas.getContext("2d");
    context.strokeStyle = "#5c4d36";
    context.lineWidth = 1;
    context.beginPath();
    context.moveTo(Math.round(state.x(at)) + 0.5, PAD.top);
    context.lineTo(Math.round(state.x(at)) + 0.5, size.height - PAD.bottom);
    context.stroke();
    for (const { line, pair } of rows) {
      if (pair[1] === null) continue;
      context.fillStyle = line.color;
      context.strokeStyle = "#1b1813";
      context.lineWidth = 2;
      context.beginPath();
      context.arc(state.x(pair[0]), state.y(pair[1]), 4, 0, Math.PI * 2);
      context.fill();
      context.stroke();
    }
    tip.replaceChildren(
      element("div", { class: "chart-tip-time" }, new Date(at).toLocaleTimeString()),
      ...rows
        .slice()
        .sort((a, b) => (b.pair[1] ?? -1) - (a.pair[1] ?? -1))
        .map(({ line, pair }) =>
          element(
            "div",
            { class: "chart-tip-row" },
            element("span", { class: "swatch", style: `background:${line.color}` }),
            element("span", {}, line.name),
            element("span", { class: "num" }, pair[1] === null ? "–" : format(pair[1])),
          ),
        ),
    );
    tip.classList.remove("hidden");
    const left = state.x(at) + 12;
    tip.style.left = `${left + tip.offsetWidth > size.width ? state.x(at) - tip.offsetWidth - 12 : left}px`;
    tip.style.top = `${PAD.top}px`;
  }

  function leave() {
    tip.classList.add("hidden");
    if (state) draw(state.series, state.from, state.to, state.options);
  }

  canvas.addEventListener("mousemove", hover);
  canvas.addEventListener("mouseleave", leave);
  return { card, draw };
}
