// The addresses of RIST outputs: `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { playUrls } from '../src/lib/playurls.ts';
import type { CfgStream } from '../src/lib/streamcfg.ts';
import { GLOBAL_TYPES } from '../src/lib/descramble.ts';

const here = { protocol: 'http:', hostname: 'gw.example.net', port: '8000' };
const stream = (outputs: Record<string, unknown>[]): CfgStream => ({ id: 's1', inputs: [], outputs }) as unknown as CfgStream;

test('a RIST listener output is played from the server, a caller is a destination', () => {
  const urls = playUrls(stream([
    { type: 'rist', id: 'a', mode: 'listener', port: 8000 },
    { type: 'rist', id: 'b', mode: 'caller', host: 'rx.example.net', port: 8002, enabled: false },
  ]), null, here);
  assert.deepEqual(urls.map((u) => [u.group, u.protocol, u.output, u.url, u.enabled]), [
    ['rist', 'RIST', 'a', 'rist://gw.example.net:8000', true],
    ['push', 'RIST', 'b', 'rist://rx.example.net:8002', false],
  ]);
});

test('RIST gets the global descramble default', () => {
  assert.ok(GLOBAL_TYPES.includes('rist'));
});
