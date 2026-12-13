// SPDX-License-Identifier: AGPL-3.0-or-later
import assert from "node:assert/strict";
import test from "node:test";

import {
  activeUntil,
  banState,
  canChangeRank,
  formatPoint,
  loginOf,
  placeGroups,
  rankLabel,
  typedPoint,
} from "./players-model.js";

test("a ban is for good, until a time, or over", () => {
  assert.deepEqual(banState({ banned: true }, 10), { banned: true, forever: true, untilMs: null });
  assert.deepEqual(banState({ banned: false, banned_until_ms: 20 }, 10), { banned: true, forever: false, untilMs: 20 });
  assert.equal(banState({ banned: false, banned_until_ms: 5 }, 10).banned, false);
  assert.equal(banState(null, 10).banned, false);
  assert.equal(activeUntil(20, 10), 20);
  assert.equal(activeUntil(5, 10), null);
});

test("head admin ranks are for owners, other ranks for admins", () => {
  assert.equal(canChangeRank("moderator", "", "csr"), false);
  assert.equal(canChangeRank("admin", "", "game_master"), true);
  assert.equal(canChangeRank("admin", "head_admin", ""), false);
  assert.equal(canChangeRank("owner", "", "head_admin"), true);
  assert.equal(rankLabel("game_master"), "Game master");
  assert.equal(rankLabel(null), "None");
});

test("places group by kind in a fixed order and filter by name or region", () => {
  const places = [
    { kind: "shrine", name: "B shrine", region: "Brightwood", x: 1, y: 2, z: 3 },
    { kind: "settlement", name: "Calvary", region: "Brightwood", x: 1, y: 2, z: 3 },
    { kind: "shrine", name: "A shrine", region: "Reekwater", x: 1, y: 2, z: 3 },
  ];
  const groups = placeGroups(places);
  assert.deepEqual(groups.map((group) => group.id), ["settlement", "shrine"]);
  assert.deepEqual(groups[1].places.map((place) => place.name), ["A shrine", "B shrine"]);
  assert.deepEqual(placeGroups(places, "reek").map((group) => group.places.length), [1]);
});

test("typed coordinates must all be numbers", () => {
  assert.deepEqual(typedPoint("1", " 2.5 ", "-3"), { x: 1, y: 2.5, z: -3 });
  assert.equal(typedPoint("1", "", "3"), null);
  assert.deepEqual(typedPoint("1", "2", " "), { x: 1, y: 2 });
  assert.equal(typedPoint("1", "2", "z"), null);
  assert.equal(typedPoint("1", "x", "3"), null);
  assert.equal(formatPoint([1.4, 2.6, 3]), "1, 3, 3");
});

test("an account's login is its login name, its Discord name or its display name", () => {
  assert.equal(loginOf({ username: "ann", display_name: "Ann" }), "ann");
  assert.equal(loginOf({ discord_username: "ann#1", display_name: "Ann" }), "ann#1 (Discord)");
  assert.equal(loginOf(null), "no account");
});
