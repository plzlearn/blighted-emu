// SPDX-License-Identifier: AGPL-3.0-or-later
// A pannable, zoomable world map on a canvas: the tiles of `content-tool map-tiles`, with places,
// players, mobs and a picked point on top, and (if wanted) the sims' cells under them. World x is east, y north, in meters. Used by the Live
// map page and the Players page's teleport picker.

// Pixels a tile is drawn at when choosing a level (the tiles are about this size).
export const TILE_PX = 256;
const MIN_MPP = 0.25;
const PICK_RADIUS_PX = 10;
const DRAG_PX = 4;

// Screen pixel of world point (x, y) in `view` {cx, cy, mpp, width, height}.
export function worldToScreen(view, x, y) {
  return [view.width / 2 + (x - view.cx) / view.mpp, view.height / 2 - (y - view.cy) / view.mpp];
}

// World point of screen pixel (px, py).
export function screenToWorld(view, px, py) {
  return [view.cx + (px - view.width / 2) * view.mpp, view.cy - (py - view.height / 2) * view.mpp];
}

// `view` zoomed by `factor` (above 1 zooms out) about screen pixel (px, py), kept between
// MIN_MPP and the whole world on screen.
export function zoomAt(view, px, py, factor, worldM) {
  const maxMpp = worldM / Math.min(view.width, view.height);
  const mpp = Math.min(maxMpp, Math.max(MIN_MPP, view.mpp * factor));
  const [x, y] = screenToWorld(view, px, py);
  const zoomed = { ...view, mpp };
  const [nx, ny] = screenToWorld(zoomed, px, py);
  return { ...zoomed, cx: zoomed.cx + (x - nx), cy: zoomed.cy + (y - ny) };
}

// The level whose tiles best fit `mpp`: the finest one that is not sharper than the screen.
export function levelFor(index, mpp) {
  const levels = [...index.levels].sort((a, b) => a.level - b.level);
  for (const level of levels) {
    if (level.tile_m / TILE_PX >= mpp * 0.75) return level;
  }
  return levels[levels.length - 1];
}

// The world square {x, y, size} (x, y its south-west corner) of tile (row, column).
export function tileSquare(index, level, row, column) {
  const size = level.tile_m;
  const south = index.y_index_north_up ? index.world_m - (row + 1) * size : row * size;
  return { x: column * size, y: south, size };
}

// The tiles of `level` that `view` shows, as {row, column}.
export function visibleTiles(view, index, level) {
  const [west, north] = screenToWorld(view, 0, 0);
  const [east, south] = screenToWorld(view, view.width, view.height);
  const size = level.tile_m;
  const clampColumn = (value) => Math.min(level.columns - 1, Math.max(0, value));
  const clampRow = (value) => Math.min(level.rows - 1, Math.max(0, value));
  const rowOf = (y) => (index.y_index_north_up ? Math.floor((index.world_m - y) / size) : Math.floor(y / size));
  const [rowA, rowB] = [rowOf(south), rowOf(north)];
  const tiles = [];
  for (let row = clampRow(Math.min(rowA, rowB)); row <= clampRow(Math.max(rowA, rowB)); row += 1) {
    for (let column = clampColumn(Math.floor(west / size)); column <= clampColumn(Math.floor(east / size)); column += 1) {
      tiles.push({ row, column });
    }
  }
  return tiles;
}

// The thing nearest to screen pixel (px, py) within `radius` pixels, of `items` with x and y.
export function nearestOnScreen(view, items, px, py, radius = PICK_RADIUS_PX) {
  let best = null;
  let bestDistance = radius;
  for (const item of items) {
    const [sx, sy] = worldToScreen(view, item.x, item.y);
    const distance = Math.hypot(sx - px, sy - py);
    if (distance <= bestDistance) {
      best = item;
      bestDistance = distance;
    }
  }
  return best;
}

// The colors of the sims' cells: the dark steps of the panel's categorical palette without blue,
// which the player dots use. A sim keeps its color while others come and go (see simColor).
export const SIM_COLORS = ["#e76624", "#00a888", "#d28e05", "#e24d8b", "#0aac23", "#9887ef", "#eb6263"];

// The color of sim `id`: by the number its id ends in (sim-3 is the third color), else by a hash
// of the id, so the color follows the sim and not its place in the list.
export function simColor(id) {
  const number = /(\d+)$/.exec(id ?? "");
  if (number) return SIM_COLORS[(Number(number[1]) + SIM_COLORS.length - 1) % SIM_COLORS.length];
  let hash = 0;
  for (const char of String(id ?? "")) hash = (hash * 31 + char.charCodeAt(0)) >>> 0;
  return SIM_COLORS[hash % SIM_COLORS.length];
}

// The short name of a sim id for the map ("sim-2" of "8d0f…/sim-2").
export function simLabel(id) {
  const text = String(id ?? "");
  return text.slice(text.lastIndexOf("/") + 1) || text;
}

// The cells of the director's cell table `table` as {x, y, size, sim} (x, y the south-west
// corner; sim the owner's id, null for a cell nobody holds). Row 0 is the south edge.
export function cellsOf(table) {
  if (!table || !(table.cell_size_m > 0)) return [];
  const cells = [];
  for (let row = 0; row < table.rows; row += 1) {
    for (let column = 0; column < table.columns; column += 1) {
      const owner = table.owners[row * table.columns + column];
      const sim = owner === null || owner === undefined ? null : (table.sims[owner]?.id ?? null);
      cells.push({ x: column * table.cell_size_m, y: row * table.cell_size_m, size: table.cell_size_m, sim });
    }
  }
  return cells;
}

// The id of the sim that owns world point (x, y) in `table`, or null.
export function simAt(table, x, y) {
  if (!table || !(table.cell_size_m > 0) || x < 0 || y < 0) return null;
  const column = Math.floor(x / table.cell_size_m);
  const row = Math.floor(y / table.cell_size_m);
  if (column >= table.columns || row >= table.rows) return null;
  const owner = table.owners[row * table.columns + column];
  return owner === null || owner === undefined ? null : (table.sims[owner]?.id ?? null);
}

// Each sim of `table` with its cell count, in the table's order.
export function simCellCounts(table) {
  const counts = new Map((table?.sims ?? []).map((slot) => [slot.id, 0]));
  for (const cell of cellsOf(table)) {
    if (cell.sim !== null) counts.set(cell.sim, (counts.get(cell.sim) ?? 0) + 1);
  }
  return [...counts].map(([id, cells]) => ({ id, cells }));
}

const PLACE_STYLE = {
  settlement: { shape: "square", size: 7, labelBelow: 12 },
  outpost: { shape: "diamond", size: 7, labelBelow: 12 },
  fort: { shape: "triangle", size: 6, labelBelow: 6 },
  shrine: { shape: "circle", size: 3, labelBelow: 2.5 },
  expedition: { shape: "ring", size: 5, labelBelow: 4 },
  trial: { shape: "ring", size: 4, labelBelow: 3 },
  raid: { shape: "ring", size: 5, labelBelow: 4 },
};

// A map in `container`; `onClick({x, y, player})` and `onHover({x, y})` get world points.
export function createMap(container, { index, onClick, onHover } = {}) {
  const canvas = document.createElement("canvas");
  canvas.className = "map-canvas";
  canvas.tabIndex = 0;
  canvas.setAttribute("role", "img");
  canvas.setAttribute("aria-label", "World map");
  container.append(canvas);
  const tiles = new Map();
  let data = { players: [], mobs: [], places: [], selected: null, pick: null, showLabels: true, cells: null };
  let view = { cx: index.world_m / 2, cy: index.world_m / 2, mpp: 8, width: 1, height: 1 };
  let frame = 0;

  function tileImage(level, row, column) {
    const key = `${level}/${row}/${column}`;
    let entry = tiles.get(key);
    if (!entry) {
      const image = new Image();
      entry = { image, ready: false, failed: false };
      image.onload = () => {
        entry.ready = true;
        redraw();
      };
      image.onerror = () => {
        entry.failed = true;
      };
      image.src = `/api/map/tiles/${key}`;
      tiles.set(key, entry);
    }
    return entry;
  }

  function resize() {
    const box = container.getBoundingClientRect();
    view = { ...view, width: Math.max(1, box.width), height: Math.max(1, box.height) };
    const ratio = window.devicePixelRatio || 1;
    canvas.width = Math.round(view.width * ratio);
    canvas.height = Math.round(view.height * ratio);
    canvas.style.width = `${view.width}px`;
    canvas.style.height = `${view.height}px`;
    redraw();
  }

  function redraw() {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      draw();
    });
  }

  function draw() {
    const context = canvas.getContext("2d");
    const ratio = window.devicePixelRatio || 1;
    context.setTransform(ratio, 0, 0, ratio, 0, 0);
    context.fillStyle = "#0b1218";
    context.fillRect(0, 0, view.width, view.height);
    context.imageSmoothingEnabled = true;
    const wanted = levelFor(index, view.mpp);
    // Coarser levels first, so a tile that is still loading shows its parent's picture.
    const levels = [...index.levels].filter((level) => level.level >= wanted.level).sort((a, b) => b.level - a.level);
    for (const level of levels) {
      const near = level.level <= wanted.level + 1;
      for (const { row, column } of visibleTiles(view, index, level)) {
        const key = `${level.level}/${row}/${column}`;
        const entry = near ? tileImage(level.level, row, column) : tiles.get(key);
        if (!entry || !entry.ready) continue;
        const square = tileSquare(index, level, row, column);
        const [left, top] = worldToScreen(view, square.x, square.y + square.size);
        const edge = square.size / view.mpp;
        context.drawImage(entry.image, Math.floor(left), Math.floor(top), Math.ceil(edge) + 1, Math.ceil(edge) + 1);
      }
    }
    drawCells(context);
    drawMobs(context);
    drawPlaces(context);
    drawPlayers(context);
    drawPick(context);
  }

  // Each cell of the cell table: a light wash and an inset outline in its sim's color (so two
  // sims' cells side by side keep a gap), and the sim's name in the middle when the cell is big
  // enough on screen. A cell no sim holds gets a gray hatch.
  function drawCells(context) {
    if (!data.cells) return;
    context.font = "600 13px 'Segoe UI', system-ui, sans-serif";
    context.textAlign = "center";
    context.textBaseline = "middle";
    for (const cell of cellsOf(data.cells)) {
      const [left, top] = worldToScreen(view, cell.x, cell.y + cell.size);
      const edge = cell.size / view.mpp;
      if (left > view.width || top > view.height || left + edge < 0 || top + edge < 0) continue;
      if (cell.sim === null) {
        context.save();
        context.beginPath();
        context.rect(left, top, edge, edge);
        context.clip();
        context.strokeStyle = "rgba(160, 160, 160, 0.35)";
        context.lineWidth = 1;
        context.beginPath();
        for (let offset = -edge; offset < edge; offset += 12) {
          context.moveTo(left + offset, top + edge);
          context.lineTo(left + offset + edge, top);
        }
        context.stroke();
        context.restore();
        continue;
      }
      const color = simColor(cell.sim);
      context.globalAlpha = 0.2;
      context.fillStyle = color;
      context.fillRect(left, top, edge, edge);
      context.globalAlpha = 0.9;
      context.strokeStyle = color;
      context.lineWidth = 2;
      context.strokeRect(left + 2, top + 2, Math.max(0, edge - 4), Math.max(0, edge - 4));
      context.globalAlpha = 1;
      if (edge >= 56) {
        const label = simLabel(cell.sim);
        context.lineWidth = 3;
        context.strokeStyle = "#12100d";
        context.strokeText(label, left + edge / 2, top + edge / 2);
        context.fillStyle = "#ffffff";
        context.fillText(label, left + edge / 2, top + edge / 2);
      }
    }
  }

  function drawMobs(context) {
    if (!data.mobs?.length) return;
    context.fillStyle = "#e24d8b";
    for (const [x, y] of data.mobs) {
      const [sx, sy] = worldToScreen(view, x, y);
      if (sx < -2 || sy < -2 || sx > view.width + 2 || sy > view.height + 2) continue;
      context.fillRect(sx - 1, sy - 1, 2, 2);
    }
  }

  function drawPlaces(context) {
    context.font = "11px 'Segoe UI', system-ui, sans-serif";
    context.textAlign = "center";
    context.textBaseline = "top";
    for (const place of data.places) {
      const style = PLACE_STYLE[place.kind] || PLACE_STYLE.trial;
      const [sx, sy] = worldToScreen(view, place.x, place.y);
      if (sx < -40 || sy < -20 || sx > view.width + 40 || sy > view.height + 20) continue;
      context.fillStyle = "#e9dfc8";
      context.strokeStyle = "#12100d";
      context.lineWidth = 2;
      shape(context, style.shape, sx, sy, style.size);
      if (data.showLabels && view.mpp <= style.labelBelow) {
        context.lineWidth = 3;
        context.strokeText(place.name, sx, sy + style.size + 2);
        context.fillText(place.name, sx, sy + style.size + 2);
      }
    }
  }

  function drawPlayers(context) {
    context.font = "12px 'Segoe UI', system-ui, sans-serif";
    context.textAlign = "left";
    context.textBaseline = "middle";
    for (const player of data.players) {
      const [sx, sy] = worldToScreen(view, player.x, player.y);
      if (sx < -40 || sy < -20 || sx > view.width + 200 || sy > view.height + 20) continue;
      const chosen = data.selected && player.name === data.selected;
      if (chosen) {
        context.strokeStyle = "#d4ae5c";
        context.lineWidth = 2;
        context.beginPath();
        context.arc(sx, sy, 11, 0, Math.PI * 2);
        context.stroke();
      }
      context.fillStyle = player.bot ? "#8a8170" : player.dead ? "#dc3c3d" : "#338ced";
      context.strokeStyle = "#12100d";
      context.lineWidth = 2;
      context.beginPath();
      context.arc(sx, sy, player.bot ? 4 : 6, 0, Math.PI * 2);
      context.fill();
      context.stroke();
      if (chosen || (!player.bot && view.mpp <= 16)) {
        context.lineWidth = 3;
        context.strokeText(player.name, sx + 9, sy);
        context.fillStyle = "#ffffff";
        context.fillText(player.name, sx + 9, sy);
      }
    }
  }

  function drawPick(context) {
    if (!data.pick) return;
    const [sx, sy] = worldToScreen(view, data.pick.x, data.pick.y);
    context.strokeStyle = "#12100d";
    context.lineWidth = 4;
    cross(context, sx, sy);
    context.strokeStyle = "#fbb315";
    context.lineWidth = 2;
    cross(context, sx, sy);
  }

  function cross(context, sx, sy) {
    context.beginPath();
    context.moveTo(sx - 10, sy);
    context.lineTo(sx + 10, sy);
    context.moveTo(sx, sy - 10);
    context.lineTo(sx, sy + 10);
    context.stroke();
  }

  // Dragging pans, the wheel zooms, a click without a drag picks.
  let drag = null;
  canvas.addEventListener("pointerdown", (event) => {
    canvas.setPointerCapture(event.pointerId);
    drag = { x: event.clientX, y: event.clientY, start: view, moved: false };
  });
  canvas.addEventListener("pointermove", (event) => {
    const box = canvas.getBoundingClientRect();
    const px = event.clientX - box.left;
    const py = event.clientY - box.top;
    if (drag) {
      const dx = event.clientX - drag.x;
      const dy = event.clientY - drag.y;
      if (Math.hypot(dx, dy) > DRAG_PX) drag.moved = true;
      if (drag.moved) {
        view = { ...view, cx: drag.start.cx - dx * view.mpp, cy: drag.start.cy + dy * view.mpp };
        redraw();
      }
    }
    if (onHover) {
      const [x, y] = screenToWorld(view, px, py);
      onHover({ x, y });
    }
  });
  canvas.addEventListener("pointerup", (event) => {
    const wasDrag = drag?.moved;
    drag = null;
    if (wasDrag || !onClick) return;
    const box = canvas.getBoundingClientRect();
    const px = event.clientX - box.left;
    const py = event.clientY - box.top;
    const [x, y] = screenToWorld(view, px, py);
    onClick({ x, y, player: nearestOnScreen(view, data.players, px, py) });
  });
  canvas.addEventListener(
    "wheel",
    (event) => {
      event.preventDefault();
      const box = canvas.getBoundingClientRect();
      view = zoomAt(view, event.clientX - box.left, event.clientY - box.top, event.deltaY > 0 ? 1.25 : 0.8, index.world_m);
      redraw();
    },
    { passive: false },
  );
  canvas.addEventListener("keydown", (event) => {
    const step = 80 * view.mpp;
    const moves = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, step], ArrowDown: [0, -step] };
    if (moves[event.key]) {
      view = { ...view, cx: view.cx + moves[event.key][0], cy: view.cy + moves[event.key][1] };
    } else if (event.key === "+" || event.key === "=") {
      view = zoomAt(view, view.width / 2, view.height / 2, 0.8, index.world_m);
    } else if (event.key === "-") {
      view = zoomAt(view, view.width / 2, view.height / 2, 1.25, index.world_m);
    } else {
      return;
    }
    event.preventDefault();
    redraw();
  });

  const observer = new ResizeObserver(resize);
  observer.observe(container);
  resize();
  view = { ...view, mpp: index.world_m / Math.min(view.width, view.height) };

  return {
    setData(next) {
      data = { ...data, ...next };
      redraw();
    },
    centerOn(x, y, mpp) {
      view = { ...view, cx: x, cy: y, mpp: mpp ?? Math.min(view.mpp, 4) };
      redraw();
    },
    destroy() {
      observer.disconnect();
      cancelAnimationFrame(frame);
      canvas.remove();
    },
  };
}

function shape(context, kind, x, y, size) {
  context.beginPath();
  if (kind === "square") {
    context.rect(x - size, y - size, size * 2, size * 2);
  } else if (kind === "diamond") {
    context.moveTo(x, y - size - 1);
    context.lineTo(x + size + 1, y);
    context.lineTo(x, y + size + 1);
    context.lineTo(x - size - 1, y);
    context.closePath();
  } else if (kind === "triangle") {
    context.moveTo(x, y - size - 1);
    context.lineTo(x + size + 1, y + size);
    context.lineTo(x - size - 1, y + size);
    context.closePath();
  } else if (kind === "ring") {
    context.arc(x, y, size, 0, Math.PI * 2);
    context.stroke();
    context.lineWidth = 1.5;
    context.strokeStyle = "#e9dfc8";
    context.stroke();
    return;
  } else {
    context.arc(x, y, size, 0, Math.PI * 2);
  }
  context.stroke();
  context.fill();
}
