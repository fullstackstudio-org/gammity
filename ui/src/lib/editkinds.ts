// What differs between the streams, multiplexes and adapters for the editing of their settings
// on their pages (see editsession.svelte.ts): where they are read and written, which tab shows
// which setting, and the checks that need more than the schema.

import { isSatellite } from './adapters';
import { adapterIdBase } from './devicepick';
import { api } from './api';
import type { AdapterDetail, ConfigView } from './api-types';
import { copyOf, type EditKind } from './editsession.svelte';
import { live } from './live.svelte';
import { networkIssues, serviceIssues, muxTabOf, multiplexRelative, type CfgMux } from './muxcfg';
import { takePrefill, type StreamPrefill } from './prefill';
import { adapterHref, muxHref, streamHref, type AdapterTab } from './router.svelte';
import { adapterRelative, streamRelative } from './schema';
import { streamTabOf, clone } from './streamedit';

type Obj = Record<string, unknown>;

const configRevision = async () => (await api.read<ConfigView>('/config')).revision;

/** The ids of the list `key` of the running config, with `more` (what the live state knows). */
function configIds(key: string, more: string[] = []): string[] {
  const list = (live.configRaw as Record<string, unknown> | null)?.[key];
  const ids = Array.isArray(list) ? list.map((e) => (e as { id?: unknown })?.id).filter((x): x is string => typeof x === 'string') : [];
  return [...new Set([...ids, ...more])];
}

/** Streams and multiplexes share one id namespace (both are served under `/play/{id}`). */
const streamAndMuxIds = () => [
  ...new Set([...live.streams.map((s) => s.id), ...live.muxes.map((m) => m.id), ...configIds('streams'), ...configIds('multiplexes')]),
];

export const streamKind: EditKind = {
  noun: 'stream',
  def: 'Stream',
  base: '/streams',
  codes: { notFound: 'stream_not_found', exists: 'stream_exists' },
  relative: streamRelative,
  tabOf: (path) => streamTabOf(path),
  hrefOf: (id) => streamHref(id),
  rename: true,
  takenIds: streamAndMuxIds,
  idBase: () => 'stream',
  read: async (id) => {
    const r = await api.read<Obj>(`/streams/${encodeURIComponent(id)}`);
    return { data: r.data, revision: r.revision };
  },
  starter: async (from) => {
    if (from) {
      const r = await api.read<Obj>(`/streams/${encodeURIComponent(from)}`);
      return { data: copyOf(r.data, from), revision: r.revision };
    }
    // A button elsewhere can hand over what to start from: sources (openNewStream) or, as the
    // adapter page does, a whole stream.
    const start = takePrefill<Obj & Partial<StreamPrefill>>('stream');
    let data: Obj = { id: '', inputs: [], outputs: [] };
    if (start && Array.isArray(start.sources)) {
      data = { id: start.id ?? '', ...(start.name ? { name: start.name } : {}), inputs: start.sources, outputs: [] };
    } else if (start) {
      data = start;
    }
    return { data, revision: await configRevision() };
  },
};

/** The multiplexes other than the one being edited, for the checks across a network. */
const othersOf = (id: string | null): CfgMux[] => Object.values(live.muxConfig).filter((m) => m.id !== id);

export const muxKind: EditKind = {
  noun: 'multiplex',
  def: 'Multiplex',
  base: '/multiplexes',
  codes: { notFound: 'multiplex_not_found', exists: 'multiplex_exists' },
  relative: multiplexRelative,
  tabOf: (path) => muxTabOf(path),
  hrefOf: (id) => muxHref(id),
  rename: true,
  takenIds: streamAndMuxIds,
  idBase: () => 'multiplex',
  read: async (id) => {
    const r = await api.read<Obj>(`/multiplexes/${encodeURIComponent(id)}`);
    return { data: r.data, revision: r.revision };
  },
  starter: async (from) => {
    if (from) {
      const r = await api.read<Obj>(`/multiplexes/${encodeURIComponent(from)}`);
      const data = copyOf(r.data, from);
      // A copy must not clash with the original: a transport stream is identified by its
      // TSID and ONID, and a channel number is used once per network.
      delete data.tsid;
      data.services = ((data.services as Obj[] | undefined) ?? []).map((s) => {
        const { lcn: _lcn, ...rest } = s;
        return rest;
      });
      return { data, revision: r.revision };
    }
    return { data: { id: '', bitrate_kbps: 38000, services: [], outputs: [] }, revision: await configRevision() };
  },
  extraIssues: (mine, id) => [
    ...networkIssues(mine as Partial<CfgMux>),
    ...serviceIssues({ ...(mine as Partial<CfgMux>), id: id ?? undefined }, othersOf(id)),
  ],
  earlyIssues: (mine, id) => serviceIssues({ ...(mine as Partial<CfgMux>), id: id ?? undefined }, othersOf(id)),
};

const ADAPTER_TAB_OF: Record<string, AdapterTab> = {
  tune: 'overview',
  lnb: 'overview',
  diseqc: 'overview',
  lock_timeout_s: 'filters',
  relock_grace_s: 'filters',
  pid_filter: 'filters',
  max_filters: 'filters',
  dvr_buffer_kb: 'filters',
  no_data_restart_s: 'filters',
  descramble: 'ci',
  ci: 'ci',
  satip: 'overview',
};

/** Starting tunings, so a new adapter shows the settings of its delivery system at once. */
const START: Record<string, Obj> = {
  dvbs2: { system: 'dvbs2', frequency_mhz: 11778, polarization: 'v', symbol_rate: 27500 },
  dvbt2: { system: 'dvbt2', frequency_mhz: 498, bandwidth_mhz: 8 },
  dvbc: { system: 'dvbc', frequency_mhz: 346, symbol_rate: 6875 },
};

export const adapterKind: EditKind = {
  noun: 'adapter',
  def: 'Adapter',
  base: '/adapters',
  codes: { notFound: 'adapter_not_found', exists: 'adapter_exists' },
  relative: adapterRelative,
  // An external CI adapter has no tuner: everything it needs sits on Overview.
  tabOf: (path, draft) => (draft?.type === 'ci' ? 'overview' : (ADAPTER_TAB_OF[path.split(/[.[]/)[0]] ?? 'overview')),
  hrefOf: (id) => adapterHref(id),
  rename: true,
  takenIds: () => configIds('adapters', live.adapters.map((a) => a.id)),
  // A tuner is named after what it receives: `dvbc-346`, `dvbt2-498`, `dvbs2-11778v`. The id
  // follows the delivery system and frequency in the form until it is typed by hand.
  idBase: (draft) => ((draft.tune as { system?: string } | undefined)?.system ?? 'adapter'),
  autoId: (draft) => adapterIdBase(draft),
  read: async (id) => {
    const r = await api.read<AdapterDetail>(`/adapters/${encodeURIComponent(id)}`);
    return { data: r.data.config as Obj, revision: r.revision };
  },
  starter: async () => {
    const hint = takePrefill<{ adapter?: number; frontend?: number; device_path?: string; device_index?: number; system?: string[]; tune?: Obj }>('adapter');
    const systems = (hint?.system ?? []).map((s) => (s.startsWith('dvbc') ? 'dvbc' : s));
    const first = ['dvbs2', 'dvbt2', 'dvbc'].find((s) => systems.includes(s)) ?? 'dvbt2';
    const data: Obj = { id: '', tune: hint?.tune ? clone(hint.tune) : clone(START[first]) };
    if (hint) {
      if (hint.adapter !== undefined) data.adapter = hint.adapter;
      if (hint.frontend) data.frontend = hint.frontend;
      if (hint.device_path) data.device_path = hint.device_path;
      if (hint.device_path && hint.device_index !== undefined) data.device_index = hint.device_index;
    }
    return { data, revision: await configRevision() };
  },
  /** LNB and DiSEqC only exist for satellite systems; an external CI adapter has no tuner. */
  finalize: (out, draft) => {
    const tune = (draft?.tune ?? {}) as { system?: string };
    if (!isSatellite(tune.system)) {
      delete out.lnb;
      delete out.diseqc;
    }
    if (draft?.type === 'ci') {
      delete out.tune;
      delete out.lnb;
      delete out.diseqc;
      delete out.descramble;
    }
    return out;
  },
};
