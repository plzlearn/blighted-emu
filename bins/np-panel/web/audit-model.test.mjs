// SPDX-License-Identifier: AGPL-3.0-or-later
import assert from "node:assert/strict";
import test from "node:test";

import { actionLabel, auditQuery, detailLines, resultKind } from "./audit-model.js";

test("an audit query has only what is set", () => {
  assert.equal(auditQuery({ user: " jeb ", action: "kick", result: "refused", before: 40 }), "?user=jeb&action=kick&result=refused&before=40&limit=100");
  assert.equal(auditQuery({}), "?limit=100");
});

test("results, actions and values read as text", () => {
  assert.equal(resultKind("done"), "done");
  assert.equal(resultKind("refused: stale"), "refused");
  assert.equal(resultKind("failed: timeout"), "failed");
  assert.equal(resultKind("stored; sims: done"), "other");
  assert.equal(actionLabel("item_design_save"), "item design save");
  assert.deepEqual(detailLines({ minutes: 60, reason: "", to: [1, 2], none: null }), ["minutes: 60", "to: [1,2]"]);
  assert.deepEqual(detailLines(null), []);
});
