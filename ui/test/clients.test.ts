// Known clients in the dashboard: the address checks (the same ones as the server), the problems
// of a list at the paths the server uses, and the label a session gets.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { clientCounts, clientLabel, isNetwork, knownClientIssues, knownPlayerIssues } from '../src/lib/clients.ts';

test('addresses and networks are checked like the server does', () => {
  for (const ok of ['172.30.8.20', '192.168.30.0/28', '0.0.0.0/0', '2001:db8::/48', '::1', '::', '::ffff:192.0.2.7', '2001:db8:0:0:0:0:0:1', 'fe80::1/64']) {
    assert.ok(isNetwork(ok), ok);
  }
  for (const bad of ['', 'nope', '10.0.0.0/33', '10.0.0.256', '10.0.0', '01.2.3.4', '10.0.0.1/', '10.0.0.1/8/8', '2001:db8::/129', '2001:::1', '1:2:3:4:5:6:7:8:9', '1:2:3:4:5:6:7', '10.0.0.1-10.0.0.9', 'g::1']) {
    assert.ok(!isNetwork(bad), bad);
  }
});

test('a valid list has no problems and overlapping ranges are fine', () => {
  const list = [
    { name: 'transcoder80', match: ['172.30.8.20'] },
    { name: 'DVR server', match: ['192.168.30.0/28', '2001:db8::/48'], description: 'records' },
    { name: 'lab', match: ['172.30.0.0/16'] },
  ];
  assert.deepEqual(knownClientIssues(list), []);
  assert.deepEqual(knownClientIssues(undefined), []);
});

test('problems come at the paths of the server', () => {
  const issues = knownClientIssues([
    { name: 'a', match: ['10.0.0.1', 'nope'] },
    { name: 'a', match: [] },
    { name: '  ', match: ['10.0.0.2'] },
    { name: ' padded', match: ['10.0.0.3'] },
  ]);
  const at = Object.fromEntries(issues.map((i) => [i.path, i.message]));
  assert.match(at['settings.known_clients[0].match'], /"nope" is not an IP address or network/);
  assert.match(at['settings.known_clients[1].name'], /unique/);
  assert.match(at['settings.known_clients[1].match'], /IP address or network, or a user agent text/i);
  assert.match(at['settings.known_clients[2].name'], /Give the client a name/);
  assert.match(at['settings.known_clients[3].name'], /start or end with a space/);
  assert.equal(issues.length, 5);
  const several = knownClientIssues([{ name: 'x', match: ['10.0.0.1', 'a', '10.0.0.0/40'] }]);
  assert.equal(several.length, 1);
  assert.match(several[0].message, /"a", "10.0.0.0\/40" are not IP addresses or networks/);
});

test('the client of a session: the known name, else the user, else the address', () => {
  assert.deepEqual(clientLabel({ client: 'DVR server', user: 'ann', ip: '10.0.0.1' }), { text: 'DVR server', kind: 'client' });
  assert.deepEqual(clientLabel({ user: 'ann', ip: '10.0.0.1' }), { text: 'ann', kind: 'user' });
  // A claimed name comes after the admitted user and before the bare address.
  assert.deepEqual(clientLabel({ client_claimed: 'transcoder99', ip: '10.0.0.1' }), { text: 'transcoder99', kind: 'claimed' });
  assert.deepEqual(clientLabel({ client_claimed: 'transcoder99', user: 'ann' }), { text: 'ann', kind: 'user' });
  assert.deepEqual(clientLabel({ client_claimed: 'transcoder99', client: 'DVR server' }), { text: 'DVR server', kind: 'client' });
  assert.deepEqual(clientLabel({ ip: '10.0.0.1', remote: '10.0.0.1:5000' }), { text: '10.0.0.1', kind: 'ip' });
  assert.deepEqual(clientLabel({ remote: '10.0.0.1:5000' }), { text: '10.0.0.1:5000', kind: 'ip' });
  assert.deepEqual(clientLabel({}), { text: '-', kind: 'none' });
});

test('client names are counted, sorted, claimed ones too, and unnamed sessions are left out', () => {
  assert.deepEqual(clientCounts([{ client: 'b' }, { client: 'a' }, { client: 'b' }, {}, { user: 'x' }, { client_claimed: 'c' }, { client: 'b', client_claimed: 'c' }]), [
    ['a', 1],
    ['b', 3],
    ['c', 2],
  ]);
});

test('a client or player may list addresses, user agents or both', () => {
  assert.deepEqual(
    knownClientIssues([
      { name: 'Flussonic', user_agents: ['Flussonic'] },
      { name: 'Box', match: ['192.0.2.0/24'], user_agents: ['Exo'], combine: 'all' },
    ]),
    [],
  );
  assert.deepEqual(
    knownPlayerIssues([
      { name: 'VLC', user_agent: ['VLC/'] },
      { name: 'Lab', addresses: ['192.0.2.0/24'] },
    ]),
    [],
  );
  const at = Object.fromEntries(
    [
      ...knownClientIssues([{ name: 'a', user_agents: [''] }, { name: 'b', user_agents: ['x'.repeat(129)] }]),
      ...knownPlayerIssues([{ name: 'p' }, { name: 'q', addresses: ['nope'] }]),
    ].map((i) => [i.path, i.message]),
  );
  assert.match(at['settings.known_clients[0].user_agents'], /1 to 128 characters/);
  assert.match(at['settings.known_clients[1].user_agents'], /1 to 128 characters/);
  assert.match(at['settings.known_players[0].user_agent'], /user agent text, or an IP address/);
  assert.match(at['settings.known_players[1].addresses'], /"nope" is not an IP address or network/);
});
