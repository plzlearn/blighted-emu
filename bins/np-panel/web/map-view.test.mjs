// SPDX-License-Identifier: AGPL-3.0-or-later
import assert from "node:assert/strict";
import test from "node:test";

import { levelFor, nearestOnScreen, screenToWorld, tileSquare, visibleTiles, worldToScreen, zoomAt } from "./map-view.js";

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
