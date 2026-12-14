// SPDX-License-Identifier: AGPL-3.0-or-later
import assert from "node:assert/strict";
import test from "node:test";

import { SIM_COLORS, cellsOf, levelFor, nearestOnScreen, screenToWorld, simAt, simCellCounts, simColor, simLabel, tileSquare, visibleTiles, worldToScreen, zoomAt } from "./map-view.js";

const index = {
  world_m: 1024,
  y_index_north_up: false,
  levels: [
    { level: 1, tile_m: 256, columns: 4, rows: 4 },
    { level: 2, tile_m: 512, columns: 2, rows: 2 },
    { level: 3, tile_m: 1024, columns: 1, rows: 1 },
  ],
};

test("screen and world points convert both ways, north up", () => {
  const view = { cx: 500, cy: 500, mpp: 2, width: 200, height: 100 };
  assert.deepEqual(worldToScreen(view, 500, 500), [100, 50]);
  assert.deepEqual(worldToScreen(view, 520, 510), [110, 45]);
  assert.deepEqual(screenToWorld(view, 110, 45), [520, 510]);
});

test("zooming keeps the point under the pointer and stays in range", () => {
  const view = { cx: 500, cy: 500, mpp: 2, width: 200, height: 100 };
  const zoomed = zoomAt(view, 150, 20, 0.5, 1024);
  assert.deepEqual(screenToWorld(zoomed, 150, 20), screenToWorld(view, 150, 20));
  assert.equal(zoomAt(view, 0, 0, 1000, 1024).mpp, 1024 / 100);
  assert.equal(zoomAt(view, 0, 0, 0.0001, 1024).mpp, 0.25);
});

test("the level follows the zoom", () => {
  assert.equal(levelFor(index, 0.5).level, 1);
  assert.equal(levelFor(index, 1.5).level, 2);
  assert.equal(levelFor(index, 50).level, 3);
});

test("tile rows count from the south edge unless the index says north up", () => {
  const level = index.levels[0];
  assert.deepEqual(tileSquare(index, level, 0, 1), { x: 256, y: 0, size: 256 });
  assert.deepEqual(tileSquare({ ...index, y_index_north_up: true }, level, 0, 1), { x: 256, y: 768, size: 256 });
});

test("only the tiles on screen are asked for", () => {
  const view = { cx: 128, cy: 128, mpp: 1, width: 200, height: 200 };
  const tiles = visibleTiles(view, index, index.levels[0]);
  assert.deepEqual(tiles, [{ row: 0, column: 0 }]);
  const wide = visibleTiles({ ...view, cx: 512, cy: 512, mpp: 4 }, index, index.levels[0]);
  assert.equal(wide.length, 16);
});

test("a click picks the nearest thing within the radius", () => {
  const view = { cx: 0, cy: 0, mpp: 1, width: 100, height: 100 };
  const players = [
    { name: "a", x: 0, y: 0 },
    { name: "b", x: 5, y: 0 },
  ];
  assert.equal(nearestOnScreen(view, players, 54, 50).name, "b");
  assert.equal(nearestOnScreen(view, players, 90, 90), null);
});

// A 3 x 2 checkerboard of two sims, the last cell held by nobody.
const table = {
  version: 7,
  cell_size_m: 2048,
  columns: 3,
  rows: 2,
  sims: [{ id: "sim-1", generation: 1 }, { id: "sim-2", generation: 2 }],
  owners: [0, 1, 0, 1, 0, null],
};

test("the cells of a cell table go row by row from the south-west corner", () => {
  const cells = cellsOf(table);
  assert.equal(cells.length, 6);
  assert.deepEqual(cells[0], { x: 0, y: 0, size: 2048, sim: "sim-1" });
  assert.deepEqual(cells[1], { x: 2048, y: 0, size: 2048, sim: "sim-2" });
  assert.deepEqual(cells[3], { x: 0, y: 2048, size: 2048, sim: "sim-2" });
  assert.deepEqual(cells[5], { x: 4096, y: 2048, size: 2048, sim: null });
  assert.deepEqual(cellsOf(null), []);
  assert.deepEqual(cellsOf({ ...table, cell_size_m: 0 }), []);
});

test("the sim of a point comes from its cell", () => {
  assert.equal(simAt(table, 100, 100), "sim-1");
  assert.equal(simAt(table, 2048, 10), "sim-2");
  assert.equal(simAt(table, 100, 3000), "sim-2");
  assert.equal(simAt(table, 5000, 3000), null, "nobody holds it");
  assert.equal(simAt(table, 7000, 10), null, "east of the grid");
  assert.equal(simAt(table, -1, 10), null);
  assert.equal(simAt(null, 1, 1), null);
});

test("each sim gets its cell count, sims without cells too", () => {
  assert.deepEqual(simCellCounts(table), [
    { id: "sim-1", cells: 3 },
    { id: "sim-2", cells: 2 },
  ]);
  assert.deepEqual(simCellCounts({ ...table, owners: [0, 0, 0, 0, 0, 0] }), [
    { id: "sim-1", cells: 6 },
    { id: "sim-2", cells: 0 },
  ]);
});

test("a sim's color follows its number, not its place in the list", () => {
  assert.equal(simColor("sim-1"), SIM_COLORS[0]);
  assert.equal(simColor("sim-3"), SIM_COLORS[2]);
  assert.equal(simColor(`sim-${SIM_COLORS.length + 1}`), SIM_COLORS[0]);
  assert.equal(simColor("sim-tutorial"), simColor("sim-tutorial"));
  assert.ok(SIM_COLORS.includes(simColor("sim-tutorial")));
  assert.ok(!SIM_COLORS.includes("#338ced"), "blue is the players'");
  assert.equal(simLabel("world/sim-2"), "sim-2");
  assert.equal(simLabel("sim-4"), "sim-4");
});
