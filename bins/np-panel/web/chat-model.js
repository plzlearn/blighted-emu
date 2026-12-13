// SPDX-License-Identifier: AGPL-3.0-or-later
// The World chat page's data: channel names, merging pages of lines, and the query of a read.

const CHANNEL_LABELS = {
  global: "Global",
  area: "Area",
  area_announce: "Area announce",
  faction: "Faction",
  war: "War",
  recruitment: "Recruitment",
  help: "Help",
  trading: "Trading",
  lobby: "Lobby",
  emote: "Emote",
};

// The page's name of a channel.
export function channelLabel(channel) {
  return CHANNEL_LABELS[channel] || channel;
}

// `lines` and `more` as one list, newest first, each line once (by id).
export function mergeLines(lines, more) {
  const byId = new Map();
  for (const line of [...lines, ...more]) byId.set(line.id, line);
  return [...byId.values()].sort((a, b) => b.id - a.id);
}

// The query string of a read: the filters that are set, plus `extra` (before, after, limit).
export function chatQuery(filters, extra = {}) {
  const params = new URLSearchParams();
  const set = (key, value) => {
    const text = value === undefined || value === null ? "" : String(value).trim();
    if (text) params.set(key, text);
  };
  set("channel", filters.channel);
  set("player", filters.playerId || filters.player);
  set("q", filters.text);
  for (const [key, value] of Object.entries(extra)) set(key, value);
  const query = params.toString();
  return query ? `?${query}` : "";
}

// The time of a line: the clock time today, the date and time before.
export function lineTime(atMs, nowMs = Date.now()) {
  const at = new Date(atMs);
  const now = new Date(nowMs);
  const clock = at.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
  if (at.toDateString() === now.toDateString()) return clock;
  return `${at.toLocaleDateString(undefined, { month: "short", day: "numeric" })} ${clock}`;
}

// The newest and oldest line ids of a list (newest first); 0 when empty.
export function edges(lines) {
  return { newest: lines.length ? lines[0].id : 0, oldest: lines.length ? lines[lines.length - 1].id : 0 };
}
