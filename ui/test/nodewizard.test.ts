// The logic of the Add node wizard: the steps of each relation, what each step needs before Next, and
// the request bodies and config entries the last step sends. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { test } from 'node:test';
import type { NodesOverview } from '../src/lib/api-types.ts';
import {
  appeared,
  asksName,
  checkCode,
  checkProblem,
  codesBody,
  testLine,
  connectProblem,
  downstreamGrant,
  downstreamShare,
  finishLabel,
  hostLabel,
  isInsecureRefusal,
  joinBody,
  makesCode,
  managedEntry,
  neighborWay,
  newForm,
  nodeId,
  pastesCode,
  shareProblem,
  startBody,
  stepsFor,
  suggestedName,
  summaryOf,
  testBody,
  upstreamEntry,
  upstreamMirror,
  upstreamTake,
  writesEntry,
  type Context,
  type WizardForm,
} from '../src/lib/nodewizard.ts';

/** A join code the way the server encodes it (crates/gammity-api/src/pairing/code.rs). */
function realCode(kind: 'cluster' | 'link', target: string, url = 'https://a.example.com:8443', expiresInS = 3600): string {
  const exp = Buffer.alloc(8);
  exp.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 1000) + expiresInS));
  const text = (t: string) => Buffer.concat([Buffer.from([Buffer.byteLength(t)]), Buffer.from(t)]);
  const body = Buffer.concat([Buffer.from([1, kind === 'cluster' ? 1 : 2, 0]), Buffer.alloc(8, 1), Buffer.alloc(20, 2), exp, text(target), text(url)]);
  return `gmj1-${Buffer.concat([body, createHash('sha256').update(body).digest().subarray(0, 4)]).toString('base64url')}`;
}

const none = { upstream: [], downstream: [], neighbor: [], all: [] };
const ctx = (over: Partial<Context> = {}): Context => ({ clustered: false, taken: none, ...over });
const form = (over: Partial<WizardForm> = {}): WizardForm => ({ ...newForm(), ...over });
const keys = (f: WizardForm, c = ctx()) => stepsFor(f, c).map((s) => s.key);

test('every relation has at most four steps, and a step with nothing to choose is left out', () => {
  assert.deepEqual(keys(form()), ['relation', 'connect', 'share', 'check']);
  assert.deepEqual(keys(form({ relation: 'upstream' })), ['relation', 'connect', 'share', 'check']);
  assert.deepEqual(keys(form({ relation: 'downstream' })), ['relation', 'connect', 'share', 'check']);
  assert.deepEqual(keys(form({ relation: 'neighbor', neighborStart: 'start' })), ['relation', 'connect', 'share', 'check']);
  assert.deepEqual(keys(form({ relation: 'neighbor', neighborStart: 'join' })), ['relation', 'connect', 'check']);
  assert.deepEqual(keys(form({ relation: 'neighbor', neighborStart: 'join' }), ctx({ clustered: true })), ['relation', 'connect', 'share', 'check']);
  assert.deepEqual(keys(form({ relation: 'managed' })), ['relation', 'connect', 'check']);
});

test('a neighbor on a clustered server makes a code; without a cluster it starts or joins', () => {
  assert.equal(neighborWay(form({ neighborStart: 'join' }), true), 'make');
  assert.equal(neighborWay(form({ neighborStart: 'join' }), false), 'join');
  assert.equal(neighborWay(form({ neighborStart: 'start' }), false), 'start');
  const down = form({ relation: 'downstream' });
  assert.equal(makesCode(down, ctx()), true);
  assert.equal(pastesCode(down, ctx()), false);
  assert.equal(pastesCode(form({ relation: 'upstream' }), ctx()), true);
  assert.equal(pastesCode(form({ relation: 'upstream', hand: true }), ctx()), false);
  assert.equal(pastesCode(form({ relation: 'neighbor', neighborStart: 'join' }), ctx()), true);
  assert.equal(makesCode(form({ relation: 'neighbor' }), ctx({ clustered: true })), true);
  assert.equal(writesEntry(form({ relation: 'managed' })), true);
  assert.equal(writesEntry(form({ relation: 'upstream', hand: true })), true);
  assert.equal(writesEntry(form({ relation: 'upstream' })), false);
});

test('an upstream by code is paste, Next, Next, Save: only a link code that has not expired passes', () => {
  const c = ctx();
  assert.equal(connectProblem(form({ relation: 'upstream' }), c), 'Paste the join code first.');
  assert.match(connectProblem(form({ relation: 'upstream', code: 'hello' }), c) ?? '', /starts with gmj1-/);
  const good = form({ relation: 'upstream', code: realCode('link', 'edge') });
  assert.equal(connectProblem(good, c), null);
  assert.equal(shareProblem(good, c), null, 'the defaults are chosen: nothing to fill in');
  assert.equal(checkProblem(good, c), null, 'the name is generated');
  assert.equal(nodeId(good, c), 'upstream-1');
  assert.equal(finishLabel(good, c), 'Save');
  // A code that carries whitespace from the copy is still read, and sent whole.
  assert.equal(joinBody({ ...good, code: ` ${good.code.slice(0, 20)}\n${good.code.slice(20)} ` }, c).code, good.code);
  assert.match(connectProblem({ ...good, code: realCode('link', 'edge', 'https://a.example.com:8443', -10) }, c) ?? '', /expired/);
});

test('a code for the other relation says so and names the relation it is for', () => {
  const asUpstream = checkCode(form({ relation: 'upstream', code: realCode('cluster', 'node-2') }), ctx());
  assert.match(asUpstream.problem ?? '', /joins a cluster/);
  assert.equal(asUpstream.other, 'neighbor');
  const asNeighbor = checkCode(form({ relation: 'neighbor', neighborStart: 'join', code: realCode('link', 'edge') }), ctx());
  assert.equal(asNeighbor.other, 'upstream');
  assert.equal(checkCode(form({ relation: 'upstream', code: '' }), ctx()).problem, null);
});

test('the defaults of an upstream take nothing by themselves and relay the archive', () => {
  const f = form({ relation: 'upstream' });
  assert.equal(upstreamTake(f), undefined);
  assert.deepEqual(upstreamMirror(f), { dvr: 'proxy' });
  assert.deepEqual(upstreamTake({ ...f, take: 'all' }), { streams: 'all' });
  assert.deepEqual(upstreamTake({ ...f, take: 'selection', takeTags: ['hd', ' '], takeIds: [] }), { streams: { tags: ['hd'] } });
  assert.equal(shareProblem({ ...f, take: 'selection' }, ctx()), 'Name at least one channel, category or tag.');
  assert.equal(shareProblem({ ...f, take: 'selection', takeCategories: ['news'] }, ctx()), null);
  // What is switched off and an archive copy are written; the ceiling's own defaults are not.
  assert.deepEqual(upstreamMirror({ ...f, archive: 'copy' }), undefined);
  assert.deepEqual(upstreamMirror({ ...f, archive: 'off', guide: false, preview: false, meta: false }), { dvr: 'off', epg: false, meta: false, preview: false });
});

test('joining by code sends the choices; the id is the generated or the typed name', () => {
  const c = ctx({ taken: { ...none, upstream: ['upstream-1'] } });
  const f = form({ relation: 'upstream', code: realCode('link', 'edge'), take: 'all', insecure: true });
  assert.deepEqual(joinBody(f, c), { code: f.code, id: 'upstream-2', take: { streams: 'all' }, mirror: { dvr: 'proxy' }, allow_insecure: true });
  assert.deepEqual(joinBody({ ...f, name: 'origin', insecure: false }, c), { code: f.code, id: 'origin', take: { streams: 'all' }, mirror: { dvr: 'proxy' } });
  assert.equal(checkProblem({ ...f, name: 'upstream-1' }, c), 'There is already a upstream with this id.');
  assert.match(checkProblem({ ...f, name: 'Bad Name' }, c) ?? '', /lower case/);
});

test('an upstream by hand needs an address, a name there and a key, and is written as a node entry', () => {
  const c = ctx();
  const f = form({ relation: 'upstream', hand: true });
  assert.match(connectProblem(f, c) ?? '', /Enter the address/);
  const ok = { ...f, otherUrl: 'https://origin.example.net:8443/', peerId: 'edge-1', key: 'k'.repeat(40) };
  assert.equal(connectProblem(ok, c), null);
  assert.match(connectProblem({ ...ok, key: 'short' }, c) ?? '', /32 characters/);
  assert.deepEqual(upstreamEntry({ ...ok, take: 'all' }, c), { id: 'upstream-1', relation: 'upstream', url: 'https://origin.example.net:8443', peer: 'edge-1', key: 'k'.repeat(40), take: { streams: 'all' }, mirror: { dvr: 'proxy' } });
  assert.equal(upstreamEntry({ ...ok, otherUrl: 'http://10.0.0.5:8443' }, c).allow_plaintext, true);
  assert.deepEqual(testBody(ok, c).relation, 'upstream');
});

test('a downstream makes a code with the grant; only what differs from the default is written', () => {
  const c = ctx();
  const f = form({ relation: 'downstream', ownUrl: 'https://origin.example.net:8443' });
  assert.equal(connectProblem(f, c), null);
  assert.equal(connectProblem({ ...f, ownUrl: 'origin' }, c) !== null, true);
  assert.deepEqual(downstreamShare(f), ['ts', 'meta', 'epg', 'preview', 'dvr']);
  assert.equal(downstreamGrant(f), undefined);
  assert.deepEqual(codesBody(f, c), { relation: 'downstream', id: 'downstream-1', url: 'https://origin.example.net:8443', expires_in_s: 900 });
  const narrow = { ...f, see: 'all' as const, catchup: false, archiveCopy: true, guide: false, insecure: true, expires: 3600, name: 'partner' };
  assert.deepEqual(downstreamShare(narrow), ['ts', 'meta', 'preview', 'dvr_mirror']);
  assert.deepEqual(codesBody(narrow, c), { relation: 'downstream', id: 'partner', url: 'https://origin.example.net:8443', expires_in_s: 3600, allow_insecure: true, grant: { streams: 'all', share: ['ts', 'meta', 'preview', 'dvr_mirror'] } });
  assert.deepEqual(downstreamGrant({ ...f, see: 'selection', seeTags: ['partner'] }), { streams: { tags: ['partner'] } });
  assert.equal(shareProblem({ ...f, see: 'selection' }, c) !== null, true);
  assert.equal(finishLabel(f, c), 'Make code');
});

test('a neighbor on a clustered server makes a code with its roles and zone as the policy', () => {
  const c = ctx({ clustered: true, taken: { ...none, neighbor: ['node-1'] } });
  const f = form({ relation: 'neighbor', ownUrl: 'https://10.0.0.11:8443', roles: ['deliver', 'ingest'], zone: ' ams ' });
  assert.equal(connectProblem(f, c), null);
  assert.deepEqual(codesBody(f, c), { relation: 'neighbor', id: 'node-2', url: 'https://10.0.0.11:8443', expires_in_s: 900, policy: { roles: ['ingest', 'deliver'], zone: 'ams' } });
  assert.equal(shareProblem({ ...f, roles: [] }, c), 'Choose at least one thing the node does.');
  assert.equal(asksName(f, c), true);
});

test('start a cluster here shares guide sources and transcoding profiles, never access', () => {
  const c = ctx();
  const f = form({ relation: 'neighbor', neighborStart: 'start', ownUrl: 'https://10.0.0.11:8443' });
  assert.equal(connectProblem(f, c), null);
  assert.deepEqual(startBody(f), { url: 'https://10.0.0.11:8443', share: ['epg.sources', 'transcode_profiles'] });
  assert.deepEqual(startBody({ ...f, shareProfiles: false }).share, ['epg.sources']);
  assert.deepEqual(startBody({ ...f, shareGuideSources: false, shareProfiles: false }).share, []);
  assert.equal(finishLabel(f, c), 'Start cluster');
  assert.equal(asksName(f, c), false);
  // A plain http address asks for the switch before Next.
  const plain = { ...f, ownUrl: 'http://10.0.0.11:8443' };
  assert.match(connectProblem(plain, c) ?? '', /plain http/);
  assert.equal(connectProblem({ ...plain, plaintext: true }, c), null);
  assert.deepEqual(startBody({ ...plain, plaintext: true }).allow_plaintext, true);
  assert.match(summaryOf(f, c), /first node of a new cluster/);
});

test('joining a cluster needs a cluster code and this server\'s address, and sends both', () => {
  const c = ctx();
  const f = form({ relation: 'neighbor', neighborStart: 'join', ownUrl: 'https://10.0.0.12:8443', code: realCode('cluster', 'node-3', 'https://a.example.com:8443') });
  assert.equal(connectProblem(f, c), null);
  assert.match(connectProblem({ ...f, ownUrl: '' }, c) ?? '', /Enter the address/);
  assert.equal(connectProblem({ ...f, code: '' }, c), 'Paste the join code first.');
  assert.deepEqual(joinBody({ ...f, insecure: true }, c), { code: f.code, url: 'https://10.0.0.12:8443', allow_insecure: true });
  assert.match(summaryOf(f, c), /joins the cluster at https:\/\/a\.example\.com:8443 as the node node-3/);
  assert.equal(finishLabel(f, c), 'Join cluster');
  assert.equal(checkProblem(f, c), null, 'the node is named by the code');
});

test('a managed server needs an address and a token; its id follows the name and is unique', () => {
  const c = ctx({ taken: { ...none, all: ['headend-b'] } });
  const f = form({ relation: 'managed', otherUrl: 'https://headend-b.example.net:8000', token: 'gmt_abc' });
  assert.equal(connectProblem(f, c), null);
  assert.equal(connectProblem({ ...f, token: ' ' }, c), 'Enter an API token of that server.');
  assert.match(connectProblem({ ...f, otherUrl: 'headend' }, c) ?? '', /not an address/);
  assert.equal(hostLabel('https://headend-b.example.net:8000'), 'headend-b');
  assert.equal(hostLabel('http://10.0.0.5:8000'), '');
  assert.equal(suggestedName(f, c), 'headend-b');
  // The generated id is made unique; a name typed by the person becomes the display name.
  assert.equal(nodeId(f, c), 'headend-b-2');
  assert.deepEqual(managedEntry(f, c), { id: 'headend-b-2', relation: 'managed', url: 'https://headend-b.example.net:8000', token: 'gmt_abc' });
  assert.deepEqual(managedEntry({ ...f, name: 'Headend B' }, ctx()), { id: 'headend-b', relation: 'managed', name: 'Headend B', url: 'https://headend-b.example.net:8000', token: 'gmt_abc' });
  assert.deepEqual(testBody(f, c), { relation: 'managed', id: 'headend-b-2', node: managedEntry(f, c) });
  assert.equal(finishLabel(f, c), 'Save');
});

test('the new node is found in the list once the other server has used the code', () => {
  const overview = { self: { id: 'a', cluster: false }, legacy: {}, nodes: [{ id: 'edge', relation: 'downstream' }, { id: 'edge', relation: 'upstream' }] } as unknown as NodesOverview;
  assert.equal(appeared(overview, 'downstream', 'edge')?.relation, 'downstream');
  assert.equal(appeared(overview, 'neighbor', 'edge'), undefined);
  assert.equal(appeared(null, 'downstream', 'edge'), undefined);
});

test('the answers that ask for insecure pairing are recognised', () => {
  assert.equal(isInsecureRefusal('insecure_refused'), true);
  assert.equal(isInsecureRefusal('plaintext_listener'), true);
  assert.equal(isInsecureRefusal('bad_code'), false);
  assert.equal(isInsecureRefusal(undefined), false);
});

test('a test answer is one capitalised line with the time inside its bracket', () => {
  assert.equal(testLine('the token was refused (401)', 1), 'The token was refused (401, 1 ms)');
  assert.equal(testLine('connected', 12), 'Connected (12 ms)');
  assert.equal(testLine('Connected', null), 'Connected');
  assert.equal(testLine('', 5), '5 ms');
  assert.equal(testLine('  version 0.8.1 (compatible)  ', 7), 'Version 0.8.1 (compatible, 7 ms)');
});
