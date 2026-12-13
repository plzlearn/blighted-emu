// SPDX-License-Identifier: AGPL-3.0-or-later
import assert from "node:assert/strict";
import test from "node:test";

import { designFields, fieldLabel, formValues, itemsQuery, problemText, validItemId } from "./items-model.js";

test("only filled builder fields go into the file, typed", () => {
  const { fields } = designFields({ name: " @my_sword ", tier: "5", weight: "1.5", bind_on_pickup: "1", max_stack_size: "20", perk1: "" });
  assert.deepEqual(fields, { name: "@my_sword", tier: 5, max_stack_size: "20", weight: 1.5, bind_on_pickup: 1 });
});

test("bad builder values are named", () => {
  assert.match(designFields({ tier: "9" }).error, /Tier/);
  assert.match(designFields({ tier: "2.5" }).error, /whole number/);
  assert.match(designFields({ force_rarity: "5" }).error, /Rarity/);
  assert.match(designFields({ max_stack_size: "x" }).error, /Stack size/);
  assert.match(designFields({ weight: "-1" }).error, /Weight/);
});

test("a design file's fields fill the form", () => {
  assert.deepEqual(formValues({ tier: 5, name: "@x", unknown: 1 }), { name: "@x", tier: "5" });
});

test("ids, queries, problems and labels", () => {
  assert.ok(validItemId("My_Sword_T5"));
  assert.ok(!validItemId("my sword"));
  assert.equal(itemsQuery({ text: " iron ", type: "Weapon", tier: "2", rarity: "" }), "?q=iron&type=Weapon&tier=2&limit=60");
  assert.equal(problemText({ field: "tier", problem: "WrongType" }), "tier: WrongType");
  assert.equal(problemText({ field: "x", problem: { code: "unknown_field" } }), "x: unknown field");
  assert.equal(problemText({ problem: { other: 1 } }), '{"other":1}');
  assert.equal(fieldLabel("max_gear_score"), "Max gear score");
});
