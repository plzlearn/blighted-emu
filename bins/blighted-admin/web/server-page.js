// SPDX-License-Identifier: AGPL-3.0-or-later
// The Server page: start, stop and restart of the servers with their state, the public world
// chat, and the console logs.

import {
  CHANNELS, CHAT_KEEP, LOG_TAIL, channelLabel, chatStreamUrl, chatUrl, controlRequest, cpuText, keepNewest,
  logStreamUrl, logUrl, memoryText, programState, sendControl, showsLine, stackSummary, staffUrl, uptimeText,
} from '/web/server.js';
import { RANK_NAMES } from '/web/gm.js';

const ME_URL = '/api/auth/me';
const LOGOUT_URL = '/api/auth/logout';
const LOGS_URL = '/api/logs';
const STATE_URL = '/api/control/state';
const ADMIN_HEADERS = Object.freeze({ 'X-Blighted-Admin': '1' });
/** The rank of the admin role: the servers and the logs need it. */
const ADMIN_RANK = 'head_admin';
/** How often the server rows are read again. */
const STATE_REFRESH_MS = 2000;
/** The columns of the server table. */
const SERVER_COLUMNS = 7;
const field = (id) => document.getElementById(id);

function say(text) {
  field('status').textContent = text;
}

function cell(text) {
  const td = document.createElement('td');
  td.textContent = text;
  return td;
}

const clock = (unixMs) => new Date(unixMs).toLocaleTimeString();

// --- Servers ---

/** Sends a stack command; a stop of every server asks first. */
async function command(action, program) {
  if (action === 'stop' && !window.confirm('Stop every server? Players in the game lose their connection.')) {
    return;
  }
  const built = controlRequest(action, program);
  if (built.error) {
    say(built.error);
    return;
  }
  say('Sending…');
  try {
    const answer = await sendControl(built);
    say(answer.ok ? `${answer.text}. The rows show the new state in a moment.` : answer.text);
  } catch (failure) {
    say(`Not sent: ${failure.message ?? failure}`);
  }
  await loadState();
}

function showState(view) {
  field('stack-summary').textContent = stackSummary(view);
  const body = field('programs');
  if (view.programs.length === 0) {
    const tr = document.createElement('tr');
    tr.className = 'empty';
    const td = cell('No state file: start the servers with just live.');
    td.colSpan = SERVER_COLUMNS;
    tr.append(td);
    body.replaceChildren(tr);
  } else {
    body.replaceChildren(...view.programs.map((program) => {
      const tr = document.createElement('tr');
      const state = programState(program, view.busy);
      const stateCell = cell(state);
      stateCell.className = `server-${state}`;
      const restart = document.createElement('button');
      restart.type = 'button';
      restart.textContent = 'Restart';
      restart.disabled = !view.control || Boolean(view.busy);
      restart.addEventListener('click', () => command('restart', program.name));
      const buttonCell = document.createElement('td');
      buttonCell.append(restart);
      tr.append(
        cell(program.name),
        stateCell,
        cell(program.pid === null ? '–' : String(program.pid)),
        cell(program.running ? uptimeText(program.uptime_s) : '–'),
        cell(cpuText(program.cpu_percent)),
        cell(memoryText(program.memory_bytes)),
        buttonCell,
      );
      return tr;
    }));
  }
  for (const button of field('stack-form').querySelectorAll('button')) {
    button.disabled = !view.control || Boolean(view.busy);
  }
  field('control-log').textContent = view.log.join('\n');
}

async function loadState() {
  try {
    const response = await fetch(STATE_URL);
    if (!response.ok) {
      field('stack-summary').textContent = `The state cannot be read: ${response.status}.`;
      return;
    }
    showState(await response.json());
  } catch (failure) {
    field('stack-summary').textContent = `The state cannot be read: ${failure.message ?? failure}.`;
  }
}

for (const button of field('stack-form').querySelectorAll('button')) {
  button.addEventListener('click', () => command(button.dataset.action));
}

// --- World chat ---

let chatLines = [];
let chatStream = null;

function chatItem(line) {
  const item = document.createElement('li');
  const time = document.createElement('span');
  time.className = 'chat-time';
  time.textContent = clock(line.at_ms);
  const channel = document.createElement('span');
  channel.className = `chat-channel chat-${line.channel}`;
  channel.textContent = channelLabel(line.channel);
  const name = document.createElement('a');
  name.className = 'chat-name';
  name.href = staffUrl(line.character);
  name.title = `character ${line.character} · ${line.sim} · act on the player on the Staff page`;
  name.textContent = line.name ?? line.character;
  const text = document.createElement('span');
  text.className = 'chat-text';
  text.textContent = line.text;
  item.append(time, channel, name, text);
  return item;
}

function showChat() {
  if (field('chat-pause').checked) return;
  const list = field('chat-lines');
  list.replaceChildren(...chatLines.map(chatItem));
  list.scrollTop = list.scrollHeight;
  field('chat-count').textContent = `${chatLines.length} lines`;
}

function addChat(lines) {
  chatLines = keepNewest(chatLines, lines, CHAT_KEEP);
  showChat();
}

async function openChat() {
  chatStream?.close();
  chatStream = null;
  chatLines = [];
  const channel = field('chat-channel').value;
  const response = await fetch(chatUrl(channel, 0));
  if (!response.ok) {
    field('chat-count').textContent = response.status === 404
      ? 'off: the chat needs [live] in the configuration'
      : `cannot be read: ${response.status}`;
    field('chat-lines').replaceChildren();
    return;
  }
  addChat(await response.json());
  const after = chatLines.length > 0 ? chatLines[chatLines.length - 1].id : 0;
  chatStream = new EventSource(chatStreamUrl(channel, after));
  chatStream.addEventListener('lines', (event) => addChat(JSON.parse(event.data)));
}

field('chat-channel').append(...CHANNELS.map(([value, label]) => {
  const option = document.createElement('option');
  option.value = value;
  option.textContent = label;
  return option;
}));
field('chat-channel').addEventListener('change', openChat);
field('chat-pause').addEventListener('change', showChat);

// --- Console logs ---

let logLines = [];
let logStream = null;

function showLog() {
  const filter = field('log-level').value;
  const search = field('log-search').value;
  const shown = logLines.filter((line) => showsLine(line, filter, search));
  const pre = field('log-lines');
  pre.replaceChildren(...shown.map((line) => {
    const span = document.createElement('span');
    span.className = line.level ? `log-line log-${line.level}` : 'log-line';
    span.textContent = `${line.text}\n`;
    return span;
  }));
  field('log-count').textContent = `${shown.length} of ${logLines.length} lines`;
  if (field('log-follow').checked) pre.scrollTop = pre.scrollHeight;
}

function follow(name, from) {
  logStream?.close();
  logStream = null;
  if (!field('log-follow').checked || name === '') return;
  logStream = new EventSource(logStreamUrl(name, from));
  logStream.addEventListener('lines', (event) => {
    const step = JSON.parse(event.data);
    logLines = keepNewest(step.reset ? [] : logLines, step.lines, LOG_TAIL);
    showLog();
  });
}

async function openLog() {
  const name = field('log-name').value;
  logLines = [];
  if (name === '') {
    follow('', 0);
    showLog();
    return;
  }
  const response = await fetch(logUrl(name));
  if (!response.ok) {
    say(`The log ${name} cannot be read: ${response.status} ${await response.text()}`);
    follow('', 0);
    showLog();
    return;
  }
  const tail = await response.json();
  logLines = tail.lines;
  showLog();
  follow(name, tail.size);
}

async function loadLogList() {
  const response = await fetch(LOGS_URL);
  const select = field('log-name');
  if (!response.ok) {
    field('log-count').textContent = `The logs cannot be listed: ${response.status}.`;
    return;
  }
  const files = await response.json();
  select.replaceChildren(...files.map((file) => {
    const option = document.createElement('option');
    option.value = file.name;
    option.textContent = `${file.name.replace(/\.log$/, '')} · ${memoryText(file.size)}`;
    return option;
  }));
  if (files.length === 0) {
    field('log-count').textContent = 'No log in the folder: start the servers with just live.';
  }
  await openLog();
}

field('log-name').addEventListener('change', openLog);
field('log-level').addEventListener('change', showLog);
field('log-search').addEventListener('input', showLog);
field('log-follow').addEventListener('change', openLog);
field('logout').addEventListener('click', async () => {
  await fetch(LOGOUT_URL, { method: 'POST', headers: ADMIN_HEADERS });
  window.location.assign('/login');
});

// --- Start ---

let myRank = null;
const meResponse = await fetch(ME_URL);
if (meResponse.ok) {
  const me = await meResponse.json();
  myRank = me.actor.rank;
  field('me').textContent = `${me.actor.username} · ${RANK_NAMES[me.actor.rank]} · ${me.mode} mode`;
  field('logout').hidden = me.mode !== 'server';
}
const admin = myRank === ADMIN_RANK;
field('servers-block').hidden = !admin;
field('logs-block').hidden = !admin;
if (!admin) {
  say('The servers and the logs need the admin role; the world chat is open to every staff role.');
}
await openChat();
if (admin) {
  await loadState();
  window.setInterval(loadState, STATE_REFRESH_MS);
  await loadLogList();
}
