<script lang="ts">
  // One setting of the config, drawn from its schema node: the control, its label, a hint from the
  // schema description and the problems found at its path. Objects, lists and tagged unions
  // (inputs, outputs) draw their children with this same component.
  import { getContext, type Snippet } from 'svelte';
  import Field from './Field.svelte';
  import SecretInput from './SecretInput.svelte';
  import SearchableSelect, { type Choice } from './SearchableSelect.svelte';
  import SecretList from './SecretList.svelte';
  import SoftcamList from './SoftcamList.svelte';
  import EpgSourceField from './EpgSourceField.svelte';
  import GammityStreamField from './GammityStreamField.svelte';
  import CaptureDeviceField from './CaptureDeviceField.svelte';
  import DrmOutputField from './DrmOutputField.svelte';
  import SrtPortField from './SrtPortField.svelte';
  import SrtBondingField from './SrtBondingField.svelte';
  import { bondingOf } from '../srtbonding';
  import { onSharedPort } from '../srtshared';
  import FallbackField from './FallbackField.svelte';
  import { refOptions, refSpec } from './refs';
  import { live } from '../live.svelte';
  import { settingsHref } from '../router.svelte';
  import { api } from '../api';
  import { hooks } from '../hooks.svelte';
  import { rememberMade } from './madesecrets';
  import SubtitlesInput from './SubtitlesInput.svelte';
  import SubtitleInsertList from './SubtitleInsertList.svelte';
  import TagList from './TagList.svelte';
  import PidBuilder from './PidBuilder.svelte';
  import Icon from '../components/Icon.svelte';
  import Toggle from '../components/Toggle.svelte';
  import { FORM, type FormContext } from './context.svelte';
  import { MORE_ORDER, OFFERED, PRIMARY, SINGULAR, bothListed, newItem, refusedTypes, retag, typeLabel } from './layout';
  import { hintOf, labelOf, type Node } from '../schema';
  import { plain as wordsOf } from '../plainhint';
  import { defaultHint, prefillDefaults } from '../defaults';
  import { IdFollower, numberedId, slugId, uniqueId } from '../ids';
  import { followLabel } from '../descramble';
  import { FORM_SECTION } from './section';
  import { ROLE_HELP, docLinkOf, enumWord, fieldHelp, fieldLabel, helpOf, humanise, itemNoun, listWords, placeholderOf, splitHelp, unitOf } from './labels';

  let {
    node,
    value = $bindable(),
    path,
    label,
    required = false,
    bare = false,
    flat = false,
    inline = false,
    skip = [],
    locked = false,
    offer,
    entry,
    headless = false,
    exclude = [],
    follow,
    captionless = false,
    catalogue,
    capture,
    parent,
    help,
    inherit,
    placeholder: placeholderProp,
    suggest,
  }: {
    /** Live suggestions for a list of strings or PIDs (the languages and PIDs in the input), shown on focus. */
    suggest?: Choice[];
    /** Help text of this setting in the page's own words (instead of the schema description). */
    help?: string;
    node: Node;
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    value: any;
    path: string;
    label?: string;
    required?: boolean;
    /** Objects and unions: draw the fields without a frame or a legend. */
    /** With `bare`: every setting in one grid, without a "More options" disclosure of its own. */
    flat?: boolean;
    bare?: boolean;
    /** Objects in a list row: fields side by side in one line. */
    inline?: boolean;
    /** Keys not to draw (the caller draws them itself). */
    skip?: string[];
    /** The value cannot be changed (the id of an existing stream). */
    locked?: boolean;
    /** Lists of tagged unions: the types that may be added, instead of the default menu. */
    offer?: string[];
    /**
     * Lists of objects and tagged unions: drawn at the top of every entry, under its header. The
     * pages put the live state of an input or output here, next to the settings of that entry.
     */
    entry?: Snippet<[Record<string, unknown>, number]>;
    /** Lists of entries: no title and hint (the page already has a heading); problems still show. */
    headless?: boolean;
    /** Types of a tagged union that validation refuses at this place: not offered. */
    exclude?: string[];
    /** A `descramble` that may be left unset: what unset means ("Follow adapter a1 (softcam c1)"). */
    follow?: string;
    /** The section heading above already names this setting: keep the label for screen readers only. */
    captionless?: boolean;
    /** The `stream` of a `gammity` input: the upstreams (ids) whose catalogue offers the streams to pick from. */
    catalogue?: string[];
    /** The `video_device` or `audio_device` of a `capture` input: the devices of this server to pick from. */
    capture?: 'video' | 'audio';
    /** The `drm` of an output: the output it belongs to (its type and container decide what DRM may do). */
    parent?: Record<string, unknown>;
    /**
     * The value an empty setting inherits, in words ("10 s", "on"): for a per-stream override of
     * a server-wide setting. Shown where the default is ("Inherited: 10 s") and in the empty option
     * of a select ("Inherit (currently: on)").
     */
    inherit?: string;
    /** The placeholder of a text or number field (default: the schema default or example). */
    placeholder?: string;
  } = $props();

  const ctx = getContext<FormContext>(FORM);
  const uid = $props.id();
  /** Drawn inside a FormSection: help always shown, unit suffix, plain option words (form/section.ts). */
  const sectioned = getContext<boolean | undefined>(FORM_SECTION) === true;

  // Lets the review dialog take the person to this setting ("Go to field").
  $effect(() => {
    const at = path;
    ctx.ids.set(at, uid);
    return () => {
      if (ctx.ids.get(at) === uid) ctx.ids.delete(at);
    };
  });

  const shape = $derived(ctx.model.shape(node));
  const def = $derived(shape.node.default);
  const messages = $derived(ctx.at(path));
  const invalid = $derived(messages.length > 0);
  const hint = $derived(help ?? fieldHelp(path) ?? (sectioned ? wordsOf(helpOf(shape.node.description)) : hintOf(shape.node.description)));
  /** A page of the documentation on gammity.com about this setting, linked after its help line. */
  const docHref = $derived(path ? docLinkOf(path) : undefined);
  const keyName = $derived(path.replace(/\[\d+\]/g, '').split('.').pop() ?? '');
  const numeric = $derived(shape.kind === 'integer' || shape.kind === 'number');
  /** The unit of a number in a form section, shown as a suffix in the field ("s", "ms", "%"). */
  const unit = $derived(numeric ? unitOf(keyName) : undefined);
  /** An option of an enum in words (form/labels.ts), or its stored value. */
  const optionText = (v: string) => enumWord(path, v) ?? humanise(v);
  /** The words of a type tag of a tagged union ("HLS", "Softcam (newcamd)"), never the raw tag. */
  const tagWord = (ref: string | undefined, tag: string) => typeLabel(ref, tag) ?? enumWord('', tag) ?? humanise(tag);
  const isEmptyValue = $derived(value === undefined || value === null || value === '');
  /** "Default: 7 days" while the setting is empty or holds something else than its default (task 18.7). */
  const dflt = $derived.by(() => {
    if (inherit && isEmptyValue) return `Inherited: ${inherit}`;
    const d = defaultHint(shape, keyName, value);
    if (d && shape.kind === 'enum' && typeof def === 'string') return `Default: ${optionText(def)}`;
    return d;
  });
  // A label of the schema key names its unit in brackets ("Return after (s)"); in a form section
  // the unit is the suffix of the field instead.
  const text = $derived(label ?? fieldLabel(path) ?? (unit ? labelOf(keyName).replace(/ \([^)]*\)$/, '') : labelOf(keyName)));
  const describedby = $derived(invalid || hint ? `${uid}-m` : undefined);
  const off = $derived(ctx.readonly || locked);
  const plain = $derived(ctx.plain);

  const join = (key: string) => (path === '' ? key : `${path}.${key}`);

  /** The upload of an HLS or DASH output has no hook to ask yet (and none is set): "Settings, Hooks" is where one is made. */
  const noOutputHooks = $derived(
    shape.ref === 'HttpPush' && value?.resolve == null && refOptions('output-resolve-hooks', ctx.draftConfig?.() ?? live.configRaw).length === 0,
  );

  /**
   * A binding of a setting to a round 3 hook (`backup.select`, `processing.scte35.decide`, the balancer's
   * `redirect`, an exporter's `enrich`) that is not set while no hook of that kind exists: the switch gives way
   * to a pointer to where hooks are made.
   */
  const noHookYet = $derived.by(() => {
    if (shape.kind !== 'object' || !shape.nullable || (value !== undefined && value !== null) || !shape.node.properties?.hook) return false;
    const spec = refSpec(`${path}.hook`, false);
    return !!spec && ['select-hooks', 'scte35-hooks', 'redirect-hooks', 'enrich-hooks'].includes(spec.list) && refOptions(spec.list, ctx.draftConfig?.() ?? live.configRaw).length === 0;
  });

  // Objects and the variants of unions: which keys, in which order.
  const body = $derived.by(() => {
    let props: Record<string, Node> | undefined;
    let req: string[] = [];
    let layout = shape.ref ?? '';
    if (shape.kind === 'object') {
      props = shape.node.properties;
      req = shape.node.required ?? [];
    } else if (shape.kind === 'union') {
      const tag = value?.[shape.tagKey ?? 'type'];
      const v = shape.variants?.find((x) => x.tag === tag)?.node;
      props = v?.properties;
      req = v?.required ?? [];
      layout = `${shape.ref}:${tag}`;
    } else return null;
    if (!props) return null;
    const hidden = new Set([...(shape.kind === 'union' ? [shape.tagKey ?? 'type', 'enabled'] : []), ...skip]);
    // Known clients and players: "Any of these / All of these" only means something with both lists.
    if ((layout === 'KnownClient' || layout === 'KnownPlayer') && !bothListed(value, layout)) hidden.add('combine');
    // InfluxDB: a 2.x server takes an organisation, a bucket and a token; a 1.x server a database and optionally a user name and password. Only the fields of the chosen version show.
    if (layout === 'Exporter:influxdb') for (const k of value?.api === 'v1' ? ['org', 'bucket', 'token'] : ['database', 'username', 'password']) hidden.add(k);
    // Hook endpoints: a script is offered only while the server runs scripts (or the endpoint already has one);
    // an endpoint that runs a script has no address, no signing secret and no headers.
    if (layout.startsWith('HookEndpoint:')) {
      hooks.ensure();
      if (value?.exec) for (const k of ['url', 'secret', 'headers']) hidden.add(k);
      else if (!hooks.scriptsOn) hidden.add('exec');
    }
    // A hook can give the address of an SRT or RTMP input only when it connects out (caller mode).
    if ((layout === 'Input:srt' || layout === 'Input:rtmp') && value?.mode !== 'caller') hidden.add('resolve');
    // The upload of an HLS or DASH output: without an `output_resolve` hook the setting gives way to a pointer.
    if (layout === 'HttpPush' && noOutputHooks) hidden.add('resolve');
    const all = Object.keys(props).filter((k) => !hidden.has(k));
    const first = (PRIMARY[layout] ?? []).filter((k) => all.includes(k));
    const main = PRIMARY[layout] ? first : all;
    const order = MORE_ORDER[layout];
    const more = all.filter((k) => !main.includes(k));
    if (order) more.sort((a, b) => (order.indexOf(a) + 1 || 99) - (order.indexOf(b) + 1 || 99));
    return { props, req, main, more, layout };
  });

  // Keep an object ready to bind into: absent non-nullable objects start empty.
  $effect.pre(() => {
    if (shape.kind === 'object' && !shape.nullable && (value === undefined || value === null)) value = {};
  });

  /** What sits in the grid, what is a switch and what is a nested group: they never share a row. */
  const kindOfKey = (key: string) => (body ? ctx.model.shape(body.props[key]) : undefined);
  const isSwitch = (key: string) => {
    const k = kindOfKey(key);
    return k?.kind === 'boolean' && !k.nullable;
  };
  const isNested = (key: string) => ['object', 'union', 'array', 'map'].includes(kindOfKey(key)?.kind ?? '');
  /** An object with its own `enabled` switch among its first fields: that switch comes first and gates the rest. */
  const gated = $derived(!inline && shape.kind === 'object' && !!body && (flat ? [...body.main, ...body.more] : body.main).includes('enabled') && isSwitch('enabled'));
  const gateOn = $derived(!gated || (value?.enabled ?? (body ? kindOfKey('enabled')?.node.default : undefined) ?? false) === true);

  /** The help line: its first sentence, the rest behind "More" (a section never shows more than about two lines). */
  let helpOpen = $state(false);
  const helpParts = $derived(sectioned && hint ? splitHelp(hint) : { first: hint ?? '', rest: '' });
  const helpShown = $derived(helpOpen && helpParts.rest ? `${helpParts.first.endsWith('\u2026') ? helpParts.first.slice(0, -1) : helpParts.first} ${helpParts.rest}` : helpParts.first);

  const moreOpen = $derived.by(() => {
    if (!body) return false;
    return body.more.some((k) => ctx.under(join(k)) > 0 || (value && value[k] !== undefined && value[k] !== null));
  });

  const itemShape = $derived(shape.item ? ctx.model.shape(shape.item) : null);
  /** An enum of two or three options with a default: a segmented control when the words are short, else option rows. */
  const fewOptions = $derived(sectioned && shape.kind === 'enum' && def !== undefined && (shape.options?.length ?? 0) >= 2 && (shape.options?.length ?? 0) <= 3);
  const optionChars = $derived((shape.options ?? []).reduce((n, o) => n + optionText(o.value).length, 0));
  const segEnum = $derived(fewOptions && optionChars <= 28);
  const rowEnum = $derived(fewOptions && !segEnum);
  /** The line under an option of a list of choices: what a listener role serves, else the schema's own sentence when it reads as words. */
  function enumLine(o: { value: string; description?: string }): string {
    if (/(^|\.)listeners(\[\d+\])?\.roles$/.test(path)) return ROLE_HELP[o.value] ?? '';
    const d = o.description ? wordsOf(helpOf(o.description)) : '';
    return d.length >= 12 && d.length <= 110 && !/[`{}=?&]|\/api\//.test(d) ? d : '';
  }
  /** The sentence under an option row: only when it says more than the option itself. */
  function optHelp(o: { value: string; description?: string }): string {
    const d = o.description ? wordsOf(o.description) : '';
    return d.length >= 30 && !d.toLowerCase().includes(optionText(o.value).toLowerCase()) ? d : '';
  }

  /**
   * The types of a tagged-union child that validation refuses in this object (the form never
   * offers them). The list is `refusedTypes` in form/layout.ts.
   */
  function excludedAt(key: string): string[] {
    return refusedTypes(path, key, value);
  }
  /** What an unset `descramble` of an input follows. */
  function followAt(key: string): string | undefined {
    return key === 'descramble' && /(^|\.)inputs\[\d+\]$/.test(path) ? followLabel(live.configRaw, value) : undefined;
  }

  // ---- plain (read-only) display ---------------------------------------------------------
  const YES_NO = (v: unknown) => (v ? 'Yes' : 'No');
  const SENTINEL = '***';
  const isSet = (v: unknown) => v !== undefined && v !== null && v !== '' && !(Array.isArray(v) && v.length === 0);
  /** A leaf setting (one value, a list of plain values or a map) shown as text. */
  const plainLeaf = $derived(
    shape.kind === 'boolean' ||
      shape.kind === 'string' ||
      shape.kind === 'integer' ||
      shape.kind === 'number' ||
      shape.kind === 'secret' ||
      shape.kind === 'enum' ||
      shape.kind === 'pid' ||
      shape.kind === 'rtp' ||
      shape.kind === 'unicable_position' ||
      shape.kind === 'hls_variant' ||
      shape.kind === 'map' ||
      (shape.kind === 'array' && !!itemShape && ['secret', 'string', 'pid', 'enum'].includes(itemShape.kind)),
  );
  const plainText = $derived.by((): string | null => {
    const v = value;
    switch (shape.kind) {
      case 'boolean':
        return v === undefined || v === null ? null : YES_NO(v);
      case 'secret':
        return isSet(v) ? 'Stored' : null;
      case 'rtp':
        return v === undefined || v === 'auto' ? null : v === true ? 'Always RTP' : v === false ? 'Never RTP' : String(v);
      case 'hls_variant':
        if (!isSet(v)) return null;
        return typeof v === 'string' ? v : `${Object.keys(v)[0]}: ${Object.values(v)[0]}`;
      case 'map': {
        const entries = Object.entries((v ?? {}) as Record<string, unknown>);
        if (entries.length === 0) return null;
        return entries.map(([k, x]) => `${k}: ${x === SENTINEL ? 'stored' : Array.isArray(x) ? x.join(', ') : String(x)}`).join('\n');
      }
      case 'array': {
        if (!isSet(v)) return null;
        const list = v as unknown[];
        if (itemShape?.kind === 'secret') return `${list.length} stored`;
        return list.join(', ');
      }
      default:
        return isSet(v) ? String(v) : null;
    }
  });

  // The PID selector builder (Processing tab): a button under the field opens it.
  let building = $state(false);
  const ruleAt = $derived(/pid_map(?:\[|\.)(\d+)/.exec(path)?.[1]);
  const buildMode = $derived<'map' | 'filter'>(ruleAt !== undefined ? 'map' : 'filter');
  const parsePid = (v: string): string | number => (/^\d+$/.test(v) ? Number(v) : v);
  function addSelector(sel: string) {
    const v = parsePid(sel);
    if (shape.kind === 'array') {
      const list = (value ?? []) as (string | number)[];
      if (!list.map(String).includes(String(v))) value = [...list, v];
    } else {
      value = v;
      building = false;
    }
  }

  // The suggestion list of a PID selector field.
  const PID_WORDS = ['pmt', 'pcr', 'video', 'audio', 'audio#0', 'subtitle', 'teletext', 'codec:h264', 'codec:hevc', 'codec:aac', 'codec:ac3'];
  const pidChoices = $derived<Choice[]>([
    ...(suggest ?? []),
    ...[...(ctx.pidStream ? [] : PID_WORDS), ...(ctx.lists.pids ?? [])].filter((w) => !(suggest ?? []).some((c) => c.value === w)).map((value) => ({ value })),
  ]);

  /** The list this setting takes its value from (an EPG source, an adapter, a stream, ...). */
  const ref = $derived(
    shape.kind === 'string' || shape.kind === 'integer' || shape.kind === 'number'
      ? refSpec(path, false, shape.kind)
      : shape.kind === 'array' && itemShape?.kind === 'string'
        ? refSpec(path, true)
        : null,
  );
  const refChoices = $derived<Choice[]>(ref ? (ctx.options[ref.list] ?? refOptions(ref.list, ctx.draftConfig?.() ?? live.configRaw)) : []);
  /** A zone that placement or the balancer looks for must be a zone some node has: say so when none is, or when this one is not. */
  const zoneNote = $derived.by((): string | null => {
    if (!ref?.known || off) return null;
    const v = typeof value === 'string' ? value.trim() : '';
    if (refChoices.length === 0) return 'No zones yet: give nodes a zone first.';
    if (v !== '' && !refChoices.some((o) => o.value === v)) return `No node has the zone "${v}", so nothing matches it yet.`;
    return null;
  });
  const noun = (n: string) => `Pick ${/^[aeiou]/i.test(n) ? 'an' : 'a'} ${n}`;
  /** An enum with many options is a searchable select; a short one stays a native select. */
  const enumChoices = $derived<Choice[]>(
    (shape.options ?? []).map((o) => ({
      value: o.value,
      title: optionText(o.value),
      detail: o.value === def ? 'default' : undefined,
    })),
  );

  function pidInput(e: Event) {
    const v = (e.currentTarget as HTMLInputElement).value.trim();
    value = v === '' ? undefined : /^\d+$/.test(v) ? Number(v) : v;
  }

  function numberInput(e: Event) {
    const v = (e.currentTarget as HTMLInputElement).value;
    value = v === '' ? undefined : Number(v);
  }

  function stringInput(e: Event) {
    const v = (e.currentTarget as HTMLInputElement).value;
    value = v === '' && shape.nullable ? undefined : v;
  }

  function enumChange(e: Event) {
    const v = (e.currentTarget as HTMLSelectElement).value;
    value = v === '' ? undefined : v;
  }

  /** The Unicable position: "a", "b" or a number from 1 to 64. */
  function positionChange(e: Event) {
    const v = (e.currentTarget as HTMLSelectElement).value;
    value = v === '' ? undefined : v === 'a' || v === 'b' ? v : Number(v);
  }

  /** `subtitles` of a TS output is `{ insert }`; other keys stay, and an empty object is dropped. */
  function tsSubtitlesChange(insert: unknown[] | undefined) {
    const { insert: _old, ...rest } = value && typeof value === 'object' ? value : ({} as Record<string, unknown>);
    const next = insert ? { ...rest, insert } : rest;
    value = Object.keys(next).length > 0 ? next : undefined;
  }

  const variantKind = $derived(
    value === 'highest' || value === 'lowest' ? value : value && typeof value === 'object' ? Object.keys(value)[0] : 'highest',
  );
  function variantChange(e: Event) {
    const v = (e.currentTarget as HTMLSelectElement).value;
    value = v === 'highest' || v === 'lowest' ? v : { [v]: v === 'index' ? 0 : 1_000_000 };
  }
  function variantNumber(e: Event) {
    const n = Number((e.currentTarget as HTMLInputElement).value);
    value = { [variantKind]: Number.isFinite(n) ? n : 0 };
  }

  // Lists.
  function move(i: number, by: -1 | 1) {
    const list = value as unknown[];
    const j = i + by;
    if (j < 0 || j >= list.length) return;
    [list[i], list[j]] = [list[j], list[i]];
  }
  function removeAt(i: number) {
    value = (value as unknown[]).filter((_, n) => n !== i);
  }
  let adding = $state('');
  const offered = $derived.by(() => {
    if (offer) return offer;
    if (!shape.item) return [];
    const itemInfo = ctx.model.shape(shape.item);
    // Lists of other tagged unions (access backends, exporters) offer every type.
    return OFFERED[itemInfo.ref ?? ''] ?? itemInfo.variants?.map((v) => v.tag) ?? [];
  });
  /** Whether the variant of a list entry has an `enabled` switch of its own. */
  const hasEnabled = (item: Record<string, unknown> | undefined) =>
    itemShape?.variants?.find((v) => v.tag === item?.type)?.node.properties?.enabled !== undefined;
  $effect.pre(() => {
    if (adding === '' && offered.length > 0) adding = offered[0];
  });
  function addItem() {
    const list = [...((value as Record<string, unknown>[] | undefined) ?? [])];
    const taken = list.map((x) => String(x?.id ?? ''));
    if (itemShape?.kind === 'union') {
      const made = newItem(ctx.model, shape.item as Node, adding, taken);
      // A key server starts as BuyDRM, the service most setups use first (its url is the preset's own).
      if (itemShape.ref === 'DrmProvider' && adding === 'cpix') {
        made.preset = 'buydrm';
        made.id = uniqueId('buydrm', taken);
      }
      list.push(made);
      // A new hook endpoint signs its requests from the start: the secret is made for it, in the background.
      if (itemShape.ref === 'HookEndpoint' && itemShape.variants?.find((v) => v.tag === adding)?.node.properties?.secret) void fillSecret(list.length - 1, adding);
    }
    else list.push(newObject(taken, list));
    value = list;
  }

  /** Gives the entry at `index` (a hook endpoint of type `tag`) a generated signing secret, unless somebody typed one first. */
  async function fillSecret(index: number, tag: string) {
    try {
      const reply = await api.post<{ secret: string }>('/secrets/generate', { format: 'token' });
      const entry = (value as Record<string, unknown>[] | undefined)?.[index];
      if (entry && entry.type === tag && !entry.exec && (entry.secret === undefined || entry.secret === '')) {
        rememberMade(reply.secret);
        entry.secret = reply.secret;
      }
    } catch {
      // The field still offers "Generate": nothing is lost.
    }
  }

  /** One entry of the list `key` in a sentence or as the base of its id: "exporter", "CA system". */
  const singularOf = (key: string) => SINGULAR[key] ?? labelOf(key).toLowerCase().replace(/ies$/, 'y').replace(/s$/, '');

  // A new entry of a list of objects with an `id` starts with a numbered id (`newcamd-1`); while
  // it has a `name`, the id follows the slug of the name until the id is edited by hand. The
  // followers are found by the id they last wrote: an id changed by hand is no longer found.
  const followers = new Map<string, IdFollower>();
  function newObject(taken: string[], list: Record<string, unknown>[]): Record<string, unknown> {
    const props = itemShape?.node.properties ?? {};
    // A new entry starts with the defaults of the settings its form shows (task 18.7).
    const fresh = (o: Record<string, unknown>) => prefillDefaults(ctx.model, itemShape?.node, itemShape?.ref ?? '', PRIMARY, o);
    const typeDefault = props.type ? ctx.model.shape(props.type).node.default : undefined;
    const base = typeof typeDefault === 'string' ? typeDefault : slugId(singularOf(keyName));
    if (!props.id) {
      // A list keyed by a required `name` (API tokens, servers, users of a backend) starts with a
      // numbered name (`token-1`) the person can type over; nothing follows it.
      if (props.name && itemShape?.node.required?.includes('name')) {
        return fresh({ name: numberedId(base, list.map((x) => String(x?.name ?? ''))) });
      }
      return fresh({});
    }
    const id = numberedId(base, taken);
    followers.set(id, new IdFollower(id));
    return fresh({ id });
  }
  $effect.pre(() => {
    if (!Array.isArray(value)) return;
    const items = value as Record<string, unknown>[];
    // Read the ids and names first, so the effect depends on them even while nothing follows.
    items.forEach((x) => [x?.id, x?.name]);
    if (followers.size === 0) return;
    for (const item of items) {
      const f = followers.get(String(item?.id));
      if (!f) continue;
      const taken = items.filter((x) => x !== item).map((x) => String(x?.id ?? ''));
      const next = f.next(item.id, item.name, taken);
      if (next !== null) {
        followers.delete(String(item.id));
        item.id = next;
        followers.set(next, f);
      }
    }
    // A follower whose id was edited by hand stops for good.
    const ids = new Set(items.map((x) => String(x?.id)));
    for (const id of [...followers.keys()]) if (!ids.has(id)) followers.delete(id);
  });
  function retype(i: number, tag: string) {
    const list = value as Record<string, unknown>[];
    const taken = list.filter((_, n) => n !== i).map((x) => String(x?.id ?? ''));
    const previous = list[i];
    const next = newItem(ctx.model, shape.item as Node, tag, taken, previous);
    // An id that only named the old type moved to the new type: what follows the name follows on.
    const was = String(previous?.id);
    if (followers.has(was) && next.id !== was) {
      followers.delete(was);
      followers.set(String(next.id), new IdFollower(String(next.id)));
    }
    if (previous?.enabled === false) next.enabled = false;
    list[i] = next;
  }
  /** The list's name inside a sentence: "exporters", but "API tokens" keeps its capitals. */
  const lowered = $derived(text.replace(/^([A-Z])(?=[a-z])/, (c) => c.toLowerCase()));
  const singular = $derived(singularOf(keyName));
  /** The words of a list that has its own: the add button ("Add text, clock or subtitles") and the empty line. */
  const words = $derived(listWords(path));
  /** The noun of the add button: a plain word from form/labels.ts, else the singular of the key. */
  const nounOf = $derived.by(() => {
    const named = itemNoun(path);
    return named ? `${/^[aeiou]/i.test(named) ? 'an' : 'a'} ${named}` : singular;
  });
  /**
   * The keys of an entry of a list of objects that fit one compact row (up to three short
   * settings: text, number, PID, choice), or null when the entry is bigger or has its own header.
   */
  const rowKeys = $derived.by((): string[] | null => {
    if (shape.kind !== 'array' || itemShape?.kind !== 'object' || entry) return null;
    const props = itemShape.node.properties ?? {};
    const keys = Object.keys(props).filter((k) => !skip.includes(k));
    if (keys.length === 0 || keys.length > 3) return null;
    const ok = keys.every((k) => ['string', 'pid', 'integer', 'number', 'enum'].includes(ctx.model.shape(props[k]).kind));
    return ok ? keys : null;
  });
  const rowLabel = (k: string) => fieldLabel(`${path}.${k}`) ?? labelOf(k);
  /** The title of an entry that is not a row: its id or name, "from → to", or its first values. */
  function summaryOf(item: Record<string, unknown> | undefined, i: number): string {
    if (!item) return `${singular} ${i + 1}`;
    const named = item.id ?? item.name ?? item.bind;
    if (named !== undefined && named !== null && named !== '') return String(named);
    const word = (v: unknown) => (typeof v === 'string' || typeof v === 'number' ? String(v) : '');
    if (word(item.from) && word(item.to)) return `${word(item.from)} → ${word(item.to)}`;
    // A transport rule: "zone ams ↔ zone fra: SRT, 300 ms".
    if (Array.isArray(item.a) && Array.isArray(item.b) && item.transport) {
      const side = (l: unknown[]) => l.map((x) => String(x).replace(/^zone:/, 'zone ')).join(', ') || 'any';
      const t = String(item.transport) === 'srt' ? 'SRT' : String(item.transport).toUpperCase();
      return `${side(item.a)} ↔ ${side(item.b)}: ${t}${item.transport === 'srt' && item.latency_ms ? `, ${item.latency_ms} ms` : ''}`;
    }
    const first = Object.values(item).map(word).filter(Boolean).slice(0, 2);
    return first.length > 0 ? first.join(' · ') : `${singular} ${i + 1}`;
  }

  // Maps (request headers, tags): rows of a name and a value of the map's item type.
  const mapItem = $derived(shape.kind === 'map' && shape.item ? ctx.model.shape(shape.item) : null);
  let rows = $state<{ key: string; val: any }[]>([]);
  let rowsReady = false;
  $effect.pre(() => {
    if (shape.kind === 'map' && !rowsReady) {
      rowsReady = true;
      rows = Object.entries((value ?? {}) as Record<string, unknown>).map(([key, val]) => ({ key, val }));
    }
  });
  $effect(() => {
    if (shape.kind !== 'map' || !rowsReady) return;
    const next = Object.fromEntries(rows.filter((r) => r.key !== '').map((r) => [r.key, r.val]));
    if (JSON.stringify(next) !== JSON.stringify(value ?? {})) value = next;
  });
  const emptyOf = () => (mapItem?.kind === 'array' ? [] : '');
</script>

{#snippet docMore()}
  {#if docHref}<a class="doclink" href={docHref} target="_blank" rel="noopener noreferrer">How it works</a>{/if}
{/snippet}

{#snippet message()}
  {#if invalid}
    <p class="err" id="{uid}-m">{messages.join(' ')}</p>
  {:else if hint}
    <p class="hint" id="{uid}-m">{helpShown}
      {#if helpParts.rest}<button type="button" class="hint-more" aria-expanded={helpOpen} onclick={() => (helpOpen = !helpOpen)}>{helpOpen ? 'Less' : 'More'}</button>{/if}
      {@render docMore()}</p>
  {/if}
{/snippet}

{#snippet caption()}
  <div class="cap" class:sr-only={captionless}>
    <label for={uid}>{text}{#if required}<span class="req" title="Required" aria-label="(required)">*</span>{/if}</label>
    {#if !sectioned && (shape.kind === 'integer' || shape.kind === 'number') && (shape.node.minimum !== undefined || shape.node.maximum !== undefined)}
      <span class="range num" aria-hidden="true">
        {#if shape.node.minimum !== undefined && shape.node.maximum !== undefined}{shape.node.minimum}&ndash;{shape.node.maximum}
        {:else if shape.node.minimum !== undefined}min {shape.node.minimum}
        {:else}max {shape.node.maximum}{/if}
      </span>
    {/if}
    {#if dflt}<span class="dflt num" data-default>{dflt}</span>{/if}
  </div>
{/snippet}

{#snippet child(key: string)}
  {#if body && (body.layout === 'Input:srt' || body.layout === 'Output:srt') && !plain && key === 'paths'}
    <!-- Drawn by the bonding field. -->
  {:else if body && (body.layout === 'Input:srt' || body.layout === 'Output:srt') && !plain && key === 'bonding'}
    <!-- Bonding: the paths take the place of the host, port and interface. -->
    <SrtBondingField bind:item={value} path={path} id="{uid}-{key}" disabled={off} />
  {:else if body && (body.layout === 'Input:srt' || body.layout === 'Output:srt') && !plain && bondingOf(value) !== undefined && (key === 'host' || key === 'port' || key === 'interface' || key === 'shared')}
    {#if key === 'host'}
      <p class="t-meta f wide">Bonding is on: the paths under More options take the place of the host, port and interface.</p>
    {/if}
  {:else if body && body.layout === 'Output:srt' && !plain && value?.mode === 'listener' && key === 'port'}
    <!-- A listener's port: the shared SRT port of the server or one of its own. -->
    <SrtPortField bind:output={value} path={path} id="{uid}-{key}" disabled={off} />
  {:else if body && body.layout === 'Output:srt' && !plain && (key === 'shared' || (onSharedPort(value) && (key === 'host' || key === 'interface')))}
    <!-- Drawn by the port field, or not possible on the shared port. -->
  {:else if body}
    <Field
      node={body.props[key]}
      bind:value={value[key]}
      path={join(key)}
      required={body.req.includes(key)}
      exclude={excludedAt(key)}
      follow={followAt(key)}
      catalogue={body.layout === 'Input:gammity' && key === 'stream' ? (value.from ?? []) : undefined}
      capture={body.layout === 'Input:capture' ? (key === 'video_device' ? 'video' : key === 'audio_device' ? 'audio' : undefined) : undefined}
    />
  {/if}
{/snippet}

{#snippet group(ks: string[], wide: boolean)}
  {@const plainKs = ks.filter((k) => !isSwitch(k) && !isNested(k))}
  {@const switches = ks.filter((k) => isSwitch(k))}
  {@const nested = ks.filter((k) => isNested(k))}
  {#if plainKs.length > 0}
    <div class="fgrid" class:wide>
      {#each plainKs as key (key)}
        {@render child(key)}
      {/each}
    </div>
  {/if}
  {#if switches.length > 0}
    <div class="fswitches">
      {#each switches as key (key)}
        {@render child(key)}
      {/each}
    </div>
  {/if}
  {#each nested as key (key)}
    {@render child(key)}
  {/each}
{/snippet}

{#snippet fields(wide: boolean)}
  {#if body}
    {#if inline}
      <div class="fgrid" class:inline class:wide>
        {#each flat ? [...body.main, ...body.more] : body.main as key (key)}
          {@render child(key)}
        {/each}
      </div>
      {#if body.more.length > 0 && !flat}
        <details class="more" open={moreOpen}>
          <summary>More options</summary>
          <div class="fgrid">
            {#each body.more as key (key)}
              {@render child(key)}
            {/each}
          </div>
        </details>
      {/if}
    {:else}
      <div class="fstack">
        {#if gated}{@render child('enabled')}{/if}
        {#if gateOn}
          {@render group((flat ? [...body.main, ...body.more] : body.main).filter((k) => !gated || k !== 'enabled'), wide)}
          {#if noOutputHooks}
            <p class="t-small nohook">To get the address and key of this upload from a hook, add the hook in <a href={settingsHref('hooks')}>Settings, Hooks</a>.</p>
          {/if}
          {#if body.more.length > 0 && !flat}
            <details class="more" open={moreOpen}>
              <summary>More options</summary>
              <div class="fstack">{@render group(body.more, false)}</div>
            </details>
          {/if}
        {/if}
      </div>
    {/if}
  {/if}
{/snippet}

{#if plain && plainLeaf}
  {#if plainText !== null}
    <div class="f plain" class:wide={shape.kind === 'map' || shape.kind === 'array'}>
      <span class="t-label">{text}</span>
      <span class="pv" class:mono={shape.kind === 'pid' || shape.kind === 'array' || shape.kind === 'map'}>{plainText}</span>
    </div>
  {/if}
{:else if shape.kind === 'boolean' && !shape.nullable}
  <div class="f check">
    <Toggle
      id={uid}
      checked={value ?? def ?? false}
      label={text}
      help={invalid ? undefined : hint}
      note={dflt}
      disabled={off}
      {invalid}
      describedby={invalid ? `${uid}-m` : undefined}
      onchange={(next) => (value = next)}
    >
      {#snippet aside()}{@render docMore()}{/snippet}
    </Toggle>
    {#if invalid}<p class="err" id="{uid}-m">{messages.join(' ')}</p>{/if}
  </div>
{:else if shape.kind === 'boolean'}
  <div class="f">
    {@render caption()}
    <div class="seg tri" role="group" aria-label={text} aria-describedby={describedby}>
      {#each [
        { v: undefined, t: inherit ? `Inherit (currently: ${inherit})` : sectioned ? 'Not set' : 'Inherit' },
        { v: true, t: sectioned ? 'On' : 'Yes' },
        { v: false, t: sectioned ? 'Off' : 'No' },
      ] as o (String(o.v))}
        <button
          type="button"
          id={o.v === undefined ? uid : undefined}
          disabled={off}
          aria-pressed={(value === undefined || value === null ? undefined : value) === o.v}
          onclick={() => (value = o.v)}>{o.t}</button>
      {/each}
    </div>
    {@render message()}
  </div>
{:else if shape.kind === 'string' || shape.kind === 'integer' || shape.kind === 'number'}
  <div class="f">
    {@render caption()}
    {#if catalogue !== undefined}
      <GammityStreamField id={uid} bind:value from={catalogue} {invalid} {describedby} disabled={off} />
    {:else if capture}
      <CaptureDeviceField id={uid} kind={capture} bind:value {invalid} {describedby} disabled={off} />
    {:else if ref && ref.list === 'epg-sources'}
      <EpgSourceField id={uid} bind:value label={text} {invalid} describedby={describedby} disabled={off} />
    {:else if ref}
      <SearchableSelect
        id={uid}
        label={text}
        options={refChoices}
        bind:value={
          () => (value === undefined || value === null ? undefined : String(value)),
          (v) => (value = v === undefined || v === '' ? undefined : ref.numeric && /^\d+$/.test(v) ? Number(v) : v)
        }
        placeholder={noun(ref.noun)}
        clearable={ref.clearable || !required}
        noneLabel={ref.noneLabel ?? 'None'}
        free={ref.free}
        mono
        disabled={off}
        {invalid}
        {describedby}
        onopen={() => ctx.onWant?.(ref.list, String(value ?? ''))}
      />
      {#if zoneNote}<p class="znote">{zoneNote}</p>{/if}
    {:else if shape.kind === 'string'}
      <input
        id={uid}
        class="field"
        type="text"
        value={value ?? ''}
        disabled={off}
        placeholder={placeholderProp ?? (def !== undefined ? String(def) : shape.node.examples?.[0] !== undefined ? String(shape.node.examples[0]) : undefined)}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={invalid}
        aria-describedby={describedby}
        oninput={stringInput}
      />
    {:else}
      <div class="numbox" class:sized={sectioned}>
        <input
          id={uid}
          class="field num"
          class:has-unit={unit}
          type="number"
          step={shape.kind === 'integer' ? 1 : 'any'}
          min={shape.node.minimum}
          max={shape.node.maximum}
          value={value ?? ''}
          disabled={off}
          placeholder={placeholderProp ?? ctx.placeholderFor?.(path) ?? (def !== undefined ? String(def) : undefined)}
          aria-invalid={invalid}
          aria-describedby={describedby}
          oninput={numberInput}
        />
        {#if unit}<span class="unit" aria-hidden="true">{unit}</span>{/if}
      </div>
    {/if}
    {@render message()}
  </div>
{:else if shape.kind === 'secret'}
  <div class="f">
    {@render caption()}
    <SecretInput bind:value id={uid} label={text} {invalid} {describedby} disabled={off} />
    {@render message()}
  </div>
{:else if shape.kind === 'enum' && (shape.options?.length ?? 0) > 5}
  <div class="f">
    {@render caption()}
    <SearchableSelect
      id={uid}
      label={text}
      options={enumChoices}
      bind:value={() => (value ?? def ?? undefined) as string | undefined, (v) => (value = v === undefined || v === '' ? undefined : v)}
      clearable={!required && def === undefined}
      noneLabel="Not set"
      {invalid}
      {describedby}
      disabled={off}
    />
    {@render message()}
  </div>
{:else if shape.kind === 'enum' && segEnum}
  <div class="f">
    {@render caption()}
    <div class="seg" role="group" id={uid} aria-label={text} aria-describedby={describedby}>
      {#each shape.options ?? [] as opt (opt.value)}
        <button
          type="button"
          disabled={off}
          title={opt.description ? wordsOf(opt.description) : undefined}
          aria-pressed={(value ?? def) === opt.value}
          onclick={() => (value = opt.value)}>{optionText(opt.value)}</button>
      {/each}
    </div>
    {@render message()}
  </div>
{:else if shape.kind === 'enum' && rowEnum}
  <div class="f">
    {@render caption()}
    <div class="optrows" role="radiogroup" id={uid} aria-label={text} aria-describedby={describedby}>
      {#each shape.options ?? [] as opt (opt.value)}
        {@const chosen = (value ?? def) === opt.value}
        <label class="optrow" class:chosen>
          <input type="radio" name={uid} disabled={off} checked={chosen} onchange={() => (value = opt.value)} />
          <span class="optt">{optionText(opt.value)}</span>
          {#if optHelp(opt)}<span class="optx">{optHelp(opt)}</span>{/if}
        </label>
      {/each}
    </div>
    {@render message()}
  </div>
{:else if shape.kind === 'enum'}
  <div class="f">
    {@render caption()}
    <select id={uid} class="field" disabled={off} aria-invalid={invalid} aria-describedby={describedby} onchange={enumChange}>
      <!-- No value and no default: an empty option is selected, never the first real option as if it were chosen. -->
      <!-- An inherited setting (a profile, a server-wide value) offers "Inherit" even when it has a default. -->
      {#if def === undefined || inherit}<option value="" selected={value === undefined || value === null}>{required ? 'Choose…' : inherit ? `Inherit (currently: ${inherit})` : 'Not set'}</option>{/if}
      {#each shape.options ?? [] as opt (opt.value)}
        <option value={opt.value} title={opt.description ? wordsOf(opt.description) : undefined} selected={(value ?? (inherit ? undefined : def)) === opt.value}>
          {optionText(opt.value)}{def === opt.value && !sectioned ? ' (default)' : ''}
        </option>
      {/each}
    </select>
    {@render message()}
  </div>
{:else if shape.kind === 'pid'}
  <div class="f">
    {@render caption()}
    <div class="pidrow">
    <div class="pidsel"><SearchableSelect
      id={uid}
      label={text}
      options={pidChoices}
      bind:value={
        () => (value === undefined || value === null ? undefined : String(value)),
        (v) => (value = v === undefined || v === '' ? undefined : /^\d+$/.test(v) ? Number(v) : v)
      }
      placeholder="A PID or selector"
      free
      mono
      {invalid}
      {describedby}
      disabled={off}
    /></div>
    {#if ctx.pidStream && !off}
      <button type="button" class="btn small build-in" aria-expanded={building} aria-label={building ? 'Hide selector builder' : 'Build a selector'} title={building ? 'Hide selector builder' : 'Build a selector'} onclick={() => (building = !building)}>
        <Icon name="search" size={14} /> Build
      </button>
    {/if}
    </div>
    {#if ctx.pidStream && !off}
      {#if building}
        <PidBuilder streamId={ctx.pidStream} mode={buildMode} onuse={addSelector} rules={ctx.pidRules()} index={ruleAt === undefined ? -1 : Number(ruleAt)} idBase={uid} />
      {/if}
    {/if}
    {@render message()}
  </div>
{:else if shape.kind === 'rtp'}
  <div class="f">
    {@render caption()}
    <div class="seg" role="group" id={uid} aria-label={text} aria-describedby={describedby}>
      {#each [{ v: undefined, t: 'Detect automatically' }, { v: true, t: 'Always RTP' }, { v: false, t: 'Never RTP' }] as o (String(o.v))}
        <button type="button" disabled={off} aria-pressed={(value === 'auto' ? undefined : value) === o.v} onclick={() => (value = o.v)}>{o.t}</button>
      {/each}
    </div>
    {@render message()}
  </div>
{:else if shape.kind === 'unicable_position'}
  <div class="f">
    {@render caption()}
    <select id={uid} class="field" disabled={off} aria-describedby={describedby} onchange={positionChange}>
      <option value="" selected={value === undefined || value === null}>Choose a position</option>
      <option value="a" selected={value === 'a'}>A (version 1)</option>
      <option value="b" selected={value === 'b'}>B (version 1)</option>
      {#each Array.from({ length: 64 }, (_, i) => i + 1) as n (n)}
        <option value={String(n)} selected={value === n}>{n}</option>
      {/each}
    </select>
    {@render message()}
  </div>
{:else if shape.kind === 'two_factor'}
  <div class="f">
    {@render caption()}
    <select
      id={uid}
      class="field"
      disabled={off}
      aria-invalid={invalid}
      aria-describedby={describedby}
      onchange={(e) => {
        const v = e.currentTarget.value;
        value = v === 'off' ? undefined : v;
      }}
    >
      <option value="off" selected={value === undefined || value === null || value === false}>Off (everyone may set it up)</option>
      <option value="admins" selected={value === 'admins'}>Administrators must use it</option>
      <option value="all" selected={value === 'all'}>Everyone must use it</option>
    </select>
    {@render message()}
  </div>
{:else if shape.kind === 'fallback'}
  <div class="f wide">
    {@render caption()}
    <FallbackField bind:value id={uid} disabled={off} unsetLabel={inherit !== undefined ? 'Global' : 'None'} modes={inherit !== undefined ? ['unset', 'none', 'picture', 'video', 'stream'] : ['unset', 'picture', 'video', 'stream']} />
    {@render message()}
  </div>
{:else if shape.kind === 'subtitles'}
  <div class="f wide">
    {@render caption()}
    <SubtitlesInput bind:value id={uid} disabled={off} {describedby} />
    {@render message()}
  </div>
{:else if shape.kind === 'ts_subtitles'}
  <div class="f wide">
    {@render caption()}
    <SubtitleInsertList value={value?.insert} onchange={tsSubtitlesChange} disabled={off} />
    {@render message()}
  </div>
{:else if shape.kind === 'hls_variant'}
  <div class="f">
    {@render caption()}
    <div class="pair">
      <select id={uid} class="field" disabled={off} aria-describedby={describedby} onchange={variantChange}>
        <option value="highest" selected={variantKind === 'highest'}>Highest quality</option>
        <option value="lowest" selected={variantKind === 'lowest'}>Lowest quality</option>
        <option value="max_bandwidth" selected={variantKind === 'max_bandwidth'}>Best under a bandwidth</option>
        <option value="index" selected={variantKind === 'index'}>Variant number</option>
      </select>
      {#if variantKind === 'max_bandwidth' || variantKind === 'index'}
        <input
          class="field num"
          type="number"
          min="0"
          aria-label={variantKind === 'index' ? 'Variant number' : 'Bandwidth in bits per second'}
          value={value?.[variantKind] ?? 0}
          disabled={off}
          oninput={variantNumber}
        />
      {/if}
    </div>
    {@render message()}
  </div>
{:else if shape.kind === 'array' && itemShape?.kind === 'secret'}
  <div class="f wide">
    {@render caption()}
    <SecretList bind:items={value} id={uid} label={text} {invalid} {describedby} disabled={off} />
    {@render message()}
  </div>
{:else if shape.kind === 'array' && itemShape?.kind === 'string' && ref?.list === 'softcam-ids'}
  <!-- The softcams of a descrambling: a primary and ordered backups. -->
  <div class="f wide">
    <SoftcamList bind:items={value} id={uid} options={refChoices} {invalid} {describedby} disabled={off} />
    {@render message()}
  </div>
{:else if shape.kind === 'array' && itemShape && (itemShape.kind === 'string' || itemShape.kind === 'pid')}
  <div class="f wide">
    {@render caption()}
    <div class="pidrow"><div class="pidsel"><TagList
      bind:items={value}
      id={uid}
      label={text}
      numeric={itemShape.kind === 'pid'}
      options={itemShape.kind === 'pid' ? pidChoices : suggest && !ref ? suggest : refChoices}
      free={itemShape.kind === 'pid' || !ref || ref.creatable === true || ref.list === 'tag-ids'}
      placeholder={placeholderOf(path) ?? (itemShape.kind === 'pid' ? 'Add a PID or selector' : ref ? `Add ${/^[aeiou]/i.test(ref.noun) ? 'an' : 'a'} ${ref.noun}` : 'Add a value')}
      {invalid}
      {describedby}
      disabled={off}
    /></div>
    {#if ctx.pidStream && !off && itemShape.kind === 'pid'}
      <button type="button" class="btn small build-in" aria-expanded={building} aria-label={building ? 'Hide selector builder' : 'Build a selector'} title={building ? 'Hide selector builder' : 'Build a selector'} onclick={() => (building = !building)}>
        <Icon name="search" size={14} /> Build
      </button>
    {/if}
    </div>
    {#if ctx.pidStream && !off && itemShape.kind === 'pid'}
      {#if building}
        <PidBuilder streamId={ctx.pidStream} mode={buildMode} onuse={addSelector} rules={ctx.pidRules()} index={ruleAt === undefined ? -1 : Number(ruleAt)} idBase={uid} />
      {/if}
    {/if}
    {@render message()}
  </div>
{:else if shape.kind === 'array' && itemShape?.kind === 'enum'}
  <fieldset class="f wide group" aria-describedby={describedby}>
    <legend>{text}</legend>
    {#if hint && !invalid}<p class="hint" id="{uid}-m">{hint}</p>{/if}
    <div class="checks">
      {#each itemShape.options ?? [] as opt (opt.value)}
        {@const line = enumLine(opt)}
        <label class="chk">
          <input
            type="checkbox"
            disabled={off}
            checked={(value ?? []).includes(opt.value)}
            onchange={(e) => {
              const set = new Set<string>(value ?? []);
              if (e.currentTarget.checked) set.add(opt.value);
              else set.delete(opt.value);
              value = [...set];
            }}
          />
          <span class="chk-t">{enumWord(path, opt.value) ?? humanise(opt.value)}</span>
          {#if line}<span class="chk-x">{line}</span>{/if}
        </label>
      {/each}
    </div>
    {#if invalid}<p class="err" id="{uid}-m">{messages.join(' ')}</p>{/if}
  </fieldset>
{:else if plain && shape.kind === 'array' && (!value || value.length === 0)}
  <!-- Nothing to show: an empty list of entries. -->
{:else if shape.kind === 'array' && itemShape?.kind === 'union'}
  <div class="f wide" role="group" aria-label={text}>
    {#if headless}
      {#if invalid}<p class="err" id="{uid}-m">{messages.join(' ')}</p>{/if}
    {:else}
      <div class="listhead">
        <span class="lt">{text}{#if required}<span class="req" aria-label="(required)">*</span>{/if}</span>
      </div>
      {@render message()}
    {/if}
    {#each value ?? [] as item, i (i)}
      {@const itemPath = `${path}[${i}]`}
      {@const count = ctx.under(itemPath)}
      <section class="card" class:bad={count > 0} aria-label="{singular} {i + 1}">
        <header>
          {#if (value ?? []).length > 1}<span class="idx num" aria-hidden="true">{i + 1}</span>{/if}
          <!-- The type of an existing entry is a heading (to change it, remove the entry and add another); the select is only for new entries. -->
          <strong class="ctitle">{tagWord(itemShape?.ref, item?.type)}{item?.id ? `${itemShape?.ref === 'HookEndpoint' ? ':' : ''} ${item.id}` : ''}</strong>
          {#if plain && item?.enabled === false}<span class="tag">Off</span>{/if}
          {#if count > 0}<span class="badge" role="status">{count} {count === 1 ? 'problem' : 'problems'}</span>{/if}
          <span class="sp"></span>
          {#if !plain && hasEnabled(item)}
            <span class="ctoggle">
              <Toggle
                id="{uid}-e{i}"
                label="Enabled"
                checked={item?.enabled ?? true}
                disabled={off}
                onchange={(next) => (value[i].enabled = next ? undefined : false)}
              />
            </span>
          {/if}
          {#if !plain}
            <!-- Moving only means something with more than one entry. -->
            {#if value.length > 1}
              <button type="button" class="ib" disabled={off || i === 0} aria-label="Move {singular} {i + 1} up" onclick={() => move(i, -1)}>
                <Icon name="up" size={16} />
              </button>
              <button type="button" class="ib" disabled={off || i === value.length - 1} aria-label="Move {singular} {i + 1} down" onclick={() => move(i, 1)}>
                <Icon name="down" size={16} />
              </button>
            {/if}
            <button type="button" class="ib danger" disabled={off} aria-label="Remove {singular} {i + 1}" onclick={() => removeAt(i)}>
              <Icon name="close" size={16} />
            </button>
          {/if}
        </header>
        {#if entry}<div class="entry">{@render entry(item, i)}</div>{/if}
        <Field node={shape.item as Node} bind:value={value[i]} path={itemPath} bare />
      </section>
    {/each}
    {#if (value ?? []).length === 0}
      <p class="none">{words?.empty ?? (plain ? `No ${lowered}.` : `No ${lowered} yet.`)}</p>
    {/if}
    {#if !plain}
    <div class="addrow">
      {#if offered.length > 1}
        <div class="typesel">
          <SearchableSelect
            id="{uid}-add"
            label="Type of the new {singular}"
            options={offered.map((tag) => ({ value: tag, title: tagWord(itemShape?.ref, tag) }))}
            bind:value={adding}
            disabled={off}
          />
        </div>
      {/if}
      <button type="button" class="btn" disabled={off} onclick={addItem}>
        <Icon name="plus" size={15} /> Add {words?.add ?? singular}
      </button>
    </div>
    {/if}
  </div>
{:else if shape.kind === 'array' && itemShape?.kind === 'object'}
  <div class="f wide" role="group" aria-label={text}>
    {#if headless}
      {#if invalid}<p class="err" id="{uid}-m">{messages.join(' ')}</p>{/if}
    {:else}
      <div class="listhead"><span class="lt">{text}</span></div>
      {@render message()}
    {/if}
    {#if rowKeys && (value ?? []).length > 0}
      <!-- Small objects: one compact row per entry, the column names once above. -->
      <div class="rlist">
        <div class="rgrid rhead" style:--rcols={rowKeys.length} aria-hidden="true">
          <span></span>
          {#each rowKeys as k (k)}<span>{rowLabel(k)}</span>{/each}
          <span></span>
        </div>
        {#each value ?? [] as item, i (i)}
          {@const itemPath = `${path}[${i}]`}
          {@const count = ctx.under(itemPath)}
          <div class="rgrid rrow" class:bad={count > 0} style:--rcols={rowKeys.length} role="group" aria-label="{singular} {i + 1}">
            <span class="idx num" aria-hidden="true">{i + 1}</span>
            {#each rowKeys as k (k)}
              <div class="rcell">
                <Field
                  node={(itemShape.node.properties ?? {})[k]}
                  bind:value={value[i][k]}
                  path="{itemPath}.{k}"
                  required={(itemShape.node.required ?? []).includes(k)}
                  captionless
                  help=""
                />
              </div>
            {/each}
            <span class="racts">
              {#if !plain}
                <button type="button" class="ib" disabled={off || i === 0} aria-label="Move {singular} {i + 1} up" onclick={() => move(i, -1)}><Icon name="up" size={16} /></button>
                <button type="button" class="ib" disabled={off || i === value.length - 1} aria-label="Move {singular} {i + 1} down" onclick={() => move(i, 1)}><Icon name="down" size={16} /></button>
                <button type="button" class="ib danger" disabled={off} aria-label="Remove {singular} {i + 1}" onclick={() => removeAt(i)}><Icon name="close" size={16} /></button>
              {/if}
            </span>
          </div>
        {/each}
      </div>
    {:else}
      {#each value ?? [] as item, i (i)}
        {@const itemPath = `${path}[${i}]`}
        {@const count = ctx.under(itemPath)}
        <section class="card" class:bad={count > 0} aria-label="{singular} {i + 1}">
          <header>
            {#if (value ?? []).length > 1}<span class="idx num" aria-hidden="true">{i + 1}</span>{/if}
            <strong class="ctitle">{summaryOf(item, i)}</strong>
            {#if count > 0}<span class="badge" role="status">{count} {count === 1 ? 'problem' : 'problems'}</span>{/if}
            <span class="sp"></span>
            {#if !plain}
              {#if value.length > 1}
                <button type="button" class="ib" disabled={off || i === 0} aria-label="Move {singular} {i + 1} up" onclick={() => move(i, -1)}>
                  <Icon name="up" size={16} />
                </button>
                <button type="button" class="ib" disabled={off || i === value.length - 1} aria-label="Move {singular} {i + 1} down" onclick={() => move(i, 1)}>
                  <Icon name="down" size={16} />
                </button>
              {/if}
              <button type="button" class="ib danger" disabled={off} aria-label="Remove {singular} {i + 1}" onclick={() => removeAt(i)}>
                <Icon name="close" size={16} />
              </button>
            {/if}
          </header>
          {#if entry}<div class="entry">{@render entry(item, i)}</div>{/if}
          <Field node={shape.item as Node} bind:value={value[i]} path={itemPath} bare />
        </section>
      {/each}
    {/if}
    {#if (value ?? []).length === 0}
      <p class="none">{plain ? `No ${lowered}.` : `No ${lowered} yet.`}</p>
    {/if}
    {#if !plain}
    <div class="addrow">
      <button type="button" class="btn" disabled={off} onclick={addItem}><Icon name="plus" size={15} /> Add {nounOf}</button>
    </div>
    {/if}
  </div>
{:else if shape.kind === 'map'}
  <!-- A map (request headers, tags): a row per entry, "Name | Value | remove", with the column names once above. -->
  <div class="f wide map" role="group" aria-label={text}>
    <div class="listhead"><span class="lt">{text}</span></div>
    {@render message()}
    {#if rows.length > 0}
      <div class="mgrid mhead" aria-hidden="true"><span>Name</span><span>Value</span><span></span></div>
    {/if}
    {#each rows as row, i (i)}
      <div class="mgrid mrow">
        <div class="mcell">
          <span class="mlab" aria-hidden="true">Name</span>
          <input class="field mono" type="text" aria-label="{text} name {i + 1}" placeholder="Name" autocomplete="off" spellcheck="false" disabled={off} bind:value={row.key} />
        </div>
        <div class="mcell mval">
          <span class="mlab" aria-hidden="true">Value</span>
          {#if mapItem?.kind === 'secret'}
            <SecretInput bind:value={row.val} id="{uid}-v{i}" label="{text} value {i + 1}" disabled={off} />
          {:else if mapItem?.kind === 'array'}
            <TagList bind:items={row.val} id="{uid}-v{i}" label="{text} value {i + 1}" placeholder="Add a value" disabled={off} />
          {:else}
            <input class="field" type="text" id="{uid}-v{i}" aria-label="{text} value {i + 1}" placeholder="Value" autocomplete="off" spellcheck="false" disabled={off} bind:value={row.val} />
          {/if}
        </div>
        <button type="button" class="ib danger mrm" disabled={off} aria-label="Remove {text} entry {i + 1}" title="Remove" onclick={() => (rows = rows.filter((_, n) => n !== i))}>
          <Icon name="close" size={16} />
        </button>
      </div>
    {/each}
    <div class="addrow">
      <button type="button" class="btn small" disabled={off} onclick={() => (rows = [...rows, { key: '', val: emptyOf() }])}>
        <Icon name="plus" size={14} /> Add {singular}
      </button>
    </div>
  </div>
{:else if shape.kind === 'object' && bare}
  {@render fields(false)}
{:else if shape.kind === 'union' && bare}
  {@render fields(false)}
{:else if plain && (shape.kind === 'object' || shape.kind === 'union') && !bare && (value === undefined || value === null)}
  <!-- Not set: nothing to show. -->
{:else if plain && shape.kind === 'object' && !bare}
  <fieldset class="f wide fset">
    <legend>{text}</legend>
    {@render fields(true)}
  </fieldset>
{:else if plain && shape.kind === 'union' && !bare}
  <fieldset class="f wide fset">
    <legend>{text}: {typeLabel(shape.ref, value?.[shape.tagKey ?? 'type']) ?? value?.[shape.tagKey ?? 'type'] ?? ''}</legend>
    {#if value?.[shape.tagKey ?? 'type']}{@render fields(true)}{/if}
  </fieldset>
{:else if shape.ref === 'OutputDrm' && !plain}
  <div class="f wide">
    <DrmOutputField bind:value {path} id={uid} disabled={off} {parent} />
  </div>
{:else if noHookYet}
  <div class="f wide">
    <p class="t-small nohook" data-setting={path}>{text}: to use it, first add the hook in <a href={settingsHref('hooks')}>Settings, Hooks</a>.</p>
  </div>
{:else if shape.kind === 'object' && shape.nullable}
  <div class="f wide">
    <Toggle
      id={uid}
      checked={value !== undefined && value !== null}
      label={text}
      help={invalid ? undefined : hint}
      disabled={off}
      {invalid}
      describedby={invalid ? `${uid}-m` : undefined}
      onchange={(next) => (value = next ? {} : undefined)}
    >
      {#snippet aside()}{@render docMore()}{/snippet}
      {#snippet children()}{@render fields(true)}{/snippet}
    </Toggle>
    {#if invalid}<p class="err" id="{uid}-m">{messages.join(' ')}</p>{/if}
  </div>
{:else if shape.kind === 'object'}
  <fieldset class="f wide fset">
    <legend>{text}</legend>
    {#if invalid}<p class="err">{messages.join(' ')}</p>{/if}
    {@render fields(true)}
  </fieldset>
{:else if shape.kind === 'union'}
  <!-- A single tagged union (for example an input's `descramble`): choose the type, then its fields. -->
  <fieldset class="f wide fset">
    <legend>
      <label class="inl" for="{uid}-t">{text}</label>
    </legend>
    <div class="typesel">
      <SearchableSelect
        id="{uid}-t"
        label={text}
        options={(shape.variants ?? []).filter((v) => !exclude.includes(v.tag)).map((v) => ({ value: v.tag, title: tagWord(shape.ref, v.tag) }))}
        value={value?.[shape.tagKey ?? 'type']}
        onchange={(tag) => (value = tag === undefined || tag === '' ? undefined : retag(ctx.model, shape.node, shape.tagKey ?? 'type', tag, value))}
        clearable={shape.nullable}
        noneLabel={follow ?? 'None'}
        placeholder={follow ?? 'Choose a type'}
        disabled={off}
        {describedby}
      />
    </div>
    {#if invalid}<p class="err" id="{uid}-m">{messages.join(' ')}</p>{:else if hint}<p class="hint" id="{uid}-m">{hint} {@render docMore()}</p>{/if}
    {#if value?.[shape.tagKey ?? 'type']}{@render fields(true)}{/if}
  </fieldset>
{:else}
  <div class="f wide">
    <span class="t-label">{text}</span>
    <p class="hint">This setting is edited in the raw config: Settings, Backup &amp; history, Raw config.</p>
  </div>
{/if}

<style>
  /* One field per row, like the form sections; a short true pair goes in a .fs-pair. */
  .fgrid {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    max-width: 640px;
    gap: var(--s-4);
    align-items: start;
  }
  .fstack {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
    min-width: 0;
  }
  /* Switches never share a grid row with another kind of field: they stack in their own block. */
  .fswitches {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    min-width: 0;
  }
  .hint-more {
    border: 0;
    background: none;
    padding: 0;
    margin-left: 2px;
    font: inherit;
    font-weight: 500;
    color: var(--navy);
    cursor: pointer;
  }
  .hint-more:hover {
    text-decoration: underline;
  }
  .fgrid.inline {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-3);
    flex: 1;
  }
  .fgrid.inline :global(.f) {
    min-width: 180px;
    flex: 1;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    min-width: 0;
    margin: 0;
    padding: 0;
    border: 0;
  }
  .f.wide {
    grid-column: 1 / -1;
  }
  .cap > label,
  .group legend,
  .lt {
    font-size: var(--t-meta);
    line-height: 18px;
    font-weight: 500;
    color: var(--ink-2);
    padding: 0;
  }
  .cap {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: var(--s-1);
  }
  .range {
    color: var(--ink-3);
    font-weight: 400;
  }
  /* The default of an empty setting: small, on the label line, to the right. */
  .dflt {
    margin-left: 0;
    color: var(--ink-3);
    font-size: var(--t-meta);
    font-weight: 400;
    white-space: nowrap;
  }
  /* A toggle row brings its own height and spacing. */
  .f.check {
    gap: 0;
  }
  .f :global(.seg) {
    width: fit-content;
    max-width: 100%;
  }
  /* Two or three options with sentences: one row each (radio, title, one line). */
  .optrows {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    max-width: 62ch;
  }
  .optrow {
    display: grid;
    grid-template-columns: auto 1fr;
    column-gap: 10px;
    row-gap: 2px;
    padding: 10px 14px;
    border: 1px solid var(--line);
    border-radius: var(--r-panel, 8px);
    cursor: pointer;
    transition: border-color 120ms ease;
  }
  .optrow:hover {
    border-color: var(--ink-3);
  }
  .optrow.chosen {
    border-color: var(--navy);
    box-shadow: inset 0 0 0 1px var(--navy);
  }
  .optrow input {
    margin: 2px 0 0;
    accent-color: var(--navy);
  }
  .optt {
    font-weight: 500;
    color: var(--ink);
    line-height: 20px;
  }
  .optx {
    grid-column: 2;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-2);
  }
  .inl {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: var(--t-body);
    color: var(--ink);
    cursor: pointer;
  }
  .req {
    color: var(--alarm);
    margin-left: 3px;
  }
  .hint,
  .err {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
  }
  /*
    Help text of a single field shows while it has focus, as a floating note under it that takes no
    room (a note in the flow moved the controls below it between mouse down and up and swallowed
    clicks). Errors always show. The description of a list or group (.wide) stays as a quiet line.
  */
  .hint {
    color: var(--ink-3);
  }
  .f:not(.wide) {
    position: relative;
  }
  .f:not(.wide) > .hint {
    display: none;
    position: absolute;
    top: 100%;
    left: 0;
    right: 0;
    z-index: 6;
    margin-top: 2px;
    padding: 6px var(--s-2);
    background: var(--paper);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    box-shadow: var(--shadow-float);
    pointer-events: none;
  }
  .f:not(.wide):focus-within > .hint {
    display: block;
  }
  .znote {
    margin: 4px 0 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--warn);
  }
  .err {
    color: var(--alarm);
    font-weight: 500;
  }
  select[aria-invalid='true'],
  input[aria-invalid='true'] {
    border-color: var(--alarm);
  }
  .pair {
    display: flex;
    gap: var(--s-2);
  }
  .pair .num {
    width: 130px;
  }
  .checks {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    max-width: 640px;
  }
  /* A choice of a list: the word, and under it one line that says what it does. */
  .chk {
    display: grid;
    grid-template-columns: 18px minmax(0, 1fr);
    column-gap: 10px;
    align-items: start;
    cursor: pointer;
  }
  .chk > input {
    margin: 2px 0 0;
    grid-row: 1 / span 2;
  }
  .chk-t {
    color: var(--ink);
    line-height: 22px;
  }
  .chk-x {
    grid-column: 2;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  /* A group of fields inside a form: a sub-heading and space, never a box in a box. */
  .fset {
    border: 0;
    padding: 0;
    gap: var(--s-3);
  }
  .fset > legend {
    padding: 0;
    margin-bottom: var(--s-2);
    font-size: var(--t-body);
    line-height: 20px;
    font-weight: 600;
    color: var(--ink);
  }
  .more {
    margin-top: var(--s-3);
  }
  .more summary {
    cursor: pointer;
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--navy);
    padding: 3px 0;
    width: fit-content;
  }
  .more .fgrid {
    margin-top: var(--s-3);
  }
  /* A larger list entry: no box, a hairline above, a small title line with a summary, the fields under it. */
  .card {
    border: 0;
    border-top: 1px solid var(--line);
    background: none;
    margin-top: var(--s-3);
    padding-top: var(--s-3);
  }
  .card.bad {
    border-top-color: color-mix(in srgb, var(--alarm) 60%, var(--line));
  }
  .card header {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-3);
    padding: 0 0 var(--s-3);
  }
  .card > :global(.fgrid),
  .card > :global(.more) {
    margin: 0;
  }
  /* Small entries: one row each, [number] field field field [move, move, remove]; names once above. */
  .rlist {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    container-type: inline-size;
  }
  .rgrid {
    display: grid;
    grid-template-columns: 24px repeat(var(--rcols), minmax(0, 1fr)) auto;
    gap: var(--s-2) var(--s-3);
    align-items: start;
  }
  .rhead {
    font-size: var(--t-meta);
    line-height: 18px;
    font-weight: 500;
    color: var(--ink-2);
  }
  .rrow .idx {
    margin-top: 7px;
  }
  .rcell {
    min-width: 0;
  }
  .racts {
    display: inline-flex;
    gap: 2px;
    align-items: center;
    min-height: 36px;
  }
  .rhead span:last-child,
  .racts {
    min-width: 98px;
  }
  @container (max-width: 520px) {
    .rhead {
      display: none;
    }
  }
  .pidrow {
    display: flex;
    gap: var(--s-2);
    align-items: flex-start;
  }
  .pidsel {
    flex: 1;
    min-width: 0;
  }
  .build-in {
    flex: none;
    min-height: 36px;
  }
  .card > :global(.fgrid + .more) {
    margin-top: var(--s-3);
  }
  .entry {
    padding: 9px var(--s-3);
    border-bottom: 1px solid var(--line);
    background: var(--paper);
  }
  .f.plain {
    gap: 2px;
  }
  .pv {
    font-size: var(--t-body);
    color: var(--ink);
    overflow-wrap: anywhere;
    white-space: pre-line;
  }
  .idx {
    display: inline-grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border-radius: 4px;
    background: var(--frame-bg);
    color: var(--ink-2);
    font-size: var(--t-meta);
    font-weight: 600;
  }
  .ctoggle {
    display: inline-flex;
    align-items: center;
  }
  .ctoggle :global(.tg) {
    padding-block: 0;
    min-height: 0;
  }
  .typesel {
    min-width: 200px;
    flex: 0 1 260px;
  }
  /*
    B1: in a column (the single union of a fieldset: Delivery system, Descramble type) the flex
    basis of 260px is a height, not a width, and left a 260px gap under the closed select.
  */
  .f > .typesel {
    flex: none;
    min-width: 0;
  }
  .sp {
    flex: 1;
  }
  .ctitle {
    font-weight: 600;
    font-size: var(--t-body);
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .badge {
    font-size: var(--t-meta);
    font-weight: 600;
    color: var(--alarm);
  }
  .ib {
    display: inline-grid;
    place-items: center;
    width: 30px;
    height: 30px;
    padding: 0;
    border: 1px solid transparent;
    border-radius: var(--r-control);
    background: transparent;
    color: var(--ink-3);
    cursor: pointer;
    transition: background-color 120ms ease, color 120ms ease;
  }
  .ib:hover:not(:disabled) {
    background: var(--paper);
    border-color: var(--line);
    color: var(--ink);
  }
  .ib.danger:hover:not(:disabled) {
    color: var(--alarm);
  }
  .ib:disabled {
    opacity: 0.35;
    cursor: default;
  }
  .addrow {
    display: flex;
    gap: var(--s-2);
    margin-top: var(--s-3);
  }
  /* Map rows: name and value of equal width and a remove button at the end; stacked on a narrow field. */
  .map {
    container-type: inline-size;
  }
  .mgrid {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) 36px;
    gap: var(--s-2);
    align-items: start;
  }
  .mhead {
    margin-top: var(--s-1);
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--ink-3);
  }
  .mcell {
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .mlab {
    display: none;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .mrm {
    width: 36px;
    height: 36px;
  }
  @container (max-width: 520px) {
    .mhead {
      display: none;
    }
    .mrow {
      grid-template-columns: minmax(0, 1fr) 36px;
      padding-bottom: var(--s-3);
      border-bottom: 1px solid var(--line);
    }
    .mrow .mval {
      grid-column: 1;
    }
    .mrow .mrm {
      grid-column: 2;
      grid-row: 1;
    }
    .mlab {
      display: block;
    }
  }
  .none {
    margin: 0;
    color: var(--ink-2);
  }
  .listhead {
    display: flex;
    justify-content: space-between;
  }
  /* A number outside a form section is the plain input it always was. */
  .numbox {
    display: contents;
  }

  /*
    Form sections (form/FormSection.svelte): the label reads as text, not as a caption; the help
    line is always under the field, in the flow; a number keeps a sensible width and names its
    unit as a suffix.
  */
  :global(.fsec) .cap > label,
  :global(.fsec) .lt,
  :global(.fsec) .group legend {
    font-size: var(--t-body);
    line-height: 20px;
    font-weight: 500;
    color: var(--ink);
  }
  :global(.fsec) .f {
    gap: 6px;
  }
  /* The default goes right of the label when both fit, else on its own line: the label never squeezes. */
  :global(.fsec) .cap {
    flex-wrap: wrap;
    justify-content: space-between;
    column-gap: var(--s-3);
  }
  :global(.fsec) .cap > label {
    flex: 0 1 auto;
  }
  :global(.fsec) .f:not(.wide) > .hint {
    display: block;
    position: static;
    /* A help line in a section is plain text: no stacking above sticky headers. */
    z-index: auto;
    margin: 0;
    padding: 0;
    background: none;
    border: 0;
    box-shadow: none;
    pointer-events: auto;
  }
  :global(.fsec) .hint {
    line-height: 18px;
    max-width: 62ch;
  }
  /* A group inside a section reads as the heading of a sub-block: a hairline and space above it, heavier than a field label. */
  :global(.fsec) .fset > legend {
    font-size: var(--t-body);
    font-weight: 600;
    width: 100%;
    float: left;
    padding-top: var(--s-5);
    border-top: 1px solid var(--line);
    margin-bottom: var(--s-3);
  }
  :global(.fsec) .fset > legend + * {
    clear: both;
  }
  :global(.fsec .fstack > .fset:first-child > legend),
  :global(.fsec) .fset:first-child:last-child > legend {
    border-top: 0;
    padding-top: 0;
  }
  /* In a form section every control takes the width of its column, so fields line up. */
  .doclink {
    color: var(--navy);
    white-space: nowrap;
  }
  .numbox.sized {
    display: flex;
    position: relative;
  }
  :global(.fsec) .pair .num {
    width: 100%;
  }
  .numbox.sized > input {
    width: 100%;
    appearance: textfield;
    -moz-appearance: textfield;
  }
  .numbox.sized > input::-webkit-inner-spin-button,
  .numbox.sized > input::-webkit-outer-spin-button {
    appearance: none;
    margin: 0;
  }
  .numbox > input.has-unit {
    padding-right: 3.4em;
  }
  .unit {
    position: absolute;
    right: 10px;
    top: 50%;
    transform: translateY(-50%);
    color: var(--ink-3);
    font-size: var(--t-meta);
    pointer-events: none;
  }
</style>
