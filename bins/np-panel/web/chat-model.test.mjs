// SPDX-License-Identifier: AGPL-3.0-or-later
import assert from "node:assert/strict";
import test from "node:test";

import { channelLabel, chatQuery, edges, lineTime, mergeLines } from "./chat-model.js";

test("channels have page names and unknown ones keep theirs", () => {
  assert.equal(channelLabel("area_announce"), "Area announce");
  assert.equal(channelLabel("odd"), "odd");
});

test("pages of lines merge newest first without doubles", () => {
  const merged = mergeLines([{ id: 5 }, { id: 4 }], [{ id: 6 }, { id: 5 }, { id: 2 }]);
  assert.deepEqual(merged.map((line) => line.id), [6, 5, 4, 2]);
  assert.deepEqual(edges(merged), { newest: 6, oldest: 2 });
  assert.deepEqual(edges([]), { newest: 0, oldest: 0 });
});

test("the query has only the filters that are set, a picked player before typed text", () => {
  assert.equal(chatQuery({ channel: "", player: " ", text: "" }), "");
  assert.equal(chatQuery({ channel: "global", player: "ann", text: "50% off" }, { after: 7 }), "?channel=global&player=ann&q=50%25+off&after=7");
  assert.equal(chatQuery({ player: "ann", playerId: "abc" }, { before: 9 }), "?player=abc&before=9");
});

test("a line from today shows its clock time only", () => {
  const now = new Date(2026, 11, 12, 15, 0, 0).getTime();
  assert.ok(!lineTime(now - 60_000, now).includes("Dec"));
  assert.ok(lineTime(now - 3 * 86_400_000, now).length > lineTime(now, now).length);
});
