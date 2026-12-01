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
  /** POST endpoint under /api/v1. */
  path: string;
  /** The entries of the saved config this endpoint tests. */
  entries: (config: Obj) => Obj[];
}

const list = (value: unknown): Obj[] => (Array.isArray(value) ? (value as Obj[]).filter((v) => v && typeof v === 'object') : []);
const at = (config: Obj, ...path: string[]): unknown => path.reduce<unknown>((cur, k) => (cur && typeof cur === 'object' ? (cur as Obj)[k] : undefined), config);

export const SECTION_TESTS: Partial<Record<SectionKey, TestSpec[]>> = {
  dvb: [{ kind: 'softcam', label: 'Softcam', path: '/softcams/test', entries: (c) => list(c.softcam) }],
  epg: [{ kind: 'source', label: 'EPG source', path: '/epg/sources/test', entries: (c) => list(at(c, 'epg', 'sources')) }],
  access: [{ kind: 'backend', label: 'Access backend', path: '/auth/backends/test', entries: (c) => list(at(c, 'auth', 'backends')) }],
  alerts: [{ kind: 'exporter', label: 'Exporter', path: '/monitoring/test', entries: (c) => list(at(c, 'monitoring', 'exporters')) }],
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

const SKIP = new Set(['ok', 'passed', 'success', 'message', 'summary', 'error']);

function label(key: string): string {
  const text = key.replace(/_ms$/, '').replace(/_/g, ' ');
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/** Turns an answer of a test endpoint into what TestResult shows; unknown fields become numbers. */
export function outcomeOf(name: string, reply: unknown): TestOutcome {
  const r = (reply && typeof reply === 'object' ? reply : {}) as Obj;
  const ok = r.ok === true || r.passed === true || r.success === true || r.status === 'ok';
  const message = typeof r.message === 'string' ? r.message : typeof r.summary === 'string' ? r.summary : '';
  const numbers = Object.entries(r)
    .filter(([k, v]) => !SKIP.has(k) && (typeof v === 'number' || typeof v === 'string' || typeof v === 'boolean'))
    .map(([k, v]) => ({ label: label(k), value: `${v}${typeof v === 'number' && k.endsWith('_ms') ? ' ms' : ''}` }));
  return {
    ok,
    title: `${name}: ${ok ? 'test passed' : 'test failed'}${message ? `. ${message}` : ''}`,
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
        out.push(outcomeOf(name, await api.post<unknown>(spec.path, { id, [spec.kind]: entry })));
      } catch (e) {
        if (e instanceof ApiFailure && e.status === 404) known.set(spec.path, false);
        out.push({ ok: false, title: `${name}: test failed. ${errorText(e)}` });
      }
    }
  }
  return out;
}
