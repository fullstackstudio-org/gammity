// Transcode profiles applied to their users, for the dashboard (the same rules as
// crates/gammity-config/src/profile.rs, see docs/transcoding-profiles.md): a stream's `transcode`
// or a transcoder names a profile with `profile`; every setting it sets itself overrides the
// profile's, every other setting follows the profile. The renditions of the profile are changed
// one by one through `rendition_overrides` (matched by rendition id); own `renditions` replace
// the profile's ladder as a whole.

type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

const isObj = (v: unknown): v is Obj => typeof v === 'object' && v !== null && !Array.isArray(v);

/** Keys of a transcoder or `transcode` section that are no transcode settings: never inherited. */
export const NOT_SETTINGS = ['id', 'enabled', 'source', 'profile', 'placement', 'rendition_overrides', 'record', 'fallback', 'description'];

/** Settings that are one setting as a pair: the user's wins as a pair. */
const PAIRS: [string, string][] = [['gop_s', 'gop_frames']];
const AUDIO_PAIRS: [string, string][] = [
  ['channels', 'layout'],
  ['volume', 'volume_db'],
];
/** Video settings that belong to one encoder: dropped when an override changes the codec. */
const ENCODER_BOUND = ['profile', 'level', 'preset', 'encoder_options', 'extra_args'];

const unset = (v: unknown) => v === undefined || v === null || (Array.isArray(v) && v.length === 0);

/** The profile `id` of the config (or of a list of profiles). */
export function findProfile(profiles: Obj[] | undefined, id: unknown): Obj | undefined {
  return typeof id === 'string' ? (profiles ?? []).find((p) => p.id === id) : undefined;
}

/** Field-wise overlay of two audio setups (`over` wins; the pairs replace as a pair). */
export function mergeAudio(base: Obj | undefined, over: Obj | undefined): Obj | undefined {
  if (!isObj(base) || !isObj(over)) return isObj(over) ? { ...over } : isObj(base) ? { ...base } : undefined;
  const out: Obj = { ...base };
  for (const [a, b] of AUDIO_PAIRS) {
    if (!unset(over[a]) || !unset(over[b])) {
      delete out[a];
      delete out[b];
    }
  }
  for (const [k, v] of Object.entries(over)) {
    if (unset(v)) continue;
    if (k === 'encoder_options' && isObj(v)) out[k] = { ...(isObj(base[k]) ? base[k] : {}), ...v };
    else if (k === 'loudness' && isObj(v)) out[k] = { ...(isObj(base[k]) ? base[k] : {}), ...v };
    else out[k] = v;
  }
  if (!unset(over.codec) && over.codec !== (base.codec ?? 'aac') && unset(over.extra_args)) delete out.extra_args;
  return out;
}

/** JSON merge patch (RFC 7396): `null` removes, objects merge, the rest replaces. */
function mergePatch(base: Obj, patch: Obj): Obj {
  const out: Obj = { ...base };
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) delete out[k];
    else if (isObj(v)) out[k] = mergePatch(isObj(out[k]) ? out[k] : {}, v);
    else out[k] = v;
  }
  return out;
}

/** The video of a profile rendition with an override's `video` applied. */
export function mergeVideo(base: unknown, over: unknown): unknown {
  if (over === undefined) return base;
  if (over === 'copy') return 'copy';
  if (!isObj(over)) return base;
  let merged: Obj = isObj(base) ? { ...base } : {};
  if (!unset(over.codec) && merged.codec !== undefined && merged.codec !== over.codec) {
    for (const k of ENCODER_BOUND) delete merged[k];
  }
  merged = mergePatch(merged, over);
  return merged;
}

/** One profile rendition with its override applied. */
export function mergeRendition(base: Obj, over: Obj | undefined): Obj {
  if (!over) return base;
  const out: Obj = { ...base, video: mergeVideo(base.video, over.video) };
  const audio = base.audio === undefined && over.audio === undefined ? undefined : mergeAudio(base.audio, over.audio);
  if (audio === undefined) delete out.audio;
  else out.audio = audio;
  return out;
}

/** The override of rendition `rid` of `entry`, if any. */
export function overrideOf(entry: Obj | null | undefined, rid: string): Obj | undefined {
  const list = entry?.rendition_overrides;
  return Array.isArray(list) ? (list as Obj[]).find((o) => o?.id === rid) : undefined;
}

/** The ladder in force: own renditions, else the profile's with the overrides merged in. */
export function effectiveRenditions(entry: Obj | null | undefined, profile: Obj | undefined): Obj[] {
  if (!entry) return [];
  if (Array.isArray(entry.renditions) && entry.renditions.length > 0) return entry.renditions as Obj[];
  const ladder = Array.isArray(profile?.renditions) ? (profile.renditions as Obj[]) : [];
  return ladder.map((r) => mergeRendition(r, overrideOf(entry, String(r.id))));
}

/** The effective settings of `entry` with `profile` (built-in defaults are not filled in). */
export function effectiveSettings(entry: Obj, profile: Obj | undefined): Obj {
  const out: Obj = {};
  if (profile) for (const [k, v] of Object.entries(profile)) if (!NOT_SETTINGS.includes(k) && !unset(v)) out[k] = v;
  for (const [a, b] of PAIRS) {
    if (!unset(entry[a]) || !unset(entry[b])) {
      delete out[a];
      delete out[b];
    }
  }
  for (const [k, v] of Object.entries(entry)) {
    if (NOT_SETTINGS.includes(k) || unset(v) || k === 'audio' || k === 'renditions') continue;
    out[k] = v;
  }
  const audio = mergeAudio(profile?.audio, entry.audio);
  if (audio) out.audio = audio;
  else delete out.audio;
  out.renditions = effectiveRenditions(entry, profile);
  return out;
}

/**
 * The settings `entry` sets itself while it uses a profile, as paths (`gop_s`, `audio.bitrate_kbps`,
 * `renditions[720p].video.bitrate_kbps`): its overrides. Empty without a profile. The same list
 * as `overrides` of `GET /streams/{id}/transcode/effective`.
 */
export function overridePaths(entry: Obj | null | undefined): string[] {
  if (!entry || typeof entry.profile !== 'string' || entry.profile === '') return [];
  const out: string[] = [];
  for (const [k, v] of Object.entries(entry)) {
    if (NOT_SETTINGS.includes(k) || unset(v)) continue;
    if (k === 'audio' && isObj(v)) out.push(...Object.keys(v).filter((f) => !unset(v[f])).map((f) => `audio.${f}`));
    else out.push(k);
  }
  for (const o of (entry.rendition_overrides as Obj[] | undefined) ?? []) {
    if (!isObj(o)) continue;
    if (o.video === 'copy') out.push(`renditions[${o.id}].video`);
    else if (isObj(o.video)) out.push(...Object.keys(o.video).map((k) => `renditions[${o.id}].video.${k}`));
    if (isObj(o.audio)) out.push(...Object.keys(o.audio).filter((f) => !unset(o.audio[f])).map((f) => `renditions[${o.id}].audio.${f}`));
  }
  return out;
}

/** Whether the top-level setting `key` of `entry` overrides the profile. */
export function isOverridden(entry: Obj | null | undefined, key: string): boolean {
  return !!entry && typeof entry.profile === 'string' && !NOT_SETTINGS.includes(key) && !unset(entry[key]);
}

/** Removes the override `key`: the setting follows the profile again. */
export function resetSetting(entry: Obj, key: string) {
  delete entry[key];
}

/** The value of a field of an override (`part` is `video` or `audio`). */
export function overrideValue(entry: Obj | null | undefined, rid: string, part: 'video' | 'audio', field: string): unknown {
  const o = overrideOf(entry, rid)?.[part];
  return isObj(o) ? o[field] : undefined;
}

/**
 * Sets one field of the override of rendition `rid` (`undefined` resets it). Empty overrides
 * are removed again, so a reset of the last field leaves nothing behind.
 */
export function setOverride(entry: Obj, rid: string, part: 'video' | 'audio', field: string, value: unknown) {
  const list: Obj[] = Array.isArray(entry.rendition_overrides) ? [...entry.rendition_overrides] : [];
  let i = list.findIndex((o) => o?.id === rid);
  if (i < 0) {
    if (value === undefined) return;
    list.push({ id: rid });
    i = list.length - 1;
  }
  const o: Obj = { ...list[i] };
  const fields: Obj = isObj(o[part]) ? { ...o[part] } : {};
  if (value === undefined) delete fields[field];
  else fields[field] = value;
  if (Object.keys(fields).length > 0) o[part] = fields;
  else delete o[part];
  if (o.video === undefined && o.audio === undefined) list.splice(i, 1);
  else list[i] = o;
  if (list.length > 0) entry.rendition_overrides = list;
  else delete entry.rendition_overrides;
}

/** Drops every override of rendition `rid`. */
export function resetRendition(entry: Obj, rid: string) {
  const list = ((entry.rendition_overrides as Obj[] | undefined) ?? []).filter((o) => o?.id !== rid);
  if (list.length > 0) entry.rendition_overrides = list;
  else delete entry.rendition_overrides;
}

/** A value in a few words for "From profile: …" (`4000` kbit/s, `on`, `1280`). */
export function valueWords(v: unknown, unit?: string): string {
  if (v === undefined || v === null) return '';
  if (typeof v === 'boolean') return v ? 'on' : 'off';
  if (typeof v === 'number') {
    if (unit === 'kbps') return v >= 1000 ? `${Number((v / 1000).toFixed(2))} Mbit/s` : `${v} kbit/s`;
    if (unit === 's') return `${v} s`;
    return String(v);
  }
  if (typeof v === 'string') return v;
  if (Array.isArray(v)) return `${v.length} ${v.length === 1 ? 'item' : 'items'}`;
  return 'set';
}

/**
 * Turns a section that is about to follow `profile` into one that inherits: settings the
 * section only holds because they were filled in with their default (`defaults` from the schema)
 * and that the profile sets as well are removed, so the profile's values apply.
 */
export function adoptProfile(entry: Obj, profile: Obj | undefined, defaults: Record<string, unknown>) {
  if (!profile) return;
  for (const [k, v] of Object.entries(defaults)) {
    if (NOT_SETTINGS.includes(k) || unset(profile[k])) continue;
    if (entry[k] !== undefined && JSON.stringify(entry[k]) === JSON.stringify(v)) delete entry[k];
  }
}

/** A new profile from the transcode settings of `entry` (its stream-only keys left out). */
export function profileFrom(entry: Obj, id: string, description?: string): Obj {
  const out: Obj = { id };
  if (description) out.description = description;
  for (const [k, v] of Object.entries(entry)) {
    if (NOT_SETTINGS.includes(k) || unset(v)) continue;
    out[k] = JSON.parse(JSON.stringify(v));
  }
  return out;
}

/** What uses the profile `id`: streams (their `transcode`), transcoders and capture inputs. */
export interface ProfileUser {
  kind: 'stream' | 'transcoder' | 'capture';
  id: string;
  input?: string;
  overrides: number;
}

export function profileUsers(config: Obj | null | undefined, id: string): ProfileUser[] {
  const out: ProfileUser[] = [];
  for (const s of (config?.streams as Obj[] | undefined) ?? []) {
    if (isObj(s.transcode) && s.transcode.profile === id) out.push({ kind: 'stream', id: String(s.id), overrides: overridePaths(s.transcode).length });
    for (const i of (s.inputs as Obj[] | undefined) ?? []) {
      if (i?.type === 'capture' && i.profile === id) out.push({ kind: 'capture', id: String(s.id), input: String(i.id), overrides: 0 });
    }
  }
  for (const t of (config?.transcoders as Obj[] | undefined) ?? []) {
    if (t?.profile === id) out.push({ kind: 'transcoder', id: String(t.id), overrides: overridePaths(t).length });
  }
  return out;
}

/** A user in words: `stream tv`, `transcoder t1`, `stream cam (input usb)`. */
export function userWords(u: ProfileUser): string {
  if (u.kind === 'transcoder') return `transcoder ${u.id}`;
  return u.input ? `stream ${u.id} (input ${u.input})` : `stream ${u.id}`;
}

/** "Uses profile hd · 2 overrides". */
export function usesLine(profile: string, overrides: number): string {
  return `Uses profile ${profile} · ${overrides === 0 ? 'no overrides' : overrides === 1 ? '1 override' : `${overrides} overrides`}`;
}
