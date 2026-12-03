// Pure helpers of the scan wizard: what kind of service a scan result is, the filters of the
// results table, the output templates and the checks that run before streams are created.

import type { ScanServiceInfo } from './api-types';
import type { CfgStream } from './streamcfg';
import { targetOf } from './streamcfg';

export { filterServices, kindOf, type ServiceFilter, type ServiceKind } from './scankind.ts';

/** What the new streams get as outputs. `portStep` raises the UDP port per stream. */
export interface Templates {
  prefix: string;
  hls: boolean;
  httpTs: boolean;
  udp: boolean;
  udpAddress: string;
  udpPort: number;
  portStep: number;
}

export function defaultTemplates(): Templates {
  return { prefix: '', hls: false, httpTs: true, udp: false, udpAddress: '', udpPort: 5000, portStep: 1 };
}

/** The output templates of the API (`outputs` of `POST /adapters/{id}/scan/streams`). */
export function outputsOf(t: Templates): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  if (t.httpTs) out.push({ type: 'http_ts', id: 'http' });
  if (t.hls) out.push({ type: 'hls', id: 'hls' });
  if (t.udp) out.push({ type: 'udp', id: 'udp', address: t.udpAddress.trim(), port: t.udpPort });
  return out;
}

/** Why the templates cannot be used yet; empty when they can. */
export function templateProblems(t: Templates): string[] {
  const out: string[] = [];
  if (t.prefix !== '' && !/^[A-Za-z0-9][A-Za-z0-9_-]*$/.test(t.prefix)) {
    out.push('The id prefix may hold letters, digits, dashes and underscores, and starts with a letter or digit.');
  }
  if (t.udp) {
    if (t.udpAddress.trim() === '') out.push('Enter the UDP address the streams are sent to.');
    if (!Number.isInteger(t.udpPort) || t.udpPort < 1 || t.udpPort > 65535) out.push('The UDP port is a number from 1 to 65535.');
    if (!Number.isInteger(t.portStep) || t.portStep < 0 || t.portStep > 1000) out.push('The port step is a whole number from 0 to 1000.');
  }
  return out;
}

export interface PreviewStream {
  id: string;
  name?: string;
  inputs?: { id: string; type: string; adapter?: string; pnr?: number }[];
  outputs?: { id: string; type: string; [key: string]: unknown }[];
}

export interface Clash {
  /** `error` blocks creating; `note` only informs. */
  level: 'error' | 'note';
  text: string;
}

/**
 * Checks the previewed streams against the running config and against each other, before anything is
 * written: stream ids that are taken (the server then adds a number), UDP destinations and HTTP paths
 * that another stream already uses.
 */
export function clashesOf(preview: PreviewStream[], existing: Record<string, CfgStream>, wanted: Map<number, string>): Clash[] {
  const out: Clash[] = [];
  const udp = new Map<string, string>();
  const paths = new Map<string, string>();
  for (const cfg of Object.values(existing)) {
    for (const o of cfg.outputs ?? []) {
      if (o.type === 'udp' && typeof o.address === 'string' && typeof o.port === 'number') udp.set(`${o.address}:${o.port}`, cfg.id);
      if (o.type === 'http_ts' && typeof o.path === 'string') paths.set(o.path, cfg.id);
    }
  }
  const seenUdp = new Set<string>();
  for (const s of preview) {
    const pnr = s.inputs?.find((i) => typeof i.pnr === 'number')?.pnr;
    const base = pnr !== undefined ? wanted.get(pnr) : undefined;
    if (base !== undefined && base !== s.id && /^-\d+$/.test(s.id.slice(base.length)) && s.id.startsWith(base)) {
      out.push({ level: 'note', text: `The stream id ${base} is already taken, so this stream becomes ${s.id}.` });
    }
    for (const o of s.outputs ?? []) {
      if (o.type === 'udp') {
        const key = `${String(o.address)}:${String(o.port)}`;
        const owner = udp.get(key);
        if (owner) out.push({ level: 'error', text: `${s.id}: ${key} is already sent by stream ${owner}. Pick another address or port.` });
        else if (seenUdp.has(key)) out.push({ level: 'error', text: `${s.id}: ${key} is used twice in this list. Raise the port step.` });
        seenUdp.add(key);
      }
      if (o.type === 'http_ts' && typeof o.path === 'string' && paths.has(o.path)) {
        out.push({ level: 'error', text: `${s.id}: the path ${o.path} belongs to stream ${paths.get(o.path)}.` });
      }
    }
  }
  return out;
}

/** The outputs of a stream in a few words, for the review table. */
export function outputsSummary(s: PreviewStream): string[] {
  return (s.outputs ?? []).map((o) => {
    const t = targetOf(o);
    return t === '' ? o.type : `${o.type} ${t}`;
  });
}

/**
 * The adapter (other than `self`) that is tuned to the transponder described by `summary`
 * ("11778 V 27500", "474 MHz"), or null when no adapter is: the transponder is then free to tune.
 */
export function adapterAt(summary: string, adapters: { id: string; tune: string; enabled: boolean }[], self: string): string | null {
  return adapters.find((a) => a.id !== self && a.enabled && a.tune === summary)?.id ?? null;
}
