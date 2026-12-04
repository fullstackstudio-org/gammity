// The capture file (pcap) source form: the flow check and the input it builds. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { flowProblem, pcapInput } from '../src/lib/pcap.ts';

test('an empty flow is fine: the first flow with a transport stream is played', () => {
  assert.equal(flowProblem(''), null);
  assert.equal(flowProblem('   '), null);
});

test('a flow is an address and a port', () => {
  assert.equal(flowProblem('239.1.1.1:5000'), null);
  assert.equal(flowProblem(' [ff02::1]:5000 '), null);
  assert.match(flowProblem('239.1.1.1') ?? '', /address and a port/);
  assert.match(flowProblem('nope:1') ?? '', /address and a port/);
  assert.match(flowProblem('300.1.1.1:5000') ?? '', /0 to 255/);
  assert.match(flowProblem('239.1.1.1:0') ?? '', /1 to 65535/);
  assert.match(flowProblem('239.1.1.1:70000') ?? '', /1 to 65535/);
});

test('the input leaves defaults out', () => {
  assert.equal(pcapInput('p', '  ', '', true), null);
  assert.deepEqual(pcapInput('p', ' /x/a.pcap ', '', true), { type: 'pcap', id: 'p', path: '/x/a.pcap' });
  assert.deepEqual(pcapInput('p', '/x/a.pcap', '239.1.1.1:5000', false), {
    type: 'pcap',
    id: 'p',
    path: '/x/a.pcap',
    flow: '239.1.1.1:5000',
    loop: false,
  });
});
