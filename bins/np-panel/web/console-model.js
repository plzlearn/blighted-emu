// SPDX-License-Identifier: AGPL-3.0-or-later
// The console page's logic without the page: formatting, the log buffer and its filter, and
// what each button asks before it acts. console-model.test.mjs tests it.

export const LEVELS = ["error", "warn", "info", "debug", "trace"];
// Lines the log view keeps.
export const MAX_LOG_LINES = 5000;

export function formatUptime(seconds) {
  if (seconds === null || seconds === undefined) return "–";
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  if (days > 0) return `${days}d ${hours}h`;
  if (hours > 0) return `${hours}h ${minutes}m`;
  if (minutes > 0) return `${minutes}m ${seconds % 60}s`;
  return `${seconds}s`;
}

export function formatBytes(bytes) {
  if (bytes === null || bytes === undefined) return "–";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value >= 100 || unit === 0 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

export function formatPercent(percent) {
  if (percent === null || percent === undefined) return "–";
  return `${percent.toFixed(1)}%`;
}

export function formatClock(ms) {
  const date = new Date(ms);
  return [date.getHours(), date.getMinutes(), date.getSeconds()]
    .map((part) => String(part).padStart(2, "0"))
    .join(":");
}

// The buffer after `lines` arrive: a reset drops what was there; only the newest `max` stay.
export function appendLines(buffer, lines, reset = false, max = MAX_LOG_LINES) {
  const next = reset ? [...lines] : buffer.concat(lines);
  return next.length > max ? next.slice(next.length - max) : next;
}

// The lines a filter shows: `levels` is the set of shown levels (a line without a level is
// always shown with "info"), `text` a case-insensitive part of the line.
export function filterLines(lines, { levels, text = "" }) {
  const needle = text.trim().toLowerCase();
  return lines.filter((line) => {
    const level = line.level || "info";
    if (!levels.has(level)) return false;
    return !needle || line.text.toLowerCase().includes(needle);
  });
}

// The question a command asks before it is sent; null for one that needs none.
export function confirmText(action, program) {
  switch (action) {
    case "stop":
      return "Stop every server? Players are disconnected.";
    case "restart":
      return program
        ? `Restart ${program}? Its players are moved or disconnected.`
        : "Restart every server? Players are disconnected.";
    case "restart-world":
      return "Restart the director, the social service and the sims?";
    default:
      return null;
  }
}

// Whether a server row may be restarted on its own.
export function restartable(name) {
  return ["edge", "director", "social", "gateway", "sim-tutorial"].includes(name) || /^sim-[1-8]$/.test(name);
}

// The countdown lengths a planned restart offers, in minutes.
export const RESTART_CHOICES = [1, 5, 10, 15, 30, 60, 120];

// Time left as "m:ss" (or "h:mm:ss"); "0:00" when past.
export function countdownText(leftMs) {
  const total = Math.max(0, Math.ceil(leftMs / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = String(total % 60).padStart(2, "0");
  return hours ? `${hours}:${String(minutes).padStart(2, "0")}:${seconds}` : `${minutes}:${seconds}`;
}
