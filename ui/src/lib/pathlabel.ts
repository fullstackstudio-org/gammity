// A config path such as `streams[6].epg.source` in words for people: "Stream NPO 1 (id 3731) →
// EPG → Source". Used by the review dialog to name the settings a problem is about.

import { labelOf } from './schema';
import { streamTabOf } from './streamedit';
import { streamTabs } from './router.svelte';

type Obj = Record<string, unknown>;

const NOUN: Record<string, string> = {
  streams: 'Stream',
  multiplexes: 'Multiplex',
  adapters: 'Adapter',
  users: 'User',
  softcam: 'Softcam',
  cas: 'CA system',
};

/** The words for one key: `xmltv_id` -> `XMLTV id`, `outputs[0]` -> `Output 1`. */
function words(key: string, index?: number): string {
  const singular = key.endsWith('ies') ? `${key.slice(0, -3)}y` : key.replace(/s$/, '');
  if (index !== undefined) return `${labelOf(singular)} ${index + 1}`;
  return key === 'epg' ? 'EPG' : labelOf(key);
}

/** `a.b[2].c` -> [{key:'a'}, {key:'b', index:2}, {key:'c'}]. */
function parts(path: string): { key: string; index?: number }[] {
  const out: { key: string; index?: number }[] = [];
  for (const raw of path.split('.')) {
    const m = raw.match(/^([^[]*)((?:\[\d+\])*)$/);
    if (!m) {
      out.push({ key: raw });
      continue;
    }
    const indexes = [...m[2].matchAll(/\[(\d+)\]/g)].map((x) => Number(x[1]));
    if (m[1] !== '') out.push({ key: m[1], index: indexes[0] });
    else if (indexes.length > 0) out.push({ key: '', index: indexes[0] });
    for (const extra of indexes.slice(1)) out.push({ key: '', index: extra });
  }
  return out;
}

/**
 * The path in words. `config` is the config the paths refer to (the running one) and names the
 * entity: "Stream NPO 1 (id 3731)". The tab of a stream is named too.
 */
export function describePath(path: string, config: unknown): string {
  if (path === '') return 'Configuration';
  const segs = parts(path);
  const out: string[] = [];
  let i = 0;
  const root = (config ?? {}) as Obj;
  const head = segs[0];
  if (head && NOUN[head.key] && head.index !== undefined && Array.isArray(root[head.key])) {
    const entity = (root[head.key] as Obj[])[head.index];
    const id = (entity?.id ?? entity?.name) as string | undefined;
    const name = entity?.name as string | undefined;
    const noun = NOUN[head.key];
    out.push(id === undefined ? `${noun} ${head.index + 1}` : name && name !== id ? `${noun} ${name} (id ${id})` : `${noun} ${id}`);
    i = 1;
    if (head.key === 'streams' && segs[1]) {
      const tab = streamTabOf(path.replace(/^streams\[\d+\]\./, ''));
      const label = streamTabs.find((t) => t.key === tab)?.label ?? 'Overview';
      out.push(label);
      // The tab already says "EPG", "Inputs", "Outputs".
      const tabWord = label.toLowerCase();
      if (segs[1].key === 'epg' || (segs[1].index === undefined && segs[1].key === tabWord)) i = 2;
    }
  } else if (head?.key === 'epg' && segs[1]?.key === 'sources' && segs[1].index !== undefined) {
    const list = ((root.epg as Obj | undefined)?.sources ?? []) as Obj[];
    const src = list[segs[1].index];
    out.push('EPG', src?.id ? `Source ${String(src.id)}` : `Source ${segs[1].index + 1}`);
    i = 2;
  }
  for (; i < segs.length; i += 1) {
    const s = segs[i];
    if (s.key === '' && s.index !== undefined) out.push(`Entry ${s.index + 1}`);
    else if (s.index !== undefined) out.push(words(s.key, s.index));
    else out.push(words(s.key));
  }
  return out.join(' → ');
}
