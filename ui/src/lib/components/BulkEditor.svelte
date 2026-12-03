<script lang="ts">
  // The full editor of the bulk editor page: every setting shows what the streams hold now (one
  // common value, or "mixed") and stays "Leave unchanged" until you touch it. Only the touched
  // fields become operations (the `edit` action of POST /bulk/streams); "Review" then shows the
  // diff per stream and the server's plan, and nothing is written before that is confirmed. With
  // review off (`ui.review_changes`) the button is "Save" and follows the rule of BulkChange.
  // "Find a setting" narrows the fields by what they are called.
  import { countOf } from '../bulk.svelte';
  import { typeBase } from '../ids';
  import {
    describeObserved,
    FIELDS,
    observe,
    opOf,
    SECTIONS,
    type BulkOp,
    type FieldDef,
    type FieldState,
    type SectionKey,
  } from '../bulkedit';
  import { refOptions } from '../form/refs';
  import TagList from '../form/TagList.svelte';
  import { newItem } from '../form/layout';
  import { loadSchema, type SchemaModel } from '../schema';
  import { live } from '../live.svelte';
  import { reviewChangesOn } from '../directsave';

  /** The config schema: an output added in bulk starts with the defaults of its settings (task 18.7). */
  let schema = $state.raw<SchemaModel | null>(null);
  void loadSchema().then((m) => (schema = m));

  let {
    ids,
    onreview,
    disabled = false,
  }: {
    /** The streams the change is for. */
    ids: string[];
    /** No stream to change (all are left out): nothing can be reviewed. */
    disabled?: boolean;
    /** The operations to review; `onMissing` is what a stream without a match does. */
    onreview: (ops: BulkOp[], onMissing: 'skip' | 'error') => void;
  } = $props();

  const fresh = (): FieldState => ({ mode: 'keep', value: '' });
  const blank = (): Record<string, FieldState> => Object.fromEntries(FIELDS.map((f) => [f.key, fresh()]));
  let states = $state<Record<string, FieldState>>(blank());
  const stateOf = (key: string): FieldState => states[key];
  let strict = $state(false);

  // Descrambling: which inputs, and what they do.
  type Descr = 'keep' | 'follow' | 'none' | 'cam' | 'ci';
  let dScope = $state('all');
  let dChoice = $state<Descr>('keep');
  let dCams = $state<(string | number)[]>([]);

  // TOT needs a generated TDT, so the editor sets both.
  let tot = $state<{ mode: 'keep' | 'set' | 'unset'; country: string; timezone: string }>({ mode: 'keep', country: 'NLD', timezone: 'Europe/Amsterdam' });

  // Add an output to every stream, remove the outputs of a kind.
  let add = $state({ on: false, type: 'udp', id: typeBase('udp'), address: '', port: '', own: true, path: '' });
  /** Whether the id was typed: until then it follows the kind (`udp`, `hls`, `http`). */
  let addIdTyped = false;
  $effect(() => {
    const id = typeBase(add.type);
    if (!addIdTyped) add.id = id;
  });
  let remove = $state({ on: false, type: '' });

  // Component filter of the outputs of a kind.
  let filter = $state<{ mode: 'keep' | 'drop' | 'only' | 'none'; scope: string; components: string }>({ mode: 'keep', scope: 'all', components: '' });

  const config = $derived(live.configRaw);
  const streams = $derived(((config as { streams?: Record<string, unknown>[] } | null)?.streams ?? []).filter((s) => ids.includes(String(s.id))));
  const outputTypes = $derived([...new Set(streams.flatMap((s) => ((s.outputs ?? []) as { type: string }[]).map((o) => o.type)))].sort());
  const inputTypes = $derived([...new Set(streams.flatMap((s) => ((s.inputs ?? []) as { type: string }[]).map((i) => i.type)))].sort());
  const typeLabel = (t: string) => t.replace('_', '-').toUpperCase();

  const noun = (f: FieldDef) => (f.target === 'outputs' ? `${typeLabel(String(f.match?.type ?? ''))} output` : f.target === 'inputs' ? 'input' : 'value');

  // ---- the operations --------------------------------------------------------------------

  const built = $derived.by(() => {
    const ops: BulkOp[] = [];
    const errors: string[] = [];
    for (const f of FIELDS) {
      const r = opOf(f, stateOf(f.key));
      if (r.op) ops.push(r.op);
      if (r.error) errors.push(r.error);
    }
    const match = dScope === 'all' ? undefined : { type: dScope };
    const dBase = { target: 'inputs' as const, ...(match ? { match } : {}), path: 'descramble' };
    if (dChoice === 'follow') ops.push({ op: 'unset', ...dBase });
    else if (dChoice === 'none') ops.push({ op: 'set', ...dBase, value: { type: 'none' } });
    else if (dChoice === 'ci') ops.push({ op: 'set', ...dBase, value: { type: 'ci' } });
    else if (dChoice === 'cam') {
      if (dCams.length === 0) errors.push('Descrambling: pick at least one softcam');
      else ops.push({ op: 'set', ...dBase, value: { type: 'cam', cams: dCams.map(String) } });
    }
    if (tot.mode === 'set') {
      if (!/^[A-Z]{3}$/.test(tot.country.trim())) errors.push('TOT: the country is three capital letters (NLD)');
      else {
        ops.push({ op: 'set', path: 'processing.psi.tdt', value: 'generate' });
        ops.push({ op: 'set', path: 'processing.psi.tot', value: { country: tot.country.trim(), ...(tot.timezone.trim() ? { timezone: tot.timezone.trim() } : {}) } });
      }
    } else if (tot.mode === 'unset') ops.push({ op: 'unset', path: 'processing.psi.tot' });
    if (filter.mode !== 'keep') {
      const m = filter.scope === 'all' ? undefined : { type: filter.scope };
      const base = { target: 'outputs' as const, ...(m ? { match: m } : {}), path: 'filter' };
      const list = filter.components.split(/[,\s]+/).filter(Boolean);
      if (filter.mode === 'none') ops.push({ op: 'unset', ...base });
      else if (list.length === 0) errors.push('Component filter: name at least one component (video, audio, teletext)');
      else ops.push({ op: 'set', ...base, value: filter.mode === 'drop' ? { drop: list } : { keep: list } });
    }
    if (remove.on) {
      if (!remove.type) errors.push('Remove outputs: pick a kind');
      else ops.push({ op: 'remove', target: 'outputs', match: { type: remove.type } });
    }
    if (add.on) {
      const item: Record<string, unknown> = { type: add.type, id: add.id.trim() };
      if (!add.id.trim()) errors.push('Add output: give it an id');
      if (add.type === 'udp') {
        const port = Number(add.port);
        if (!add.address.trim() || !Number.isInteger(port)) errors.push('Add output: a UDP output needs an address and a port');
        item.address = add.address.trim();
        item.port = add.own ? `{${port}+n}` : port;
      } else if (add.path.trim()) item.path = add.path.trim();
      const outputNode = schema?.def('Output');
      ops.push({ op: 'add', target: 'outputs', value: schema && outputNode ? newItem(schema, outputNode, add.type, [], item) : item });
    }
    return { ops, errors };
  });

  const touched = (section: SectionKey) =>
    FIELDS.filter((f) => f.section === section && stateOf(f.key).mode !== 'keep').length +
    (section === 'inputs' && dChoice !== 'keep' ? 1 : 0) +
    (section === 'processing' && tot.mode !== 'keep' ? 1 : 0) +
    (section === 'outputs' ? Number(filter.mode !== 'keep') + Number(remove.on) + Number(add.on) : 0);

  function pickRemove(e: Event) {
    remove.type = (e.currentTarget as HTMLSelectElement).value;
    remove.on = remove.type !== '';
  }

  function review() {
    onreview(built.ops, strict ? 'error' : 'skip');
  }

  function reset() {
    states = blank();
    dChoice = 'keep';
    dCams = [];
    tot.mode = 'keep';
    add.on = false;
    remove.on = false;
    filter.mode = 'keep';
  }

  // ---- find a setting ----------------------------------------------------------------------

  let find = $state('');
  const words = $derived(find.toLowerCase().split(/\s+/).filter(Boolean));
  /** Whether a setting with this text (label, group, hint, name in the config) is shown. */
  const shows = (...parts: (string | undefined)[]) => {
    if (words.length === 0) return true;
    const hay = parts.filter(Boolean).join(' ').toLowerCase();
    return words.every((w) => hay.includes(w));
  };
  const fieldShows = (f: FieldDef) => shows(f.label, f.group, f.hint, f.path, f.unit, sectionLabel(f.section), f.reset);
  const sectionLabel = (key: SectionKey) => SECTIONS.find((s) => s.key === key)?.label;

  const OUTPUT_EXTRAS = { filter: ['component filter', 'components an output carries', 'teletext audio video drop keep'], add: ['add an output', 'every stream', 'udp hls http'], remove: ['remove outputs'] };
  const showFilter = $derived(shows('Outputs', ...OUTPUT_EXTRAS.filter));
  const showAdd = $derived(shows('Outputs', ...OUTPUT_EXTRAS.add));
  const showRemove = $derived(shows('Outputs', ...OUTPUT_EXTRAS.remove));
  const showDescr = $derived(shows('Inputs & CAS', 'descrambling', 'softcam', 'ci module', 'cam', 'scrambled'));
  const showTot = $derived(shows('Processing', 'TOT', 'time offset table', 'TDT', 'time zone'));

  /** How many settings of a section match the search (a section without any is hidden). */
  const matching = (section: SectionKey) =>
    FIELDS.filter((f) => f.section === section && fieldShows(f)).length +
    (section === 'outputs' ? Number(showFilter) + Number(showAdd) + Number(showRemove) : 0) +
    (section === 'inputs' ? Number(showDescr) : 0) +
    (section === 'processing' ? Number(showTot) : 0);
  const anyMatch = $derived(SECTIONS.some((s) => matching(s.key) > 0));

  const groups = (section: SectionKey) => {
    const out: { name?: string; fields: FieldDef[] }[] = [];
    for (const f of FIELDS.filter((x) => x.section === section && fieldShows(x))) {
      const last = out[out.length - 1];
      if (last && last.name === f.group) last.fields.push(f);
      else out.push({ name: f.group, fields: [f] });
    }
    return out;
  };
</script>

{#snippet row(f: FieldDef)}
  {@const st = stateOf(f.key)}
  {@const seen = describeObserved(observe(config, ids, f.target, f.match, f.path), noun(f))}
  <div class="row" class:on={st.mode !== 'keep'}>
    <div class="what">
      <label class="t-label" for="be-{f.key}">{f.label}{f.unit ? ` (${f.unit})` : ''}</label>
      <span class="now t-small">{seen}</span>
      {#if f.hint}<span class="t-small hint">{f.hint}</span>{/if}
    </div>
    <div class="how">
      <select id="be-{f.key}" class="field compact" bind:value={st.mode}>
        <option value="keep">Leave unchanged</option>
        <option value="set">Set to…</option>
        {#if f.reset}<option value="unset">{f.reset}</option>{/if}
      </select>
      {#if st.mode === 'set'}
        {#if f.kind === 'bool'}
          <select class="field compact" aria-label="{f.label} value" bind:value={st.value}>
            <option value="">Pick…</option>
            <option value="true">On</option>
            <option value="false">Off</option>
          </select>
        {:else if f.kind === 'select'}
          <select class="field compact" aria-label="{f.label} value" bind:value={st.value}>
            <option value="">Pick…</option>
            {#each f.options ?? [] as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
          </select>
        {:else}
          <input class="field compact" aria-label="{f.label} value" inputmode={f.kind === 'number' ? 'numeric' : undefined} placeholder={f.kind === 'number' ? 'a number' : 'a value'} bind:value={st.value} />
        {/if}
      {/if}
    </div>
  </div>
{/snippet}

<div class="editor">
  <div class="find">
    <label class="t-label" for="be-find">Find a setting</label>
    <input id="be-find" class="field" type="search" placeholder="bit rate, TOT, retention, softcam" bind:value={find} />
  </div>

  {#each SECTIONS as s (s.key)}
    {#if matching(s.key) > 0}
    <details class="sect" open={words.length > 0 || s.key === 'outputs' || s.key === 'inputs'}>
      <summary>
        <span class="name">{s.label}</span>
        {#if touched(s.key) > 0}<span class="cnt num" aria-label="{touched(s.key)} changes">{touched(s.key)}</span>{/if}
      </summary>
      <p class="t-small lead">{s.hint}</p>

      {#each groups(s.key) as g (g.name ?? s.key)}
        {#if g.name}<h3 class="t-label grp">{g.name}</h3>{/if}
        {#each g.fields as f (f.key)}{@render row(f)}{/each}
      {/each}

      {#if s.key === 'outputs'}
        {#if showFilter}
        <h3 class="t-label grp">Component filter</h3>
        <div class="row" class:on={filter.mode !== 'keep'}>
          <div class="what">
            <label class="t-label" for="be-filter">Components an output carries</label>
            <span class="t-small hint">Components: video, audio, audio:fra, subtitle, teletext, scte35, data, eit, ca</span>
          </div>
          <div class="how">
            <select id="be-filter" class="field compact" bind:value={filter.mode}>
              <option value="keep">Leave unchanged</option>
              <option value="drop">Drop these components</option>
              <option value="only">Keep only these components</option>
              <option value="none">Remove the filter</option>
            </select>
            {#if filter.mode !== 'keep'}
              <select class="field compact" aria-label="Filter outputs of" bind:value={filter.scope}>
                <option value="all">All outputs</option>
                {#each outputTypes as t (t)}<option value={t}>{typeLabel(t)} outputs</option>{/each}
              </select>
            {/if}
            {#if filter.mode === 'drop' || filter.mode === 'only'}
              <input class="field compact" aria-label="Components" placeholder="teletext, audio:fra" bind:value={filter.components} />
            {/if}
          </div>
        </div>
        {/if}

        {#if showAdd || showRemove}<h3 class="t-label grp">Add or remove outputs</h3>{/if}
        {#if showAdd}
        <div class="row" class:on={add.on}>
          <div class="what">
            <label class="t-label" for="be-add">Add an output to every stream</label>
            <span class="t-small hint">Streams that already have an output with this id are skipped.</span>
          </div>
          <div class="how">
            <select id="be-add" class="field compact" onchange={(e) => (add.on = (e.currentTarget as HTMLSelectElement).value === 'add')}>
              <option value="">Leave unchanged</option>
              <option value="add">Add an output…</option>
            </select>
          </div>
          {#if add.on}
            <div class="sub">
              <label class="t-label" for="be-add-type">Kind</label>
              <select id="be-add-type" class="field compact" bind:value={add.type}>
                <option value="udp">UDP</option>
                <option value="hls">HLS</option>
                <option value="http_ts">HTTP-TS</option>
              </select>
              <label class="t-label" for="be-add-id">Output id</label>
              <input id="be-add-id" class="field compact" placeholder="{'{stream.id}'}-hls" bind:value={add.id} oninput={() => (addIdTyped = true)} />
              {#if add.type === 'udp'}
                <label class="t-label" for="be-add-addr">Address</label>
                <input id="be-add-addr" class="field compact" placeholder="239.1.1.1" bind:value={add.address} />
                <label class="t-label" for="be-add-port">Port</label>
                <input id="be-add-port" class="field compact" inputmode="numeric" placeholder="5000" bind:value={add.port} />
                <label class="check"><input type="checkbox" bind:checked={add.own} /> Each stream gets its own port (this port, then +1 for every next stream)</label>
              {:else}
                <label class="t-label" for="be-add-path">URL path (optional)</label>
                <input id="be-add-path" class="field compact" placeholder="/live/{'{stream.id}'}" bind:value={add.path} />
              {/if}
            </div>
          {/if}
        </div>
        {/if}
        {#if showRemove}
        <div class="row" class:on={remove.on}>
          <div class="what">
            <label class="t-label" for="be-remove">Remove outputs</label>
            <span class="t-small hint">Every output of the kind, on every stream{outputTypes.length ? ` (present: ${outputTypes.map(typeLabel).join(', ')})` : ''}.</span>
          </div>
          <div class="how">
            <select id="be-remove" class="field compact" onchange={pickRemove}>
              <option value="">Leave unchanged</option>
              {#each outputTypes as t (t)}<option value={t}>Remove all {typeLabel(t)} outputs</option>{/each}
            </select>
          </div>
        </div>
        {/if}
      {/if}

      {#if s.key === 'inputs' && showDescr}
        <div class="row" class:on={dChoice !== 'keep'}>
          <div class="what">
            <label class="t-label" for="be-descr">Descrambling</label>
            <span class="t-small hint">Without a setting of its own an input follows its adapter, then the global setting.</span>
          </div>
          <div class="how">
            <select id="be-descr" class="field compact" bind:value={dChoice}>
              <option value="keep">Leave unchanged</option>
              <option value="follow">Follow global setting</option>
              <option value="none">No descrambling</option>
              <option value="cam">Softcam…</option>
              <option value="ci">CI module</option>
            </select>
            {#if dChoice !== 'keep'}
              <select class="field compact" aria-label="Descramble inputs of" bind:value={dScope}>
                <option value="all">All inputs</option>
                {#each inputTypes as t (t)}<option value={t}>{typeLabel(t)} inputs</option>{/each}
              </select>
            {/if}
          </div>
          {#if dChoice === 'cam'}
            <div class="sub">
              <label class="t-label" for="be-cams">Softcams, in order</label>
              <TagList bind:items={dCams} id="be-cams" label="Softcams" options={refOptions('softcam-ids', config)} placeholder="Pick a softcam" free={false} />
            </div>
          {/if}
        </div>
      {/if}

      {#if s.key === 'processing' && showTot}
        <div class="row" class:on={tot.mode !== 'keep'}>
          <div class="what">
            <label class="t-label" for="be-tot">TOT (time offset table)</label>
            <span class="t-small hint">Setting a TOT also sets the TDT to generate.</span>
          </div>
          <div class="how">
            <select id="be-tot" class="field compact" bind:value={tot.mode}>
              <option value="keep">Leave unchanged</option>
              <option value="set">Generate a TOT…</option>
              <option value="unset">Remove the TOT</option>
            </select>
          </div>
          {#if tot.mode === 'set'}
            <div class="sub">
              <label class="t-label" for="be-tot-country">Country (three letters)</label>
              <input id="be-tot-country" class="field compact" bind:value={tot.country} />
              <label class="t-label" for="be-tot-zone">Time zone</label>
              <input id="be-tot-zone" class="field compact" placeholder="Europe/Amsterdam" bind:value={tot.timezone} />
            </div>
          {/if}
        </div>
      {/if}
    </details>
    {/if}
  {/each}
  {#if words.length > 0 && !anyMatch}
    <p class="t-small none" role="status">No setting matches "{find.trim()}". Try another word, or clear the search.</p>
  {/if}

  <label class="check strict"><input type="checkbox" bind:checked={strict} /> Refuse the whole change when a stream has nothing to change for an operation (default: skip it and say so)</label>

  <div class="bar">
    {#if built.errors.length > 0}<p class="err t-small" role="alert">{built.errors[0]}</p>{/if}
    <button type="button" class="btn" onclick={reset}>Reset</button>
    <button type="button" class="btn primary" disabled={disabled || built.ops.length === 0 || built.errors.length > 0} onclick={review}>
      {reviewChangesOn() ? 'Review' : 'Save'} {built.ops.length === 0 ? '' : countOf(built.ops.length, 'operation')}
    </button>
  </div>
</div>

<style>
  .sect {
    border-bottom: 1px solid var(--line);
    padding: var(--s-2) 0 var(--s-3);
  }
  summary {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    cursor: pointer;
    padding: var(--s-2) 0;
    font-weight: 600;
  }
  .cnt {
    min-width: 20px;
    padding: 0 6px;
    border-radius: 10px;
    background: var(--navy);
    color: var(--paper);
    font-size: 12px;
    text-align: center;
  }
  .lead {
    margin: 0 0 var(--s-2);
    color: var(--ink-3);
  }
  .grp {
    margin: var(--s-3) 0 var(--s-1);
  }
  .row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    gap: var(--s-2) var(--s-3);
    align-items: start;
    padding: var(--s-2) var(--s-2);
    border-radius: var(--r-control);
  }
  .row.on {
    background: var(--navy-tint);
  }
  .what {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .now {
    color: var(--ink-2);
  }
  .hint {
    color: var(--ink-3);
  }
  .how {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2);
    justify-content: flex-end;
    max-width: 360px;
  }
  .sub {
    grid-column: 1 / -1;
    display: grid;
    grid-template-columns: 150px minmax(0, 1fr);
    gap: var(--s-2) var(--s-3);
    align-items: center;
  }
  .sub .check {
    grid-column: 2;
  }
  .check {
    display: flex;
    gap: var(--s-2);
    align-items: flex-start;
    font-size: var(--t-meta);
  }
  .strict {
    margin: var(--s-3) 0 0;
  }
  .find {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    max-width: 420px;
    margin-bottom: var(--s-3);
  }
  .none {
    color: var(--ink-3);
  }
  .bar {
    position: sticky;
    bottom: 0;
    display: flex;
    gap: var(--s-2);
    align-items: center;
    justify-content: flex-end;
    margin-top: var(--s-3);
    padding: var(--s-3) 0;
    background: var(--paper);
    border-top: 1px solid var(--line);
  }
  .err {
    margin: 0 auto 0 0;
    color: var(--alarm);
  }
</style>
