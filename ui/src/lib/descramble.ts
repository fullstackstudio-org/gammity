// What the descrambling of an input follows when it sets none of its own: the adapter of a `dvb`
// input, else the global default. This mirrors `effective_descramble` in gammity-config (the
// server decides; the running state shows its answer as `source` on the input) so the form can
// say, before saving, what "Follow ..." means.
//
// No imports: the Playwright tests load this file too.

type Obj = Record<string, unknown>;

/** The input types the global default descrambling applies to (`takes_global_descramble` in gammity-config). */
export const GLOBAL_TYPES = ['udp', 'http', 'hls', 'srt', 'rist', 'rtsp', 'file', 'dvb'];

const obj = (v: unknown): Obj | undefined => (v && typeof v === 'object' && !Array.isArray(v) ? (v as Obj) : undefined);

/** `softcam oscam1`, `BISS`, `CI module`, `none`: a descrambling in a few words. */
export function describeDescramble(d: unknown): string {
  const o = obj(d);
  switch (o?.type) {
    case 'cam': {
      const cams = Array.isArray(o.cams) ? o.cams.map(String) : [];
      return cams.length > 0 ? `softcam ${cams.join(', ')}` : 'softcam';
    }
    case 'biss':
      return 'BISS';
    case 'biss_e':
      return 'BISS mode E';
    case 'ci':
      return 'CI module';
    case 'none':
      return 'no descrambling';
    default:
      return 'none';
  }
}

/**
 * The text of the "follow" choice of the `descramble` of an input (`input`: its `type` and
 * `adapter`) or, without `input`, of an adapter: where the descrambling comes from when unset.
 */
export function followLabel(config: unknown, input?: { type?: unknown; adapter?: unknown }): string {
  const cfg = obj(config) ?? {};
  const global = obj(cfg.descramble);
  if (input?.type === 'dvb' && typeof input.adapter === 'string') {
    const adapters = Array.isArray(cfg.adapters) ? (cfg.adapters as Obj[]) : [];
    const adapter = adapters.find((a) => a?.id === input.adapter);
    if (adapter?.descramble) return `Follow adapter ${input.adapter} (${describeDescramble(adapter.descramble)})`;
    if (adapter?.type === 'ci') return `Follow adapter ${input.adapter} (CI module)`;
  }
  // The global default reaches the inputs that read a raw source; a `stream` input reads a stream
  // that is descrambled already. `ci` is only for dvb inputs: the global default skips it elsewhere.
  const takes = input === undefined || GLOBAL_TYPES.includes(String(input.type));
  if (global && takes && !(global.type === 'ci' && input?.type !== 'dvb' && input !== undefined)) {
    return `Follow global setting (${describeDescramble(global)})`;
  }
  return 'Follow global setting (not set)';
}
