// Builds the two demo transponders of the DVB end-to-end scenario from a repo fixture.
//
// The fixture `mpts_3programs.ts` has PAT and PMTs but no service names. This script drops its
// SDT and adds a generated SDT (names, providers, types, one scrambled service) and a NIT that
// announces a second transponder, so the scan wizard has something to show. Everything here is
// synthetic: no real broadcast data.

import { readFileSync, writeFileSync } from 'node:fs';

const PKT = 188;
const SDT_PID = 0x11;
const NIT_PID = 0x10;

function crc32(bytes) {
  let crc = 0xffffffff;
  for (const b of bytes) {
    crc ^= b << 24;
    for (let i = 0; i < 8; i += 1) crc = crc & 0x80000000 ? (crc << 1) ^ 0x04c11db7 : crc << 1;
    crc >>>= 0;
  }
  return crc >>> 0;
}

/** Wraps the table body into a long section with its CRC. */
function section(tableId, idField, body) {
  const length = 5 + body.length + 4;
  const head = [tableId, 0xb0 | (length >> 8), length & 0xff, idField >> 8, idField & 0xff, 0xc1, 0, 0];
  const all = Buffer.from([...head, ...body]);
  const crc = crc32(all);
  return Buffer.concat([all, Buffer.from([crc >>> 24, (crc >>> 16) & 0xff, (crc >>> 8) & 0xff, crc & 0xff])]);
}

function text(s) {
  return Buffer.from(s, 'latin1');
}

function sdt(tsid, onid, services) {
  const body = [onid >> 8, onid & 0xff, 0xff];
  for (const s of services) {
    const prov = text(s.provider);
    const name = text(s.name);
    const desc = Buffer.concat([
      Buffer.from([0x48, 3 + prov.length + name.length, s.type, prov.length]),
      prov,
      Buffer.from([name.length]),
      name,
    ]);
    body.push(
      s.pnr >> 8,
      s.pnr & 0xff,
      0xfc,
      (4 << 5) | (s.scrambled ? 0x10 : 0) | (desc.length >> 8),
      desc.length & 0xff,
      ...desc,
    );
  }
  return section(0x42, tsid, body);
}

function nit(networkId, name, entries) {
  const nameDesc = Buffer.concat([Buffer.from([0x40, text(name).length]), text(name)]);
  const loop = [];
  for (const e of entries) {
    loop.push(e.tsid >> 8, e.tsid & 0xff, e.onid >> 8, e.onid & 0xff);
    let desc = Buffer.alloc(0);
    if (e.mhz) {
      const f = Math.round((e.mhz * 1e6) / 10);
      // Terrestrial delivery system descriptor: 8 MHz, 64-QAM, 3/4, 1/8 guard, 8k mode.
      desc = Buffer.from([0x5a, 11, f >>> 24, (f >>> 16) & 0xff, (f >>> 8) & 0xff, f & 0xff, 0x00, 0x82, 0x9a, 0, 0, 0, 0]);
    }
    loop.push(0xf0 | (desc.length >> 8), desc.length & 0xff, ...desc);
  }
  const body = [
    0xf0 | (nameDesc.length >> 8),
    nameDesc.length & 0xff,
    ...nameDesc,
    0xf0 | (loop.length >> 8),
    loop.length & 0xff,
    ...loop,
  ];
  return section(0x40, networkId, body);
}

function packetize(pid, sect, cc) {
  const p = Buffer.alloc(PKT, 0xff);
  p[0] = 0x47;
  p[1] = 0x40 | (pid >> 8);
  p[2] = pid & 0xff;
  p[3] = 0x10 | (cc & 0x0f);
  p[4] = 0;
  sect.copy(p, 5);
  return p;
}

/** One transponder file: the fixture without its SDT, with generated SDT and NIT packets mixed in. */
function build(fixture, out, { tsid, onid, services, nitEntries, networkName }) {
  const data = readFileSync(fixture);
  const sdtSection = sdt(tsid, onid, services);
  const nitSection = nit(12289, networkName, nitEntries);
  const result = [];
  let ccSdt = 0;
  let ccNit = 0;
  let n = 0;
  for (let i = 0; i + PKT <= data.length; i += PKT) {
    const p = data.subarray(i, i + PKT);
    const pid = ((p[1] & 0x1f) << 8) | p[2];
    if (pid === SDT_PID || pid === NIT_PID) continue;
    result.push(p);
    n += 1;
    if (n % 40 === 0) result.push(packetize(SDT_PID, sdtSection, ccSdt++));
    if (n % 55 === 0) result.push(packetize(NIT_PID, nitSection, ccNit++));
  }
  writeFileSync(out, Buffer.concat(result));
}

/** Writes `demo-498.ts` and `demo-506.ts` into `dir`. */
export function buildDemo(root, dir) {
  const fixture = `${root}/tests/fixtures/mpts_3programs.ts`;
  const common = { onid: 8193, networkName: 'Demo network' };
  const nitEntries = [
    { tsid: 1, onid: 8193 },
    { tsid: 2, onid: 8193, mhz: 506 },
  ];
  build(fixture, `${dir}/demo-498.ts`, {
    ...common,
    tsid: 1,
    nitEntries,
    services: [
      { pnr: 101, name: 'Demo One', provider: 'Demo Provider', type: 1, scrambled: false },
      { pnr: 102, name: 'Demo Two HD', provider: 'Demo Provider', type: 0x19, scrambled: false },
      { pnr: 103, name: 'Demo Radio', provider: 'Demo Provider', type: 2, scrambled: true },
    ],
  });
  build(fixture, `${dir}/demo-506.ts`, {
    ...common,
    tsid: 2,
    nitEntries,
    services: [
      { pnr: 101, name: 'Other One', provider: 'Other Provider', type: 1, scrambled: false },
      { pnr: 102, name: 'Other Two', provider: 'Other Provider', type: 1, scrambled: false },
      { pnr: 103, name: 'Other Radio', provider: 'Other Provider', type: 2, scrambled: false },
    ],
  });
}

// Run directly: `node make-ts.mjs <repo root> <output dir>`.
if (process.argv[1] && process.argv[1].endsWith('make-ts.mjs') && process.argv[2] && process.argv[3]) {
  buildDemo(process.argv[2], process.argv[3]);
}
