// SPDX-License-Identifier: AGPL-3.0-or-later
import { test } from 'node:test';
import assert from 'node:assert/strict';

import {
  CHANNELS, channelLabel, chatStreamUrl, chatUrl, controlRequest, cpuText, keepNewest, logStreamUrl, logUrl,
  memoryText, programState, showsLine, stackSummary, staffUrl, uptimeText,
} from './server.js';

test('the stack commands go to their route, and a restart may name one server', () => {
  assert.deepEqual(controlRequest('stop'), { url: '/api/control/stop', body: {} });
  assert.deepEqual(controlRequest('restart', 'sim-2'), { url: '/api/control/restart', body: { program: 'sim-2' } });
  assert.match(controlRequest('stop', 'edge').error, /every server/);
  assert.match(controlRequest('restart', '../x').error, /No server/);
  assert.match(controlRequest('restart', 'sim-9').error, /No server/);
  assert.match(controlRequest('dance').error, /Unknown/);
});

test('the chat addresses take a channel and a line number', () => {
  assert.equal(chatUrl('', 0), '/api/chat');
  assert.equal(chatUrl('area', 12), '/api/chat?channel=area&after=12');
  assert.equal(chatStreamUrl('', 5), '/api/chat/stream?after=5');
});

test('the log addresses escape the name', () => {
  assert.equal(logUrl('sim-1.log', 10), '/api/logs/sim-1.log?tail=10');
  assert.equal(logUrl('../x'), '/api/logs/..%2Fx?tail=1000');
  assert.equal(logStreamUrl('edge.log', 42), '/api/logs/edge.log/stream?from=42');
});

test('the level filter and the search pick the lines', () => {
  const warn = { text: 'a  WARN slow tick', level: 'warn' };
  const info = { text: 'a  INFO Joined', level: 'info' };
  const plain = { text: 'panicked at', level: null };
  assert.equal(showsLine(info, 'all', ''), true);
  assert.equal(showsLine(plain, 'all', ''), true);
  assert.equal(showsLine(info, 'warnings', ''), false);
  assert.equal(showsLine(warn, 'warnings', ''), true);
  assert.equal(showsLine(warn, 'errors', ''), false);
  assert.equal(showsLine(info, 'all', ' joined '), true, 'the search ignores case');
  assert.equal(showsLine(warn, 'all', 'joined'), false);
});

test('only the newest lines are kept', () => {
  assert.deepEqual(keepNewest([1, 2], [3, 4], 3), [2, 3, 4]);
  assert.deepEqual(keepNewest([], [1], 3), [1]);
});

test('the server figures read as text', () => {
  assert.equal(uptimeText(null), '–');
  assert.equal(uptimeText(45), '45 s');
  assert.equal(uptimeText(720), '12 min');
  assert.equal(uptimeText(3 * 3600 + 5 * 60), '3 h 5 min');
  assert.equal(uptimeText(2 * 86400 + 4 * 3600), '2 d 4 h');
  assert.equal(memoryText(512 * 1024 * 1024), '512 MiB');
  assert.equal(memoryText(3 * 1024 * 1024 * 1024), '3.0 GiB');
  assert.equal(memoryText(undefined), '–');
  assert.equal(cpuText(12.345), '12.3 %');
  assert.equal(cpuText(null), '–');
});

test('the stack summary names the control, the work and the running servers', () => {
  const programs = [{ name: 'edge', running: true }, { name: 'sim-1', running: false }];
  assert.match(stackSummary({ control: false, programs: [] }), /No live stack control/);
  assert.equal(stackSummary({ control: true, busy: 'restart sim-1', programs }), 'Working: restart sim-1.');
  assert.equal(stackSummary({ control: true, busy: null, running: true, programs }), 'The stack is started: 1 of 2 servers run.');
  assert.equal(programState(programs[0], null), 'running');
  assert.equal(programState(programs[1], null), 'stopped');
  assert.equal(programState(programs[1], 'start'), 'busy');
});

test('every public channel has a label and the staff address names the character', () => {
  assert.equal(CHANNELS.length, 10);
  assert.equal(channelLabel('area_announce'), 'Area announce');
  assert.equal(channelLabel('unknown'), 'unknown');
  assert.equal(staffUrl('0b1c2d3e-0000-4000-8000-000000000001'), '/staff?character=0b1c2d3e-0000-4000-8000-000000000001');
});
