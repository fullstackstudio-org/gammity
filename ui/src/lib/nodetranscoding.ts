// The transcoding policy of a cluster node (`transcoding` of a neighbor, AD-N13): lighter settings
// of shared profiles for that node only. The node page edits it; the model here reads and writes
// the entry and says what a node runs right now (its GPUs and the ladders it holds). Pure, so it
// is unit tested (`test/nodetranscoding.test.ts`).
import type { GpuReport, JobReport } from './api-types';
import type { HwKind, OnFull } from './config-types';

type Obj = Record<string, unknown>;

const isObj = (v: unknown): v is Obj => typeof v === 'object' && v !== null && !Array.isArray(v);

/** The video fields the node page edits per rendition: the ones that make a ladder lighter. */
export const RENDITION_FIELDS = ['bitrate_kbps', 'width', 'height'] as const;
export type RenditionField = (typeof RENDITION_FIELDS)[number];

/** One profile the node changes, as the page shows it. */
export interface ProfileChange {
  /** Profile id. */
  id: string;
  /** Hardware pipeline on this node (`null`: the profile's). */
  hw: HwKind | null;
  /** What happens when the GPUs are full (`null`: the profile's). */
  on_full: OnFull | null;
  /** Per rendition id, the fields the node sets (other fields of an override are kept as written). */
  renditions: Record<string, Partial<Record<RenditionField, number>>>;
  /** How many other settings the written entry has that the page does not show (kept on save). */
  other: number;
}

/** The choices for the hardware pipeline, in the order the page lists them. */
export const HW_CHOICES: { value: HwKind; label: string }[] = [
  { value: 'none', label: 'Software (CPU)' },
  { value: 'auto', label: 'Any GPU, else the CPU' },
  { value: 'nvenc', label: 'NVIDIA (NVENC)' },
  { value: 'qsv', label: 'Intel (Quick Sync)' },
  { value: 'vaapi', label: 'VA-API' },
  { value: 'amf', label: 'AMD (AMF)' },
];

/** The choices for a full GPU. */
export const ON_FULL_CHOICES: { value: OnFull; label: string }[] = [
  { value: 'cpu', label: 'Encode the rest on the CPU' },
  { value: 'split', label: 'Use a second GPU' },
  { value: 'fail', label: 'Wait for room' },
];

function profilesOf(entry: Obj): Obj[] {
  const t = entry.transcoding;
  if (!isObj(t) || !Array.isArray(t.profiles)) return [];
  return t.profiles.filter(isObj);
}

/** The profiles a node entry changes, in the order they are written. */
export function changesOf(entry: Obj): ProfileChange[] {
  return profilesOf(entry).map((p) => {
    const renditions: ProfileChange['renditions'] = {};
    let other = 0;
    for (const o of Array.isArray(p.rendition_overrides) ? p.rendition_overrides.filter(isObj) : []) {
      if (typeof o.id !== 'string') continue;
      const fields: Partial<Record<RenditionField, number>> = {};
      if (isObj(o.video)) {
        for (const [k, v] of Object.entries(o.video)) {
          if ((RENDITION_FIELDS as readonly string[]).includes(k) && typeof v === 'number') fields[k as RenditionField] = v;
          else other += 1;
        }
      } else if (o.video !== undefined) other += 1;
      if (isObj(o.audio)) other += Object.keys(o.audio).length;
      renditions[o.id] = fields;
    }
    return {
      id: typeof p.id === 'string' ? p.id : '',
      hw: typeof p.hw === 'string' ? (p.hw as HwKind) : null,
      on_full: typeof p.on_full === 'string' ? (p.on_full as OnFull) : null,
      renditions,
      other,
    };
  });
}

/** `entry` with its profile list replaced by `profiles` (the key goes when the list is empty). */
function withProfiles(entry: Obj, profiles: Obj[]): Obj {
  const next = { ...entry };
  const t = isObj(entry.transcoding) ? { ...entry.transcoding } : {};
  if (profiles.length > 0) next.transcoding = { ...t, profiles };
  else {
    delete t.profiles;
    if (Object.keys(t).length > 0) next.transcoding = t;
    else delete next.transcoding;
  }
  return next;
}

/** `entry` with a change of profile `id` added (nothing changed yet). */
export function addChange(entry: Obj, id: string): Obj {
  const list = profilesOf(entry);
  if (list.some((p) => p.id === id)) return entry;
  return withProfiles(entry, [...list, { id }]);
}

/** `entry` without the change of profile `id`. */
export function removeChange(entry: Obj, id: string): Obj {
  return withProfiles(
    entry,
    profilesOf(entry).filter((p) => p.id !== id),
  );
}

function mapProfile(entry: Obj, id: string, f: (p: Obj) => Obj): Obj {
  return withProfiles(
    entry,
    profilesOf(entry).map((p) => (p.id === id ? f({ ...p }) : p)),
  );
}

/** `entry` with `hw` (or `on_full`) of the change of profile `id` set; `null` follows the profile again. */
export function withSetting(entry: Obj, id: string, key: 'hw' | 'on_full', value: string | null): Obj {
  return mapProfile(entry, id, (p) => {
    if (value === null || value === '') delete p[key];
    else p[key] = value;
    return p;
  });
}

/** `entry` with one video field of rendition `rendition` of the change of profile `id` set; `null`
 * follows the profile again. Other fields of the override are kept; an override left empty goes. */
export function withRendition(entry: Obj, id: string, rendition: string, field: RenditionField, value: number | null): Obj {
  return mapProfile(entry, id, (p) => {
    const list = Array.isArray(p.rendition_overrides) ? p.rendition_overrides.filter(isObj).map((o) => ({ ...o })) : [];
    let o = list.find((x) => x.id === rendition);
    if (!o) {
      if (value === null) return p;
      o = { id: rendition };
      list.push(o);
    }
    const video = isObj(o.video) ? { ...o.video } : {};
    if (value === null) delete video[field];
    else video[field] = value;
    if (Object.keys(video).length > 0) o.video = video;
    else delete o.video;
    const kept = list.filter((x) => Object.keys(x).some((k) => k !== 'id'));
    if (kept.length > 0) p.rendition_overrides = kept;
    else delete p.rendition_overrides;
    return p;
  });
}

/** A number typed into a field: a positive whole number, or `null` for an empty field (or nonsense). */
export function parsePositive(text: string): number | null {
  const t = text.trim();
  if (t === '') return null;
  const n = Number(t);
  return Number.isInteger(n) && n > 0 ? n : null;
}

/** One line of the summary of a change, for people ("Software, 720p at 2,500 kbit/s"). */
export function changeWords(c: ProfileChange): string {
  const parts: string[] = [];
  if (c.hw) parts.push(HW_CHOICES.find((h) => h.value === c.hw)?.label ?? c.hw);
  if (c.on_full) {
    const label = ON_FULL_CHOICES.find((h) => h.value === c.on_full)?.label ?? c.on_full;
    parts.push(parts.length > 0 ? label[0].toLowerCase() + label.slice(1) : label);
  }
  const changed = Object.entries(c.renditions).filter(([, f]) => Object.keys(f).length > 0);
  if (changed.length > 0) parts.push(`${changed.length} ${changed.length === 1 ? 'rendition' : 'renditions'} lighter`);
  if (c.other > 0) parts.push(`${c.other} more ${c.other === 1 ? 'setting' : 'settings'}`);
  return parts.length > 0 ? parts.join(', ') : 'Nothing changed yet';
}

/** A ladder that runs on the node, as its report says. */
export interface LadderLine {
  /** The transcoder (`transcode:<id>` without the prefix; an inline stream's is `<stream>~transcode`). */
  id: string;
  /** Running, starting or why not. */
  state: string;
  /** Where it holds its sessions: GPUs with their decode and encode sessions, or the CPU. */
  where: string;
  /** A GPU it wants is degraded. */
  degraded: boolean;
}

/** The transcode jobs a node reports, with where they run. */
export function ladderLines(jobs: JobReport[] | undefined): LadderLine[] {
  return (jobs ?? [])
    .filter((j) => typeof j.id === 'string' && j.id.startsWith('transcode:'))
    .map((j) => {
      const gpus = (j.gpu ?? []).map((g) => {
        const s = [`${g.encode_sessions ?? 0} encode`];
        if ((g.decode_sessions ?? 0) > 0) s.unshift(`${g.decode_sessions} decode`);
        return `${g.device ?? 'GPU'}: ${s.join(', ')}`;
      });
      const cores = j.cpu_cores != null ? Math.round(j.cpu_cores * 10) / 10 : null;
      const cpu = cores != null ? `${cores} CPU ${cores === 1 ? 'core' : 'cores'}` : null;
      const where = gpus.length > 0 ? [...gpus, ...(cpu ? [cpu] : [])].join('; ') : (cpu ?? '–');
      const state = j.state === 'failed' && j.reason ? `Failed: ${j.reason}` : j.state ? j.state[0].toUpperCase() + j.state.slice(1) : '–';
      return {
        id: (j.id as string).slice('transcode:'.length).replace(/~transcode$/, ''),
        state,
        where,
        degraded: j.gpu_degraded === true,
      };
    })
    .sort((a, b) => a.id.localeCompare(b.id));
}

/** Sessions in use of all GPUs of a node, for the line above the table ("3 of 32 sessions"). */
export function sessionsWord(gpus: GpuReport[] | undefined): string | null {
  const list = gpus ?? [];
  if (list.length === 0) return null;
  const used = list.reduce((n, g) => n + (g.sessions ?? 0), 0);
  const max = list.every((g) => g.max_sessions != null) ? list.reduce((n, g) => n + (g.max_sessions ?? 0), 0) : null;
  return max != null ? `${used} of ${max} sessions in use` : `${used} ${used === 1 ? 'session' : 'sessions'} in use`;
}
