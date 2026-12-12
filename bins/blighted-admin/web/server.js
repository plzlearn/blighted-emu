// SPDX-License-Identifier: AGPL-3.0-or-later
// The Server page's model: the requests of the start, stop and restart buttons, the addresses of
// the chat and log routes, and the text of the rows. No page access here, so the tests run in
// Node.

const CONTROL_PREFIX = '/api/control/';
const ADMIN_HEADERS = Object.freeze({ 'X-Blighted-Admin': '1', 'Content-Type': 'application/json' });
/** The public chat channels the server keeps, with the page's label of each. */
export const CHANNELS = Object.freeze([
  ['area', 'Area'],
  ['area_announce', 'Area announce'],
  ['global', 'Global'],
  ['faction', 'Faction'],
  ['war', 'War'],
  ['recruitment', 'Recruitment'],
  ['help', 'Help'],
  ['trading', 'Trading'],
  ['lobby', 'Lobby'],
  ['emote', 'Emote'],
]);
/** The level filters of the log view: the levels each one shows. */
export const LEVEL_FILTERS = Object.freeze({
  all: null,
  warnings: Object.freeze(['warn', 'error']),
  errors: Object.freeze(['error']),
});
/** Lines of a log the page asks for and keeps. */
export const LOG_TAIL = 1000;
/** Chat lines the page keeps. */
export const CHAT_KEEP = 2000;
const SERVER_NAME = /^(edge|director|social|gateway|sim-[1-8])$/;
const SECONDS_PER_MINUTE = 60;
const SECONDS_PER_HOUR = 3600;
const SECONDS_PER_DAY = 86400;
const BYTES_PER_MIB = 1024 * 1024;
const BYTES_PER_GIB = 1024 * BYTES_PER_MIB;

/** The route and body of a stack command: `start`, `stop` or `restart`, and a server for restart. */
export function controlRequest(action, program) {
  if (!['start', 'stop', 'restart'].includes(action)) {
    return { error: `Unknown action ${action}.` };
  }
  if (program === undefined || program === null || program === '') {
    return { url: `${CONTROL_PREFIX}${action}`, body: {} };
  }
  if (action !== 'restart') {
    return { error: 'Start and stop are for every server.' };
  }
  if (!SERVER_NAME.test(program)) {
    return { error: `No server is named ${program}.` };
  }
  return { url: `${CONTROL_PREFIX}${action}`, body: { program } };
}

/** Sends the command of `built` (from controlRequest); `{ ok, text }`. */
export async function sendControl(built) {
  const response = await fetch(built.url, { method: 'POST', headers: ADMIN_HEADERS, body: JSON.stringify(built.body) });
  return { ok: response.ok, text: await response.text() };
}

/** The chat route with the lines after `after` on `channel` ('' for every channel). */
export function chatUrl(channel, after) {
  const query = new URLSearchParams();
  if (channel) query.set('channel', channel);
  if (after) query.set('after', String(after));
  const text = query.toString();
  return text === '' ? '/api/chat' : `/api/chat?${text}`;
}

/** The chat stream route. */
export function chatStreamUrl(channel, after) {
  return chatUrl(channel, after).replace('/api/chat', '/api/chat/stream');
}

/** The tail route of the log `name`. */
export function logUrl(name, tail = LOG_TAIL) {
  return `/api/logs/${encodeURIComponent(name)}?tail=${tail}`;
}

/** The follow route of the log `name` from byte `from`. */
export function logStreamUrl(name, from) {
  return `/api/logs/${encodeURIComponent(name)}/stream?from=${from}`;
}

/** Whether a log line shows under the level filter `filter` and the search text `search`. */
export function showsLine(line, filter, search) {
  const levels = LEVEL_FILTERS[filter] ?? null;
  if (levels !== null && !levels.includes(line.level)) return false;
  const wanted = String(search ?? '').trim().toLowerCase();
  return wanted === '' || line.text.toLowerCase().includes(wanted);
}

/** `lines` with `added` at the end, at most `keep` of them (the newest). */
export function keepNewest(lines, added, keep) {
  const all = lines.concat(added);
  return all.length > keep ? all.slice(all.length - keep) : all;
}

/** An uptime in seconds as text: `45 s`, `12 min`, `3 h 5 min`, `2 d 4 h`; a dash for none. */
export function uptimeText(seconds) {
  if (seconds === null || seconds === undefined) return '–';
  if (seconds < SECONDS_PER_MINUTE) return `${seconds} s`;
  if (seconds < SECONDS_PER_HOUR) return `${Math.floor(seconds / SECONDS_PER_MINUTE)} min`;
  if (seconds < SECONDS_PER_DAY) {
    return `${Math.floor(seconds / SECONDS_PER_HOUR)} h ${Math.floor((seconds % SECONDS_PER_HOUR) / SECONDS_PER_MINUTE)} min`;
  }
  return `${Math.floor(seconds / SECONDS_PER_DAY)} d ${Math.floor((seconds % SECONDS_PER_DAY) / SECONDS_PER_HOUR)} h`;
}

/** A memory size in bytes as text in MiB or GiB; a dash for none. */
export function memoryText(bytes) {
  if (bytes === null || bytes === undefined) return '–';
  if (bytes >= BYTES_PER_GIB) return `${(bytes / BYTES_PER_GIB).toFixed(1)} GiB`;
  return `${Math.round(bytes / BYTES_PER_MIB)} MiB`;
}

/** A CPU share as text; a dash for none (the first look). */
export function cpuText(percent) {
  return percent === null || percent === undefined ? '–' : `${percent.toFixed(1)} %`;
}

/** The state word of a server row: the stack's command at work, running, or stopped. */
export function programState(program, busy) {
  if (busy) return 'busy';
  return program.running ? 'running' : 'stopped';
}

/** The summary line of the stack's state (`/api/control/state`). */
export function stackSummary(view) {
  if (!view.control) return 'No live stack control: the servers do not run under just live (scripts/live-stack.sh).';
  if (view.busy) return `Working: ${view.busy}.`;
  const up = view.programs.filter((program) => program.running).length;
  const meant = view.running ? 'started' : 'stopped';
  return `The stack is ${meant}: ${up} of ${view.programs.length} servers run.`;
}

/** The page's label of the chat channel `channel`. */
export function channelLabel(channel) {
  const found = CHANNELS.find(([name]) => name === channel);
  return found ? found[1] : channel;
}

/** The staff page address that puts `character` into its act form. */
export function staffUrl(character) {
  return `/staff?character=${encodeURIComponent(character)}`;
}
