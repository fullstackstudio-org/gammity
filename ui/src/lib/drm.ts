// DRM in the dashboard (docs/drm.md): what a key provider can give, the checks of the `drm` block
// of an output that the form shows while the person types, and the words for the state of a
// provider and of an output that stopped because it has no key (fail closed).
//
// No imports: the unit test (`npm run test:unit`) loads this file with Node.

export type DrmSystem = 'clearkey' | 'widevine' | 'playready' | 'fairplay';
export type DrmScheme = 'cenc' | 'cbcs';

export const SYSTEM_LABEL: Record<DrmSystem, string> = {
  clearkey: 'ClearKey',
  widevine: 'Widevine',
  playready: 'PlayReady',
  fairplay: 'FairPlay',
};

export const SCHEME_LABEL: Record<DrmScheme, string> = {
  cenc: 'cenc (AES-CTR)',
  cbcs: 'cbcs (AES-CBC, pattern 1:9)',
};

type Obj = Record<string, unknown>;
const str = (v: unknown): string => (typeof v === 'string' ? v : '');

/** A provider of `drm.providers[]` in the words the output form needs. */
export interface ProviderLite {
  id: string;
  type: 'static' | 'cpix' | 'widevine' | 'playready';
  /** `cpix` only. */
  preset?: string;
  /** `static` only: the systems that have `pssh` data. */
  pssh: ('widevine' | 'playready')[];
  /** `static` only: how many keys. */
  keys: number;
}

/** The key providers of a config as the dashboard shows it. */
export function providersOf(config: unknown): ProviderLite[] {
  const list = ((config as Obj | undefined)?.drm as Obj | undefined)?.providers;
  if (!Array.isArray(list)) return [];
  const out: ProviderLite[] = [];
  for (const raw of list) {
    if (!raw || typeof raw !== 'object') continue;
    const p = raw as Obj;
    const id = str(p.id);
    const type = str(p.type);
    if (id === '' || !['static', 'cpix', 'widevine', 'playready'].includes(type)) continue;
    const pssh = (p.pssh && typeof p.pssh === 'object' ? (p.pssh as Obj) : {}) as Obj;
    out.push({
      id,
      type: type as ProviderLite['type'],
      preset: type === 'cpix' ? str(p.preset) || 'speke' : undefined,
      pssh: (['widevine', 'playready'] as const).filter((s) => str(pssh[s]) !== ''),
      keys: Array.isArray(p.keys) ? p.keys.length : 0,
    });
  }
  return out;
}

/** What the type of a provider is called. */
export function typeWord(p: Pick<ProviderLite, 'type' | 'preset'>): string {
  switch (p.type) {
    case 'static':
      return 'Static keys';
    case 'cpix':
      return p.preset === 'buydrm' ? 'Key server (BuyDRM)' : p.preset === 'cpix' ? 'Key server (CPIX)' : 'Key server (SPEKE v2)';
    case 'widevine':
      return 'Widevine key API';
    default:
      return 'PlayReady key seed';
  }
}

/** The systems an output may signal with this provider (FairPlay still needs `cbcs`). */
export function supportedSystems(p: ProviderLite | undefined): DrmSystem[] {
  if (!p) return [];
  switch (p.type) {
    case 'static':
      return ['clearkey', ...p.pssh];
    case 'cpix':
      return ['widevine', 'playready', 'fairplay'];
    case 'widevine':
      return ['widevine'];
    default:
      return ['playready'];
  }
}

/** The systems a new `drm` block starts with. */
export function defaultSystems(p: ProviderLite | undefined): DrmSystem[] {
  if (!p) return ['clearkey'];
  switch (p.type) {
    case 'static':
      return ['clearkey'];
    case 'cpix':
      return ['widevine', 'playready'];
    case 'widevine':
      return ['widevine'];
    default:
      return ['playready'];
  }
}

/** The systems that stay when the provider changes: the ones the new provider gives, else its defaults. */
export function systemsAfterProviderChange(systems: DrmSystem[] | undefined, p: ProviderLite | undefined): DrmSystem[] {
  const allowed = new Set(supportedSystems(p));
  const kept = (systems ?? []).filter((s) => allowed.has(s));
  return kept.length > 0 ? kept : defaultSystems(p);
}

export type DrmField = 'provider' | 'scheme' | 'systems' | 'rotate_s' | 'block';

export interface DrmIssue {
  field: DrmField;
  message: string;
  /** A note the config accepts (the server only warns). */
  warn?: boolean;
}

export interface DrmContext {
  /** `hls` or `dash`. */
  kind: 'hls' | 'dash';
  /** `container` of an HLS output (`ts` is the default). */
  container?: string;
  /** The output also has the AES-128 `encryption` of HLS. */
  hasEncryption?: boolean;
}

/**
 * The problems of the `drm` block of one output that can be seen without the server: the same
 * rules as the validation of docs/drm.md ("Validation"), so the form says it before saving. The
 * server stays the judge; its messages appear at the same fields when saving.
 */
export function drmIssues(drm: Obj | null | undefined, providers: ProviderLite[], ctx: DrmContext): DrmIssue[] {
  if (!drm) return [];
  const out: DrmIssue[] = [];
  if (ctx.kind === 'hls' && (ctx.container ?? 'ts') !== 'fmp4') {
    out.push({ field: 'block', message: 'DRM needs fMP4 segments: set the container of this HLS output to fmp4.' });
  }
  if (ctx.kind === 'hls' && ctx.hasEncryption) {
    out.push({ field: 'block', message: 'DRM and the AES-128 encryption of HLS cannot be combined: remove one of them.' });
  }
  const id = str(drm.provider);
  const provider = providers.find((p) => p.id === id);
  if (id === '') {
    out.push({ field: 'provider', message: providers.length === 0 ? 'There is no key provider yet. Add one under Settings, DRM.' : 'Pick a key provider.' });
  } else if (!provider) {
    out.push({ field: 'provider', message: `No key provider "${id}". Add it under Settings, DRM.` });
  }
  const scheme = (str(drm.scheme) || 'cenc') as DrmScheme;
  const systems = Array.isArray(drm.systems) ? (drm.systems as string[]) : ['clearkey'];
  if (systems.length === 0) out.push({ field: 'systems', message: 'Pick at least one DRM system.' });
  const seen = new Set<string>();
  for (const s of systems) {
    if (seen.has(s)) out.push({ field: 'systems', message: `${SYSTEM_LABEL[s as DrmSystem] ?? s} is listed twice.` });
    seen.add(s);
  }
  if (provider) {
    const allowed = supportedSystems(provider);
    for (const s of systems as DrmSystem[]) {
      if (s === 'clearkey' && provider.type !== 'static') {
        out.push({ field: 'systems', message: 'ClearKey works with a static provider only: a key server must not hand its keys to players in the clear.' });
      } else if (s === 'fairplay' && provider.type !== 'cpix') {
        out.push({ field: 'systems', message: 'FairPlay needs a key server provider (CPIX or SPEKE).' });
      } else if (s === 'fairplay' && scheme !== 'cbcs') {
        out.push({ field: 'systems', message: 'FairPlay needs the cbcs scheme.' });
      } else if (!allowed.includes(s)) {
        const word = SYSTEM_LABEL[s] ?? s;
        out.push({
          field: 'systems',
          message:
            provider.type === 'static'
              ? `The static provider "${provider.id}" has no ${word} pssh data. Add it to the provider.`
              : `The ${typeWord(provider).toLowerCase()} "${provider.id}" cannot give ${word}.`,
        });
      }
    }
    const rotate = typeof drm.rotate_s === 'number' ? drm.rotate_s : 0;
    if (rotate > 0 && provider.type === 'static' && provider.keys <= 1) {
      out.push({ field: 'rotate_s', warn: true, message: 'A static provider with one key cannot rotate: give it more keys, or set rotation to 0.' });
    }
  }
  if (typeof drm.rotate_s === 'number' && drm.rotate_s < 0) out.push({ field: 'rotate_s', message: 'Rotation cannot be negative.' });
  return out;
}

/** The state of a provider in words, and which mark to draw. */
export function providerState(state: string): { word: string; mark: 'onair' | 'starting' | 'error' | 'off' } {
  switch (state) {
    case 'ok':
      return { word: 'Answering', mark: 'onair' };
    case 'error':
      return { word: 'Failing', mark: 'error' };
    case 'invalid':
      return { word: 'Cannot be set up', mark: 'error' };
    case 'idle':
      return { word: 'Not asked yet', mark: 'off' };
    default:
      return { word: state, mark: 'off' };
  }
}

/** How long ago a Unix time in milliseconds was, "12 s ago", "3 min ago", or "never". */
export function ago(ms: number | null | undefined, now: number = Date.now()): string {
  if (ms === null || ms === undefined) return 'never';
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 5) return 'just now';
  if (s < 90) return `${s} s ago`;
  const m = Math.round(s / 60);
  if (m < 90) return `${m} min ago`;
  const h = Math.round(m / 60);
  return h < 48 ? `${h} h ago` : `${Math.round(h / 24)} days ago`;
}

/** The headline of an output that stopped because it has no key. */
export const FAIL_CLOSED = 'No DRM key (fail closed)';

/**
 * Whether a failed output stopped because its key provider gave no key (docs/drm.md, "Fail
 * closed"): the reason the server gives names the provider or the key period.
 */
export function failedClosed(output: { state: string; reason?: string | null } | undefined): boolean {
  if (!output || output.state !== 'failed' || !output.reason) return false;
  return /DRM key provider|key period|key from the key server/i.test(output.reason);
}
