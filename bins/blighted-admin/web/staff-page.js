// SPDX-License-Identifier: AGPL-3.0-or-later
// The staff page: the reports queue, the world audit log, the coin and item rows of a
// character, and the staff actions (warn, kick, mute, jail, ban, roll back).

import {
  accountRequest, banRequest, characterId, closeRequest, contactUrl, economyChange, economyUrl, holdRequest,
  kickRequest, loginBanRequest, mayDo, removeLoginBanRequest, reportsUrl, rollbackRequest, sendStaff, warnRequest,
  worldAuditUrl,
} from '/web/staff.js';
import { RANK_NAMES } from '/web/gm.js';

const ME_URL = '/api/auth/me';
const LOGOUT_URL = '/api/auth/logout';
const ROLES_URL = '/api/staff/roles';
const ADMIN_HEADERS = Object.freeze({ 'X-Blighted-Admin': '1' });
const WORLD_AUDIT_ACTION = 'staff_world_audit';
const LOGIN_BANS_ACTION = 'staff_login_bans';
const LOGIN_BANS_URL = '/api/staff/login-bans';
/** The columns of the world audit and the economy tables. */
const TABLE_COLUMNS = 6;
const status = document.getElementById('status');
const field = (id) => document.getElementById(id);

/** The rank of the user and the staff roles, once read. */
let myRank = null;
let roles = [];
/** The oldest report id shown, for the next page. */
let oldestReport = null;

function say(text) {
  status.textContent = text;
}

function cell(text) {
  const td = document.createElement('td');
  td.textContent = text;
  return td;
}

function emptyRow(text) {
  const tr = document.createElement('tr');
  tr.className = 'empty';
  const td = cell(text);
  td.colSpan = TABLE_COLUMNS;
  tr.append(td);
  return tr;
}

const when = (unixMs) => new Date(unixMs).toLocaleString();

/** Shows `title`, its facts and its proof in the picked panel; `report` adds the close form. */
function showPicked(title, facts, proof, report) {
  field('picked').hidden = false;
  field('picked-title').textContent = title;
  field('picked-facts').textContent = facts;
  field('picked-proof').textContent = JSON.stringify(proof, null, 2);
  const closing = field('close-report');
  closing.hidden = !report || report.review !== null;
  closing.dataset.report = report ? String(report.report.id) : '';
}

function pickCharacter(character) {
  field('act-character').value = character;
}

function showReport(view) {
  const report = view.report;
  const closed = view.review ? ` · closed: ${view.review.outcome}` : ' · open';
  showPicked(
    `Report ${report.id} · ${report.reported_name}`,
    `${when(report.at_unix_ms)} · reason ${report.reason} · category ${report.category} · reported ${report.reported} · by ${report.reporter}${closed} · comment: ${report.comment}`,
    report.proof,
    view,
  );
  pickCharacter(report.reported);
}

async function loadReports(more) {
  const params = {
    state: field('report-state').value,
    reason: field('report-reason').value,
    reported: field('report-reported').value,
    before: more ? oldestReport : null,
  };
  const response = await fetch(reportsUrl(params));
  const list = field('reports');
  if (!response.ok) {
    say(`Reports: ${response.status} ${await response.text()}`);
    return;
  }
  const views = await response.json();
  const items = views.map((view) => {
    const item = document.createElement('li');
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'online-player';
    button.textContent = `#${view.report.id} · ${view.report.reported_name} · reason ${view.report.reason} · ${when(view.report.at_unix_ms)}`;
    button.addEventListener('click', () => showReport(view));
    item.append(button);
    return item;
  });
  if (more) {
    list.append(...items);
  } else if (items.length === 0) {
    const empty = document.createElement('li');
    empty.className = 'empty';
    empty.textContent = 'No report matches.';
    list.replaceChildren(empty);
  } else {
    list.replaceChildren(...items);
  }
  if (views.length > 0) oldestReport = views[views.length - 1].report.id;
  field('reports-more').hidden = views.length === 0;
  field('report-count').textContent = `${list.querySelectorAll('button').length} shown`;
}

async function loadWorldAudit() {
  const response = await fetch(worldAuditUrl({
    kind: field('world-audit-kind').value,
    character: field('world-audit-character').value,
  }));
  const body = field('world-audit');
  if (!response.ok) {
    body.replaceChildren(emptyRow(`The world audit log cannot be read: ${response.status}.`));
    return;
  }
  const rows = await response.json();
  field('world-audit-count').textContent = `${rows.length} rows`;
  if (rows.length === 0) {
    body.replaceChildren(emptyRow('No row matches.'));
    return;
  }
  body.replaceChildren(...rows.map((row) => {
    const tr = document.createElement('tr');
    tr.className = 'clickable';
    tr.append(cell(when(row.at_unix_ms)), cell(row.kind), cell(row.sim), cell(row.command), cell(row.target), cell(row.result));
    tr.addEventListener('click', () => {
      // An economy row names no player.
      const who = row.character === null ? 'the world' : `character ${row.character} · account ${row.account}`;
      showPicked(`World audit row ${row.id}`, `${when(row.at_unix_ms)} · ${row.kind} · ${row.sim} · ${who}`, row.detail, null);
      if (row.character !== null) {
        pickCharacter(row.character);
      }
    });
    return tr;
  }));
}

async function loadEconomy() {
  const character = field('act-character').value.trim();
  const body = field('economy');
  if (character === '') {
    say('Type or pick a character id first.');
    return;
  }
  const response = await fetch(economyUrl(character));
  if (!response.ok) {
    body.replaceChildren(emptyRow(`The rows cannot be read: ${response.status} ${await response.text()}`));
    return;
  }
  const views = await response.json();
  field('economy-count').textContent = `${views.length} rows`;
  if (views.length === 0) {
    body.replaceChildren(emptyRow('The character has no coin or item change.'));
    return;
  }
  body.replaceChildren(...views.map((view) => {
    const tr = document.createElement('tr');
    const tick = document.createElement('input');
    tick.type = 'checkbox';
    tick.value = String(view.row.id);
    tick.disabled = view.rolled_back;
    tick.setAttribute('aria-label', `row ${view.row.id}`);
    const box = document.createElement('td');
    box.append(tick);
    const mine = view.row.character === character;
    tr.append(
      box,
      cell(when(view.row.at_unix_ms)),
      cell(view.rolled_back ? `${view.row.kind} (rolled back)` : view.row.kind),
      cell(mine ? 'this one' : view.row.character),
      cell(economyChange(view.row)),
      cell(view.row.other ?? ''),
    );
    return tr;
  }));
}

/** Sends `path` with the request of `built`, or says its error; then reads the lists again. */
async function act(path, built) {
  if (built.error) {
    say(built.error);
    return;
  }
  say('Sending…');
  try {
    const answer = await sendStaff(path, built.request);
    say(answer.ok ? `Done: ${answer.text}` : answer.text);
  } catch (failure) {
    say(`Not sent: ${failure.message ?? failure}`);
  }
}

async function loadLoginBans() {
  const body = field('login-bans');
  const response = await fetch(LOGIN_BANS_URL);
  if (!response.ok) {
    body.replaceChildren(emptyRow(`The login bans cannot be read: ${response.status}.`));
    return;
  }
  const bans = await response.json();
  field('login-ban-count').textContent = `${bans.length} bans`;
  if (bans.length === 0) {
    body.replaceChildren(emptyRow('No login ban.'));
    return;
  }
  body.replaceChildren(...bans.map((ban) => {
    const tr = document.createElement('tr');
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.textContent = 'Remove';
    remove.addEventListener('click', async () => {
      await act('login-bans/remove', removeLoginBanRequest(ban, reason()));
      await loadLoginBans();
    });
    const removeCell = document.createElement('td');
    removeCell.append(remove);
    tr.append(
      cell(when(ban.banned_at_unix_ms)),
      cell(ban.kind),
      cell(ban.value ?? 'does not open with this contact key'),
      cell(ban.reason),
      cell(ban.banned_by ?? ''),
      removeCell,
    );
    return tr;
  }));
}

async function showContact() {
  const picked = characterId(character());
  if (!picked) {
    say('Type or pick a character id first.');
    return;
  }
  const response = await fetch(contactUrl(picked));
  if (!response.ok) {
    say(`Contact: ${response.status} ${await response.text()}`);
    return;
  }
  const contact = await response.json();
  const address = contact.last_address === null ? 'none' : `${contact.last_address} at ${when(contact.last_address_at_unix_ms)}`;
  showPicked(
    `Contact of account ${contact.account}`,
    `email ${contact.email ?? 'none'}${contact.email_verified ? ' (verified)' : ''} · last address ${address} · Discord ${contact.discord_username ?? 'none'} ${contact.discord_user_id ?? ''}`,
    contact,
    null,
  );
}

const character = () => field('act-character').value;
const reason = () => field('act-reason').value;

field('warn').addEventListener('click', () => act('warn', warnRequest(character(), field('act-warning').value, reason())));
field('kick').addEventListener('click', () => act('kick', kickRequest(character(), reason())));
field('mute').addEventListener('click', () => act('mute', holdRequest(character(), field('act-mute-minutes').value, reason())));
field('jail').addEventListener('click', () => act('jail', holdRequest(character(), field('act-jail-minutes').value, reason())));
field('ban').addEventListener('click', () => act('ban', banRequest(character(), field('act-ban-hours').value, reason())));
field('economy-load').addEventListener('click', loadEconomy);
field('contact').addEventListener('click', showContact);
field('clear-totp').addEventListener('click', () => act('clear-totp', accountRequest(character(), reason())));
field('login-bans-load').addEventListener('click', loadLoginBans);
field('login-ban-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const built = loginBanRequest(field('login-ban-kind').value, field('login-ban-value').value, character(), reason());
  await act('login-bans/add', built);
  await loadLoginBans();
});
field('economy-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const ids = [...field('economy').querySelectorAll('input:checked')].map((tick) => Number(tick.value));
  await act('rollback', rollbackRequest(character(), ids, reason()));
  await loadEconomy();
});
field('close-report').addEventListener('submit', async (event) => {
  event.preventDefault();
  const id = event.currentTarget.dataset.report;
  await act(`reports/${id}/close`, closeRequest(field('close-outcome').value));
  await loadReports(false);
});
field('report-filter').addEventListener('submit', (event) => {
  event.preventDefault();
  loadReports(false);
});
field('reports-more').addEventListener('click', () => loadReports(true));
field('world-audit-filter').addEventListener('submit', (event) => {
  event.preventDefault();
  loadWorldAudit();
});
field('logout').addEventListener('click', async () => {
  await fetch(LOGOUT_URL, { method: 'POST', headers: ADMIN_HEADERS });
  window.location.assign('/login');
});

/** Fills the roles table and turns off what the user's rank may not do. */
function showRoles() {
  field('roles').replaceChildren(...roles.map((row) => {
    const tr = document.createElement('tr');
    tr.append(cell(row.action.replace('staff_', '').replaceAll('_', ' ')), cell(row.role));
    return tr;
  }));
  for (const button of document.querySelectorAll('[data-action]')) {
    button.disabled = !mayDo(myRank, button.dataset.action, roles);
  }
  const auditAllowed = mayDo(myRank, WORLD_AUDIT_ACTION, roles);
  field('world-audit-block').hidden = !auditAllowed;
  field('economy-block').hidden = !auditAllowed;
  field('login-bans-block').hidden = !mayDo(myRank, LOGIN_BANS_ACTION, roles);
}

const meResponse = await fetch(ME_URL);
if (meResponse.ok) {
  const me = await meResponse.json();
  myRank = me.actor.rank;
  field('me').textContent = `${me.actor.username} · ${RANK_NAMES[me.actor.rank]} · ${me.mode} mode`;
  field('logout').hidden = me.mode !== 'server';
}
const rolesResponse = await fetch(ROLES_URL);
roles = rolesResponse.ok ? await rolesResponse.json() : [];
showRoles();
// A name clicked in the Server page's world chat comes as ?character=<id>.
const askedCharacter = characterId(new URLSearchParams(window.location.search).get('character') ?? '');
if (askedCharacter !== null) {
  pickCharacter(askedCharacter);
  field('act-character').focus();
}
await loadReports(false);
if (mayDo(myRank, WORLD_AUDIT_ACTION, roles)) {
  await loadWorldAudit();
}
if (mayDo(myRank, LOGIN_BANS_ACTION, roles)) {
  await loadLoginBans();
}
