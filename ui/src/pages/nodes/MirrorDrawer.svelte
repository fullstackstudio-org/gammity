<script lang="ts">
  import Toggle from '../../lib/components/Toggle.svelte';
  import { untrack } from 'svelte';
  // Add or change a mirror rule: whole servers without a setting per stream. Every stream that
  // the chosen upstreams offer (and the rule lets through) becomes a stream of this server that
  // pulls it over the link. Such streams are derived: they are not in the config file and are
  // read-only; change the rule instead.
  import AdvancedSection from '../../lib/components/AdvancedSection.svelte';
  import Drawer from '../../lib/components/Drawer.svelte';
  import Switch from '../../lib/components/Switch.svelte';
  import TagList from '../../lib/form/TagList.svelte';
  import { idProblem, selectorOf } from '../../lib/link';
  import { numberedId } from '../../lib/ids';
  import { clone } from '../../lib/streamedit';
  import '../../lib/drawer.css';

  type Obj = Record<string, unknown>;
  type Sel = { ids?: string[]; categories?: string[]; tags?: string[] };

  let {
    open = $bindable(false),
    entry,
    taken,
    upstreams,
    defaultFrom = [],
    busy = false,
    onsubmit,
  }: {
    open: boolean;
    entry: Obj | null;
    taken: string[];
    /** The upstreams this server has (ids), for the picker. */
    upstreams: string[];
    /** The upstreams a new rule starts with (a rule made from the page of an upstream). */
    defaultFrom?: string[];
    busy?: boolean;
    onsubmit: (entry: Obj) => void;
  } = $props();

  const uid = $props.id();
  const existing = $derived(entry !== null);

  /** The outputs every derived stream gets (outputs without an address of their own). */
  const OUTPUTS = [
    { type: 'http_ts', id: 'http', label: 'HTTP-TS' },
    { type: 'hls', id: 'hls', label: 'HLS' },
    { type: 'preview', id: 'preview', label: 'Preview picture' },
  ] as const;

  let id = $state('');
  let from = $state<string[]>([]);
  let includeAll = $state(true);
  let incIds = $state<(string | number)[]>([]);
  let incCats = $state<(string | number)[]>([]);
  let incTags = $state<(string | number)[]>([]);
  let excIds = $state<(string | number)[]>([]);
  let excCats = $state<(string | number)[]>([]);
  let excTags = $state<(string | number)[]>([]);
  let onDemand = $state(true);
  let outputs = $state<string[]>(['http_ts']);
  let dvr = $state('proxy');
  let epg = $state(true);
  let meta = $state(true);
  let preview = $state(true);
  let enabled = $state(true);
  let attempted = $state(false);

  $effect(() => {
    if (!open) return;
    untrack(fill);
  });

  function fill() {
    const e = entry;
    // A new entry starts with a free id (`rule-1`) to type over.
    id = typeof e?.id === 'string' ? e.id : numberedId('rule', taken);
    from = Array.isArray(e?.from) ? [...(e.from as string[])] : defaultFrom.length > 0 ? [...defaultFrom] : upstreams.length === 1 ? [upstreams[0]] : [];
    const inc = (e?.include ?? null) as Sel | null;
    includeAll = !inc;
    incIds = [...(inc?.ids ?? [])];
    incCats = [...(inc?.categories ?? [])];
    incTags = [...(inc?.tags ?? [])];
    const exc = (e?.exclude ?? {}) as Sel;
    excIds = [...(exc.ids ?? [])];
    excCats = [...(exc.categories ?? [])];
    excTags = [...(exc.tags ?? [])];
    onDemand = e?.on_demand !== false;
    outputs = Array.isArray(e?.outputs) ? (e.outputs as { type?: string }[]).map((o) => String(o.type)) : ['http_ts'];
    const m = (e?.mirror ?? {}) as { dvr?: string; epg?: boolean; meta?: boolean; preview?: boolean };
    dvr = m.dvr ?? 'proxy';
    epg = m.epg ?? true;
    meta = m.meta ?? true;
    preview = m.preview ?? true;
    enabled = e?.enabled !== false;
    attempted = false;
  }

  const idError = $derived(existing ? null : idProblem(id, taken, 'rule'));
  const fromError = $derived(from.length === 0 ? 'Pick at least one upstream.' : null);
  const includeEmpty = $derived(!includeAll && selectorOf(incIds.map(String), incCats.map(String), incTags.map(String)) === undefined);
  const problem = $derived(idError ?? fromError ?? (includeEmpty ? 'Name at least one stream, category or tag, or take every stream.' : null));

  function build(): Obj {
    const out: Obj = entry ? clone(entry) : {};
    out.id = id;
    out.from = from;
    if (includeAll) delete out.include;
    else out.include = selectorOf(incIds.map(String), incCats.map(String), incTags.map(String));
    const exc = selectorOf(excIds.map(String), excCats.map(String), excTags.map(String));
    if (exc) out.exclude = exc;
    else delete out.exclude;
    // An idle timeout set in the file stays; only "always running" is written.
    if (!onDemand) out.on_demand = false;
    else if (out.on_demand === false) delete out.on_demand;
    // Outputs the form does not offer (kept as they were), then the chosen ones.
    const known = new Set<string>(OUTPUTS.map((o) => o.type));
    const kept = ((entry?.outputs as Obj[] | undefined) ?? []).filter((o) => !known.has(String(o.type)));
    const chosen = OUTPUTS.filter((o) => outputs.includes(o.type)).map((o) => ((entry?.outputs as Obj[] | undefined) ?? []).find((x) => x.type === o.type) ?? { type: o.type, id: o.id });
    const all = [...chosen, ...kept];
    if (all.length > 0) out.outputs = all;
    else delete out.outputs;
    const mirror: Record<string, unknown> = {};
    if (dvr !== 'proxy') mirror.dvr = dvr;
    if (!epg) mirror.epg = false;
    if (!meta) mirror.meta = false;
    if (!preview) mirror.preview = false;
    if (Object.keys(mirror).length > 0) out.mirror = mirror;
    else delete out.mirror;
    if (enabled) delete out.enabled;
    else out.enabled = false;
    return out;
  }

  function submit() {
    attempted = true;
    if (problem) return;
    onsubmit(build());
  }

  const toggle = (list: string[], v: string, on: boolean) => (on ? [...list, v] : list.filter((x) => x !== v));
</script>

<Drawer title={existing ? `Mirror rule ${entry?.id}` : 'Add a mirror rule'} subtitle="Take over whole servers: every stream they offer becomes a stream here, read-only." bind:open width={520}>
  <form class="ld-form" onsubmit={(e) => (e.preventDefault(), submit())}>
    <div class="ld-field">
      <label class="ld-label" for="{uid}-id">Name</label>
      <input id="{uid}-id" class="field mono" autocomplete="off" spellcheck="false" disabled={existing} bind:value={id} aria-invalid={attempted && !!idError} placeholder="all-of-origin" />
      {#if attempted && idError}<p class="ld-err">{idError}</p>{:else}<p class="ld-hint">Shown as the reason of every stream the rule derives.</p>{/if}
    </div>

    <fieldset class="ld-field" style="border:0;padding:0;margin:0">
      <legend class="ld-label">Take the streams of</legend>
      {#if upstreams.length === 0}
        <p class="ld-hint">This server has no upstream yet. Add one first.</p>
      {:else}
        <div class="ld-checks">
          {#each upstreams as u (u)}
            <label class="ld-check"><input type="checkbox" checked={from.includes(u)} onchange={(e) => (from = toggle(from, u, e.currentTarget.checked))} /><span class="mono">{u}</span></label>
          {/each}
        </div>
        <p class="ld-hint">The first one that offers a stream is used; the others take over when it fails.</p>
      {/if}
      {#if attempted && fromError}<p class="ld-err">{fromError}</p>{/if}
    </fieldset>

    <fieldset class="ld-field" style="border:0;padding:0;margin:0">
      <legend class="ld-label">Which streams</legend>
      <label class="ld-check"><input type="radio" name="{uid}-inc" checked={includeAll} onchange={() => (includeAll = true)} /><span>Every stream they offer</span></label>
      <label class="ld-check"><input type="radio" name="{uid}-inc" checked={!includeAll} onchange={() => (includeAll = false)} /><span>Only streams matching</span></label>
    </fieldset>
    {#if !includeAll}
      <div class="ld-field">
        <label class="ld-label" for="{uid}-iids">Stream ids</label>
        <TagList bind:items={incIds} id="{uid}-iids" label="Stream ids to take" placeholder="npo1" />
        <label class="ld-label" for="{uid}-icat">Categories</label>
        <TagList bind:items={incCats} id="{uid}-icat" label="Categories to take" placeholder="news" />
        <label class="ld-label" for="{uid}-itags">Tags</label>
        <TagList bind:items={incTags} id="{uid}-itags" label="Tags to take" placeholder="hd" />
        {#if attempted && includeEmpty}<p class="ld-err">Name at least one stream, category or tag.</p>{/if}
      </div>
    {/if}

    <fieldset class="ld-field" style="border:0;padding:0;margin:0">
      <legend class="ld-label">What each derived stream offers</legend>
      <div class="ld-checks">
        {#each OUTPUTS as o (o.type)}
          <label class="ld-check"><input type="checkbox" checked={outputs.includes(o.type)} onchange={(e) => (outputs = toggle(outputs, o.type, e.currentTarget.checked))} /><span>{o.label}</span></label>
        {/each}
      </div>
    </fieldset>

    <Toggle checked={onDemand} onchange={(v) => (onDemand = v)} label="Run on demand" help="A derived stream starts at the first viewer and stops when nobody watches. Off: it always pulls from the upstream." />

    <fieldset class="ld-field" style="border:0;padding:0;margin:0">
      <legend class="ld-label">Take over from the upstream</legend>
      <div class="ld-checks">
        <label class="ld-check"><input type="checkbox" bind:checked={epg} /><span>Programme guide</span></label>
        <label class="ld-check"><input type="checkbox" bind:checked={meta} /><span>Name, description, category and tags</span></label>
        <label class="ld-check"><input type="checkbox" bind:checked={preview} /><span>Preview picture</span></label>
      </div>
      <label class="ld-label" for="{uid}-dvr">Catch-up</label>
      <select id="{uid}-dvr" class="field" bind:value={dvr}>
        <option value="proxy">Relay requests to the upstream</option>
        <option value="mirror">Keep a copy of the upstream archive</option>
        <option value="off">None</option>
      </select>
    </fieldset>

    <AdvancedSection storageKey="link-mirror" changed={(excIds.length + excCats.length + excTags.length > 0 ? 1 : 0) + (enabled ? 0 : 1)}>
      {#snippet children()}
        <div class="ld-adv">
          <div class="ld-field">
            <span class="ld-label">Leave out streams matching</span>
            <TagList bind:items={excIds} id="{uid}-eids" label="Stream ids to leave out" placeholder="Stream id" />
            <TagList bind:items={excCats} id="{uid}-ecat" label="Categories to leave out" placeholder="Category" />
            <TagList bind:items={excTags} id="{uid}-etags" label="Tags to leave out" placeholder="Tag" />
          </div>
          <div class="ld-row"><Switch checked={enabled} label="Derive streams" onchange={(v) => (enabled = v)} /> <span>Derive streams</span></div>
        </div>
      {/snippet}
    </AdvancedSection>
    <button type="submit" hidden aria-hidden="true" tabindex="-1">Save</button>
  </form>
  {#snippet footer()}
    <div class="ld-foot">
      {#if attempted && problem}<span class="ld-err" role="alert">Some fields need attention.</span>{/if}
      <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
      <button type="button" class="btn primary" disabled={busy} onclick={submit}>Save</button>
    </div>
  {/snippet}
</Drawer>
