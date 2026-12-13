// SPDX-License-Identifier: AGPL-3.0-or-later
import assert from "node:assert/strict";
import test from "node:test";

import { factsText, levelText, questsQuery, taskRows } from "./quests-model.js";

test("a quest query has only what is set", () => {
  assert.equal(questsQuery({ text: " wolf ", type: "Mission", minLevel: "5" }), "?q=wolf&type=Mission&min_level=5&limit=100");
  assert.equal(questsQuery({ maxLevel: "0", offset: 100 }), "?max_level=0&offset=100&limit=100");
});

test("levels and facts read as text", () => {
  assert.equal(levelText({ required_level: 12, difficulty_level: 12 }), "Level 12");
  assert.equal(levelText({ required_level: 12, difficulty_level: 14 }), "Level 12 · difficulty 14");
  assert.equal(levelText({}), "");
  assert.equal(levelText({ difficulty_level: 3 }), "Difficulty 3");
  assert.equal(factsText([["count", "5"], ["enemy", "Wolf"]]), "count 5 · enemy Wolf");
});

test("a task tree becomes indented rows", () => {
  const tree = { id: "a", children: [{ id: "b", children: [{ id: "c", children: [] }] }, { id: "d", children: [] }] };
  assert.deepEqual(taskRows(tree).map(({ depth, node }) => `${depth}${node.id}`), ["0a", "1b", "2c", "1d"]);
  assert.deepEqual(taskRows(null), []);
});
