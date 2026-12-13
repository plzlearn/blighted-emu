// SPDX-License-Identifier: AGPL-3.0-or-later
// The Players page's data: ban state, ranks, places and the number formats. No DOM here, so
// node --test can check it.

export const RANKS = [
  { id: "", label: "None" },
  { id: "csr", label: "CSR" },
  { id: "game_master", label: "Game master" },
  { id: "head_admin", label: "Head admin" },
];

export const BAN_CHOICES = [
  { id: "1", label: "1 hour", hours: 1 },
  { id: "24", label: "1 day", hours: 24 },
  { id: "168", label: "7 days", hours: 168 },
  { id: "720", label: "30 days", hours: 720 },
  { id: "forever", label: "For good", hours: null },
];

// The lengths of a chat mute (the server takes 1 to 43200 minutes).
export const MUTE_CHOICES = [
  { minutes: 15, label: "15 minutes" },
  { minutes: 60, label: "1 hour" },
  { minutes: 1440, label: "1 day" },
  { minutes: 10080, label: "7 days" },
  { minutes: 43200, label: "30 days" },
];

// The order and names of the place kinds in the teleport list.
export const PLACE_KINDS = [
  { id: "settlement", label: "Towns" },
  { id: "outpost", label: "Outposts" },
  { id: "fort", label: "Forts" },
  { id: "shrine", label: "Shrines" },
  { id: "expedition", label: "Expeditions" },
  { id: "trial", label: "Trials" },
  { id: "raid", label: "Raids" },
];

export function rankLabel(rank) {
  return RANKS.find((candidate) => candidate.id === (rank || ""))?.label ?? rank;
}

// Whether `role` may change a game rank from `current` to `wanted` (owners for head admin).
export function canChangeRank(role, current, wanted) {
  if (role !== "admin" && role !== "owner") return false;
  if (current === "head_admin" || wanted === "head_admin") return role === "owner";
  return true;
}

// The ban of an account at `nowMs`: { banned, forever, untilMs }.
export function banState(account, nowMs) {
  if (!account) return { banned: false, forever: false, untilMs: null };
  if (account.banned) return { banned: true, forever: true, untilMs: null };
  if (account.banned_until_ms && account.banned_until_ms > nowMs) {
    return { banned: true, forever: false, untilMs: account.banned_until_ms };
  }
  return { banned: false, forever: false, untilMs: null };
}

// A hold (mute, jail) still running at `nowMs`, or null.
export function activeUntil(untilMs, nowMs) {
  return untilMs && untilMs > nowMs ? untilMs : null;
}

// The places grouped by kind, in PLACE_KINDS order, each group by name; `text` filters by name
// or region (any case).
export function placeGroups(places, text = "") {
  const wanted = text.trim().toLowerCase();
  const matches = (place) =>
    !wanted || place.name.toLowerCase().includes(wanted) || (place.region || "").toLowerCase().includes(wanted);
  return PLACE_KINDS.map((kind) => ({
    ...kind,
    places: places
      .filter((place) => place.kind === kind.id && matches(place))
      .sort((a, b) => a.name.localeCompare(b.name)),
  })).filter((group) => group.places.length);
}

// The key of a place in the teleport list.
export function placeKey(place) {
  return `${place.kind}:${place.name}:${Math.round(place.x)}:${Math.round(place.y)}`;
}

// Coordinates typed in the teleport form; null when x or y is not a number. An empty z is left
// out: the server takes the terrain height there.
export function typedPoint(x, y, z) {
  const clean = (value) => (typeof value === "string" ? value.trim() : value);
  const empty = (value) => value === "" || value === null || value === undefined;
  const [cx, cy, cz] = [x, y, z].map(clean);
  if (empty(cx) || empty(cy)) return null;
  const numbers = [cx, cy].map(Number);
  if (!numbers.every(Number.isFinite)) return null;
  if (empty(cz)) return { x: numbers[0], y: numbers[1] };
  const height = Number(cz);
  return Number.isFinite(height) ? { x: numbers[0], y: numbers[1], z: height } : null;
}

export function formatPoint(point) {
  if (!point) return "–";
  const [x, y, z] = Array.isArray(point) ? point : [point.x, point.y, point.z];
  return `${Math.round(x)}, ${Math.round(y)}, ${Math.round(z)}`;
}

export function formatDate(ms) {
  if (!ms) return "–";
  const date = new Date(ms);
  const pad = (value) => String(value).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

// The login of an account in one line: login name, Discord name, or the display name.
export function loginOf(account) {
  if (!account) return "no account";
  if (account.username) return account.username;
  if (account.discord_username) return `${account.discord_username} (Discord)`;
  return account.display_name;
}
