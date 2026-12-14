// SPDX-License-Identifier: AGPL-3.0-or-later
// The Bots page's pure parts: batch names, states and the sizes that still fit.

const LETTERS = 26;
const FIRST_LETTER = "a".charCodeAt(0);

// The letters of batch `batch` in its bots' names (as the server makes them): 0 is "a", 25 is
// "z", 26 is "ba".
export function batchLetters(batch) {
  let rest = batch;
  let letters = "";
  do {
    letters = String.fromCharCode(FIRST_LETTER + (rest % LETTERS)) + letters;
    rest = Math.floor(rest / LETTERS);
  } while (rest > 0);
  return letters;
}

// What a batch does, in words.
export function batchStateText(state) {
  return { waiting: "waiting to log in", running: "running", stopping: "stopping" }[state] ?? state;
}

// The badge class of a batch state.
export function batchStateClass(state) {
  return { running: "ok", stopping: "warn" }[state] ?? "";
}

// Each batch size with whether it still fits under `max` with `asked` bots already asked for.
export function sizeChoices(sizes, asked, max) {
  return sizes.map((size) => ({ size, fits: asked + size <= max }));
}

// "3 min" / "2 h 5 min" / "40 s" since `startedMs` at `nowMs`.
export function runningFor(startedMs, nowMs) {
  const seconds = Math.max(0, Math.floor((nowMs - startedMs) / 1000));
  if (seconds < 60) return `${seconds} s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} min`;
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}
