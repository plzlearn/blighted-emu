// SPDX-License-Identifier: AGPL-3.0-or-later
import assert from "node:assert/strict";
import test from "node:test";

import { batchLetters, batchStateClass, batchStateText, runningFor, sizeChoices } from "./bots-model.js";

test("batch letters count in base 26 like the server's", () => {
  assert.equal(batchLetters(0), "a");
  assert.equal(batchLetters(25), "z");
  assert.equal(batchLetters(26), "ba");
  assert.equal(batchLetters(27), "bb");
  assert.equal(batchLetters(26 * 26), "baa");
});

test("batch states read as words with a badge", () => {
  assert.equal(batchStateText("waiting"), "waiting to log in");
  assert.equal(batchStateText("running"), "running");
  assert.equal(batchStateClass("running"), "ok");
  assert.equal(batchStateClass("stopping"), "warn");
  assert.equal(batchStateClass("waiting"), "");
});

test("a size fits while the asked bots stay within the limit", () => {
  assert.deepEqual(sizeChoices([1, 10, 100, 1000], 1500, 2000), [
    { size: 1, fits: true },
    { size: 10, fits: true },
    { size: 100, fits: true },
    { size: 1000, fits: false },
  ]);
  assert.deepEqual(sizeChoices([1000], 1000, 2000), [{ size: 1000, fits: true }]);
});

test("running time reads in seconds, minutes and hours", () => {
  assert.equal(runningFor(0, 40_000), "40 s");
  assert.equal(runningFor(0, 3 * 60_000 + 5_000), "3 min");
  assert.equal(runningFor(0, 125 * 60_000), "2 h 5 min");
  assert.equal(runningFor(10_000, 0), "0 s");
});
