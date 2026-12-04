// "Save & test" for the settings that connect outward (softcams, EPG sources, access backends,
// exporters, link peers). Each section lists the test endpoints that apply to its entries. An
// endpoint that the server does not have (it answers 404) is detected once per page view; the
// form then shows a plain "Save" as its primary button.

import { ApiFailure, api, errorText } from './api';
import type { TestOutcome } from './components/TestResult.svelte';
import type { SectionKey } from './settings';
import { target } from './target.svelte';

type Obj = Record<string, unknown>;

export interface TestSpec {
  /** Key of the entry in the request body: `{ softcam: {...}, id }`. */
  kind: string;
  /** Singular label for the result line ("Softcam"). */
  label: string;
  /** POST endpoint under /api/v1 (for an endpoint with the id in its path: a placeholder id, used to probe the route). */
  path: string;
  /** The entries of the saved config this endpoint tests. */
  entries: (config: Obj) => Obj[];
  /** The endpoint of one entry, when it differs from `path` (`/drm/providers/{id}/test`). */
  at?: (entry: Obj) => string;
  /** The body of the request for one entry; the default is `{ id, [kind]: entry }`. */
  body?: (entry: Obj) => unknown;
  /** Turns the answer into the result line; the default reads the common answer of the test endpoints. */
  reply?: (name: string, reply: unknown) => TestOutcome;
}

const list = (value: unknown): Obj[] => (Array.isArray(value) ? (value as Obj[]).filter((v) => v && typeof v === 'object') : []);
const at = (config: Obj, ...path: string[]): unknown => path.reduce<unknown>((cur, k) => (cur && typeof cur === 'object' ? (cur as Obj)[k] : undefined), config);

export const SECTION_TESTS: Partial<Record<SectionKey, TestSpec[]>> = {
  dvb: [{ kind: 'softcam', label: 'Softcam', path: '/softcams/test', entries: (c) => list(c.softcam) }],
  epg: [{ kind: 'source', label: 'EPG source', path: '/epg/sources/test', entries: (c) => list(at(c, 'epg', 'sources')) }],
  access: [{ kind: 'backend', label: 'Access backend', path: '/auth/backends/test', entries: (c) => list(at(c, 'auth', 'backends')) }],
  alerts: [{ kind: 'exporter', label: 'Exporter', path: '/monitoring/test', entries: (c) => list(at(c, 'monitoring', 'exporters')) }],
  hooks: [{ kind: 'endpoint', label: 'Hook', path: '/hooks/test', entries: (c) => list(at(c, 'hooks', 'endpoints')).filter((e) => e.enabled !== false) }],
  drm: [
    {
      kind: 'provider',
      label: 'Key provider',
      path: '/drm/providers/-/test',
      entries: (c) => list(at(c, 'drm', 'providers')),
      at: (e) => `/drm/providers/${encodeURIComponent(String(e.id))}/test`,
      body: () => undefined,
      reply: drmOutcome,
    },
  ],
  link: [
    { kind: 'peer', label: 'Link peer', path: '/link/peers/test', entries: (c) => list(at(c, 'link', 'peers')) },
    { kind: 'upstream', label: 'Link upstream', path: '/link/upstreams/test', entries: (c) => list(at(c, 'link', 'upstreams')) },
  ],
};

const known = new Map<string, boolean>();

/** Whether the server has this test endpoint: an OPTIONS request answers 404 for a missing route. */
export async function supports(path: string): Promise<boolean> {
  const cached = known.get(path);
  if (cached !== undefined) return cached;
  let ok = false;
  try {
    const init = target.init();
    const response = await fetch(target.url(`/api/v1${path}`), { method: 'OPTIONS', headers: init.headers, credentials: init.credentials });
    ok = response.status !== 404;
  } catch {
    ok = false;
  }
  known.set(path, ok);
  return ok;
}

/** The specs of a section whose endpoints this server has. */
export async function availableTests(section: SectionKey): Promise<TestSpec[]> {
  const specs = SECTION_TESTS[section] ?? [];
  const flags = await Promise.all(specs.map((s) => supports(s.path)));
  return specs.filter((_, i) => flags[i]);
}

interface TestDetail {
  label: string;
  value: string;
}

/**
 * Turns the answer of a test endpoint into what TestResult shows. Every endpoint answers
 * `{ ok, summary, details: [{ label, value }], latency_ms }` (docs/api.md, "Tests and probes").
 * A failed test is `ok: false`, not an HTTP error.
 */
export function outcomeOf(name: string, reply: unknown): TestOutcome {
  const r = (reply && typeof reply === 'object' ? reply : {}) as Obj;
  const ok = r.ok === true;
  const summary = typeof r.summary === 'string' ? r.summary : '';
  const details = Array.isArray(r.details) ? (r.details as TestDetail[]).filter((d) => d && typeof d.label === 'string') : [];
  const numbers = details.map((d) => ({ label: d.label, value: String(d.value) }));
  if (typeof r.latency_ms === 'number') numbers.push({ label: 'Latency', value: `${r.latency_ms} ms` });
  return {
    ok,
    title: `${name}: ${ok ? 'test passed' : 'test failed'}${summary ? `. ${summary}` : ''}`,
    numbers,
    raw: JSON.stringify(reply, null, 2),
  };
}

/** The answer of `POST /drm/providers/{id}/test` (docs/drm.md): a key request, never the key itself. */
export function drmOutcome(name: string, reply: unknown): TestOutcome {
  const r = (reply && typeof reply === 'object' ? reply : {}) as Obj;
  const ok = r.ok === true;
  const systems = Array.isArray(r.systems) ? (r.systems as string[]) : [];
  const numbers = [{ label: 'Systems back', value: systems.length > 0 ? systems.join(', ') : 'none' }];
  if (typeof r.key_id === 'string' && r.key_id !== '') numbers.push({ label: 'Key id', value: r.key_id });
  if (typeof r.duration_ms === 'number') numbers.push({ label: 'Took', value: `${r.duration_ms} ms` });
  return {
    ok,
    title: `${name}: ${ok ? 'test passed' : 'test failed'}${typeof r.message === 'string' && r.message !== '' ? `. ${r.message}` : ''}`,
    numbers,
    raw: JSON.stringify(reply, null, 2),
  };
}

/** Runs the tests of the given specs against the entries of the saved config, one after the other. */
export async function runTests(specs: TestSpec[], config: Obj): Promise<TestOutcome[]> {
  const out: TestOutcome[] = [];
  for (const spec of specs) {
    for (const entry of spec.entries(config)) {
      const id = typeof entry.id === 'string' ? entry.id : typeof entry.name === 'string' ? entry.name : spec.label;
      const name = `${spec.label} ${id}`;
      try {
        const path = spec.at ? spec.at(entry) : spec.path;
        const body = spec.body ? spec.body(entry) : { id, [spec.kind]: entry };
        const reply = await api.post<unknown>(path, body);
        out.push(spec.reply ? spec.reply(name, reply) : outcomeOf(name, reply));
      } catch (e) {
        if (e instanceof ApiFailure && e.status === 404 && !spec.at) known.set(spec.path, false);
        out.push({ ok: false, title: `${name}: test failed. ${errorText(e)}` });
      }
    }
  }
  return out;
}
