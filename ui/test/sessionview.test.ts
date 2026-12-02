// The Sessions overview: grouping, the client chips, the application name and the close question.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { appLabel, clientChips, closeQuestion, groupSessions, isNamed, type SessionLike } from '../src/lib/sessionview.ts';

const s = (id: number, stream: string, extra: Partial<SessionLike> = {}): SessionLike => ({
  id,
  stream,
  protocol: 'srt',
  bitrate_bps: 1_000_000,
  bytes_sent: 1000,
  ip: '10.0.0.1',
  ...extra,
});
const name = (id: string) => ({ mtv: 'MTV', news: 'News' })[id] ?? id;

test('the application of a caller is shown as a person reads it', () => {
  assert.equal(appLabel('v26.11-0-release'), 'Flussonic 26.11');
  assert.equal(appLabel('ffmpeg 7.1'), 'ffmpeg 7.1');
  assert.equal(appLabel(undefined), null);
});

test('grouping by client: named clients first, bare addresses last, numbers per group', () => {
  const list = [
    s(1, 'mtv', { client_claimed: 'transcoder99', client_app: 'v26.11-0-release', ip: '192.168.30.1' }),
    s(2, 'news', { client_claimed: 'transcoder99', client_app: 'v26.11-0-release', ip: '192.168.30.1' }),
    s(3, 'mtv', { ip: '10.9.9.9' }),
    s(4, 'mtv', { client: 'DVR server', ip: '192.168.30.5', bitrate_bps: 3_000_000 }),
  ];
  const groups = groupSessions(list, 'client', name);
  assert.deepEqual(
    groups.map((g) => [g.title, g.kind, g.sessions.length]),
    [
      ['DVR server', 'client', 1],
      ['transcoder99', 'claimed', 2],
      ['10.9.9.9', 'ip', 1],
    ],
  );
  const t = groups[1];
  assert.equal(t.app, 'Flussonic 26.11');
  assert.deepEqual(t.addresses, ['192.168.30.1']);
  assert.equal(t.rate, 2_000_000);
  assert.equal(t.streams, 2);
  assert.equal(groups[0].app, null);
});

test('grouping by stream and flat', () => {
  const list = [s(1, 'news'), s(2, 'mtv'), s(3, 'news')];
  assert.deepEqual(groupSessions(list, 'stream', name).map((g) => [g.title, g.sessions.length]), [['MTV', 1], ['News', 2]]);
  const flat = groupSessions(list, 'flat', name);
  assert.equal(flat.length, 1);
  assert.equal(flat[0].sessions.length, 3);
  assert.deepEqual(groupSessions([], 'flat', name), []);
});

test('chips: named clients with sessions, streams and rate; addresses are not chips', () => {
  const chips = clientChips([
    s(1, 'a', { client: 'transcoder80' }),
    s(2, 'b', { client: 'transcoder80' }),
    s(3, 'b', { client: 'transcoder80' }),
    s(4, 'a', { user: 'ann' }),
    s(5, 'a', {}),
  ]);
  assert.deepEqual(chips.map((c) => [c.name, c.sessions, c.streams, c.rate]), [
    ['transcoder80', 3, 2, 3_000_000],
    ['ann', 1, 1, 1_000_000],
  ]);
});

test('the filter knows a client by what the column shows, by known name and by claimed name', () => {
  assert.ok(isNamed({ client: 'a' }, 'a'));
  assert.ok(isNamed({ client_claimed: 'b' }, 'b'));
  assert.ok(isNamed({ user: 'ann' }, 'ann'));
  assert.ok(!isNamed({ user: 'ann' }, 'bob'));
});

test('the close question names the stream, the client and the address', () => {
  const one = closeQuestion([s(1, 'mtv', { client_claimed: 'transcoder99', ip: '192.168.30.1' })], name);
  assert.equal(one.title, 'Close the MTV session of transcoder99 (claimed) (192.168.30.1)?');
  assert.match(one.text, /may reconnect/);
  assert.equal(closeQuestion([s(1, 'mtv', { client: 'DVR server' })], name).title, 'Close the MTV session of DVR server (10.0.0.1)?');
  assert.equal(closeQuestion([s(1, 'mtv')], name).title, 'Close the MTV session (10.0.0.1)?');
  assert.equal(closeQuestion([s(1, 'mtv'), s(2, 'news')], name).title, 'Close 2 sessions?');
});
