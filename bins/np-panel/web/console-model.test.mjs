// SPDX-License-Identifier: AGPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";

import {
  appendLines,
  confirmText,
  countdownText,
  filterLines,
  formatBytes,
  formatPercent,
  formatUptime,
  restartable,
} from "./console-model.js";

test("uptimes read as the two largest units", () => {
  assert.equal(formatUptime(null), "–");
  assert.equal(formatUptime(42), "42s");
  assert.equal(formatUptime(125), "2m 5s");
  assert.equal(formatUptime(3 * 3600 + 120), "3h 2m");
  assert.equal(formatUptime(2 * 86400 + 5 * 3600), "2d 5h");
});

test("bytes and percentages are short", () => {
  assert.equal(formatBytes(undefined), "–");
  assert.equal(formatBytes(512), "512 B");
  assert.equal(formatBytes(1536), "1.5 KiB");
  assert.equal(formatBytes(300 * 1024 * 1024), "300 MiB");
  assert.equal(formatPercent(12.345), "12.3%");
  assert.equal(formatPercent(null), "–");
});

test("the log buffer keeps the newest lines and a reset starts over", () => {
  const line = (text) => ({ text, level: "info" });
  let buffer = appendLines([], [line("a"), line("b")]);
  buffer = appendLines(buffer, [line("c")], false, 2);
  assert.deepEqual(buffer.map((entry) => entry.text), ["b", "c"]);
  buffer = appendLines(buffer, [line("d")], true);
  assert.deepEqual(buffer.map((entry) => entry.text), ["d"]);
});

test("the filter picks levels and text, and lines without a level count as info", () => {
  const lines = [
    { text: "boot", level: null },
    { text: "Sim tick slow", level: "warn" },
    { text: "crash", level: "error" },
    { text: "detail", level: "debug" },
  ];
  const shown = filterLines(lines, { levels: new Set(["info", "warn", "error"]) });
  assert.deepEqual(shown.map((line) => line.text), ["boot", "Sim tick slow", "crash"]);
  const searched = filterLines(lines, { levels: new Set(["warn", "error"]), text: "TICK" });
  assert.deepEqual(searched.map((line) => line.text), ["Sim tick slow"]);
});

test("stops and restarts ask first, starts do not", () => {
  assert.equal(confirmText("start"), null);
  assert.match(confirmText("stop"), /Stop every server/);
  assert.match(confirmText("restart", "sim-2"), /Restart sim-2/);
  assert.match(confirmText("restart"), /every server/);
  assert.match(confirmText("restart-world"), /director/);
});

test("only the stack's server names restart alone", () => {
  assert.ok(restartable("sim-1"));
  assert.ok(restartable("sim-tutorial"));
  assert.ok(restartable("gateway"));
  assert.ok(!restartable("sim-9"));
  assert.ok(!restartable("news-site"));
});

test("a countdown reads as minutes and seconds", () => {
  assert.equal(countdownText(61_000), "1:01");
  assert.equal(countdownText(59_001), "1:00");
  assert.equal(countdownText(3_725_000), "1:02:05");
  assert.equal(countdownText(-5), "0:00");
});
