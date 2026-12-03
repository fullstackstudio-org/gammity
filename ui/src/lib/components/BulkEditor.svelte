<script lang="ts">
  // The full editor of the bulk editor page: a list of form sections, one per kind of setting
  // (outputs, inputs, processing, ...), each with its settings behind its own disclosure. Every
  // setting shows what the streams hold now (one common value, or "mixed") and stays "Leave" until
  // you touch it: a segmented choice Leave / Set to / Reset. Only the touched settings become
  // operations (the `edit` action of POST /bulk/streams); the footer's button then shows the diff
  // per stream and the server's plan ("Review"), or, with review off (`ui.review_changes`, the
  // default), saves at once under the rule of BulkChange ("Save"). "Find a setting" narrows the
  // settings by what they are called.
  import Toggle from './Toggle.svelte';
  import { countOf } from '../bulk.svelte';
  import { typeBase } from '../ids';
  import {
    describeObserved,
    FIELDS,
    groupMissing,
    observe,
    opOf,
    SECTIONS,
    type BulkOp,
    type FieldDef,
    type FieldState,
    type SectionKey,
  } from '../bulkedit';
  import FormSection from '../form/FormSection.svelte';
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

  const yesNo = [
    { value: 'true', label: 'On' },
    { value: 'false', label: 'Off' },
  ];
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

  /** The disclosure of a section: Outputs and Inputs start open, the rest when searched or touched. */
  let opened = $state<Record<string, boolean>>(Object.fromEntries(SECTIONS.map((s) => [s.key, s.key === 'outputs' || s.key === 'inputs'])));
  const sectionsOn = $derived(SECTIONS.filter((s) => matching(s.key) > 0));
  const totalChanged = $derived(built.ops.length);

  /** What a group of fields of one kind of item would not reach: said once for the group, not per row. */
  function missing(f: FieldDef): string {
    if (!f.target) return '';
    return groupMissing(observe(config, ids, f.target, f.match, 'id'), noun(f));
  }
  /** Whether the streams hold any item the group's settings would change (no, then the rows are hidden). */
  const reachable = (f: FieldDef) => !f.target || observe(config, ids, f.target, f.match, 'id').values.length > 0;

  const groups = (section: SectionKey) => {
    const out: { name?: string; fields: FieldDef[]; note: string; reach: boolean }[] = [];
    for (const f of FIELDS.filter((x) => x.section === section && fieldShows(x))) {
      const last = out[out.length - 1];
      if (last && last.name === f.group) last.fields.push(f);
      else out.push({ name: f.group, fields: [f], note: missing(f), reach: reachable(f) });
    }
    return out;
  };
</script>

{#snippet seg(label: string, value: string, options: { value: string; label: string }[], pick: (v: string) => void)}
  <div class="seg" role="group" aria-label={label}>
    {#each options as o (o.value)}
      <button type="button" aria-pressed={value === o.value} onclick={() => pick(o.value)}>{o.label}</button>
    {/each}
  </div>
{/snippet}

{#snippet row(f: FieldDef)}
  {@const st = stateOf(f.key)}
  {@const seen = describeObserved(observe(config, ids, f.target, f.match, f.path), noun(f), false)}
  <div class="row" class:on={st.mode !== 'keep'}>
    <div class="what">
      <span class="lab" id="be-{f.key}">{f.label}</span>
      {#if seen}<span class="now">Now: {seen}</span>{/if}
      {#if f.hint}<span class="hint">{f.hint}</span>{/if}
    </div>
    <div class="how">
      {@render seg(f.label, st.mode, [{ value: 'keep', label: 'Leave' }, { value: 'set', label: 'Set to' }, ...(f.reset ? [{ value: 'unset', label: 'Reset' }] : [])], (v) => (st.mode = v as FieldState['mode']))}
      {#if st.mode === 'unset' && f.reset}<span class="hint">Goes back to: {f.reset}</span>{/if}
      {#if st.mode === 'set'}
        {#if f.kind === 'bool'}
          {@render seg(`${f.label} value`, st.value, yesNo, (v) => (st.value = v))}
        {:else if f.kind === 'select' && (f.options?.length ?? 0) <= 3}
          {@render seg(`${f.label} value`, st.value, f.options ?? [], (v) => (st.value = v))}
        {:else if f.kind === 'select'}
          <select class="field compact" aria-label="{f.label} value" bind:value={st.value}>
            <option value="">Pick…</option>
            {#each f.options ?? [] as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
          </select>
        {:else}
          <div class="unit-box">
            <input
              class="field compact"
              class:with-unit={!!f.unit}
              aria-label="{f.label} value"
              inputmode={f.kind === 'number' ? 'numeric' : undefined}
              placeholder={f.kind === 'number' ? 'A number' : 'A value'}
              bind:value={st.value}
            />
            {#if f.unit}<span class="unit" aria-hidden="true">{f.unit}</span>{/if}
          </div>
        {/if}
      {/if}
    </div>
  </div>
{/snippet}

<div class="editor">
  <div class="fs-list">
    <FormSection title="All settings" intro="Every setting shows what the streams hold now and stays on Leave until you change it.">
      <div class="fs-grid">
        <div>
          <label class="flab" for="be-find">Find a setting</label>
          <input id="be-find" class="field" type="search" placeholder="Bit rate, TOT, retention, softcam" bind:value={find} />
        </div>
      </div>
    </FormSection>

    {#each sectionsOn as s (s.key)}
      <FormSection
        title={s.label}
        intro={s.hint}
        moreLabel={`${matching(s.key)} ${matching(s.key) === 1 ? 'setting' : 'settings'}`}
        moreChanged={touched(s.key)}
        moreProblems={words.length > 0 ? 1 : 0}
        bind:moreOpen={opened[s.key]}
      >
        {#snippet children()}{/snippet}
        {#snippet more()}
          <div class="rows">
            {#each groups(s.key) as g (g.name ?? s.key)}
              <div class="grp">
                {#if g.name}<h4 class="gt">{g.name}</h4>{/if}
                {#if g.note}<p class="hint">{g.note}</p>{/if}
                {#if g.reach}{#each g.fields as f (f.key)}{@render row(f)}{/each}{/if}
              </div>
            {/each}

            {#if s.key === 'outputs'}
              {#if showFilter}
                <div class="grp">
                  <h4 class="gt">Component filter</h4>
                  <div class="row" class:on={filter.mode !== 'keep'}>
                    <div class="what">
                      <label class="lab" for="be-filter">Components an output carries</label>
                      <span class="hint">Video, audio, audio:fra, subtitle, teletext, scte35, data, eit, ca.</span>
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
                </div>
              {/if}

              {#if showAdd || showRemove}
                <div class="grp">
                  <h4 class="gt">Add or remove outputs</h4>
                  {#if showAdd}
                    <div class="row" class:on={add.on}>
                      <div class="what">
                        <span class="lab" id="be-add">Add an output to every stream</span>
                        <span class="hint">Streams that already have an output with this id are skipped.</span>
                      </div>
                      <div class="how">
                        {@render seg('Add an output to every stream', add.on ? 'add' : 'keep', [{ value: 'keep', label: 'Leave' }, { value: 'add', label: 'Add' }], (v) => (add.on = v === 'add'))}
                      </div>
                      {#if add.on}
                        <div class="sub">
                          <div class="f">
                            <span class="flab" id="be-add-type-l">Kind</span>
                            <div class="seg" role="group" aria-labelledby="be-add-type-l">
                              {#each [{ value: 'udp', label: 'UDP' }, { value: 'hls', label: 'HLS' }, { value: 'http_ts', label: 'HTTP-TS' }] as o (o.value)}
                                <button type="button" aria-pressed={add.type === o.value} onclick={() => (add.type = o.value)}>{o.label}</button>
                              {/each}
                            </div>
                          </div>
                          <div class="f">
                            <label class="flab" for="be-add-id">Output id</label>
                            <input id="be-add-id" class="field compact" placeholder="{'{stream.id}'}-hls" bind:value={add.id} oninput={() => (addIdTyped = true)} />
                          </div>
                          {#if add.type === 'udp'}
                            <div class="fs-pair">
                              <div class="f">
                                <label class="flab" for="be-add-addr">Address</label>
                                <input id="be-add-addr" class="field compact" placeholder="239.1.1.1" bind:value={add.address} />
                              </div>
                              <div class="f">
                                <label class="flab" for="be-add-port">Port</label>
                                <input id="be-add-port" class="field compact" inputmode="numeric" placeholder="5000" bind:value={add.port} />
                              </div>
                            </div>
                            <Toggle checked={add.own} onchange={(v) => (add.own = v)} label="Each stream gets its own port" help="This port, then +1 for every next stream." />
                          {:else}
                            <div class="f">
                              <label class="flab" for="be-add-path">URL path (optional)</label>
                              <input id="be-add-path" class="field compact" placeholder="/live/{'{stream.id}'}" bind:value={add.path} />
                            </div>
                          {/if}
                        </div>
                      {/if}
                    </div>
                  {/if}
                  {#if showRemove}
                    <div class="row" class:on={remove.on}>
                      <div class="what">
                        <label class="lab" for="be-remove">Remove outputs</label>
                        <span class="hint">Every output of the kind, on every stream{outputTypes.length ? ` (present: ${outputTypes.map(typeLabel).join(', ')})` : ''}.</span>
                      </div>
                      <div class="how">
                        <select id="be-remove" class="field compact" onchange={pickRemove}>
                          <option value="">Leave unchanged</option>
                          {#each outputTypes as t (t)}<option value={t}>Remove all {typeLabel(t)} outputs</option>{/each}
                        </select>
                      </div>
                    </div>
                  {/if}
                </div>
              {/if}
            {/if}

            {#if s.key === 'inputs' && showDescr}
              <div class="grp">
                <div class="row" class:on={dChoice !== 'keep'}>
                  <div class="what">
                    <label class="lab" for="be-descr">Descrambling</label>
                    <span class="hint">An input without a setting of its own follows its adapter, then the global setting.</span>
                  </div>
                  <div class="how">
                    <select id="be-descr" class="field compact" bind:value={dChoice}>
                      <option value="keep">Leave unchanged</option>
                      <option value="follow">Follow the global setting</option>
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
                      <div class="f">
                        <label class="flab" for="be-cams">Softcams, in order</label>
                        <TagList bind:items={dCams} id="be-cams" label="Softcams" options={refOptions('softcam-ids', config)} placeholder="Pick a softcam" free={false} />
                      </div>
                    </div>
                  {/if}
                </div>
              </div>
            {/if}

            {#if s.key === 'processing' && showTot}
              <div class="grp">
                <div class="row" class:on={tot.mode !== 'keep'}>
                  <div class="what">
                    <span class="lab" id="be-tot">Time offset table (TOT)</span>
                    <span class="hint">Tells receivers the local time zone. Generating one also sets the TDT to generate.</span>
                  </div>
                  <div class="how">
                    {@render seg('Time offset table (TOT)', tot.mode, [{ value: 'keep', label: 'Leave' }, { value: 'set', label: 'Generate' }, { value: 'unset', label: 'Remove' }], (v) => (tot.mode = v as typeof tot.mode))}
                  </div>
                  {#if tot.mode === 'set'}
                    <div class="sub">
                      <div class="fs-pair">
                        <div class="f">
                          <label class="flab" for="be-tot-country">Country (three letters)</label>
                          <input id="be-tot-country" class="field compact" bind:value={tot.country} />
                        </div>
                        <div class="f">
                          <label class="flab" for="be-tot-zone">Time zone</label>
                          <input id="be-tot-zone" class="field compact" placeholder="Europe/Amsterdam" bind:value={tot.timezone} />
                        </div>
                      </div>
                    </div>
                  {/if}
                </div>
              </div>
            {/if}
          </div>
        {/snippet}
      </FormSection>
    {/each}

    {#if words.length > 0 && !anyMatch}
      <p class="none" role="status">No setting matches "{find.trim()}". Try another word, or clear the search.</p>
    {/if}

    <FormSection title="Streams with nothing to change" intro="A stream that has no matching output or setting for a change is skipped, and the review says so.">
      <Toggle checked={strict} onchange={(v) => (strict = v)} label="Refuse the whole change instead" help="Nothing is saved when one stream has nothing to change." />
    </FormSection>
  </div>

  <div class="bar" role="region" aria-label="The change">
    <span class="count" aria-live="polite">
      {#if built.errors.length > 0}<span class="err" role="alert">{built.errors[0]}</span>{:else if totalChanged > 0}<strong class="num">{totalChanged}</strong> {totalChanged === 1 ? 'change' : 'changes'} to make{:else}<span class="quiet">Nothing changed yet</span>{/if}
    </span>
    <span class="sp"></span>
    {#if totalChanged > 0}<button type="button" class="btn" onclick={reset}>Clear</button>{/if}
    <button type="button" class="btn primary" disabled={disabled || built.ops.length === 0 || built.errors.length > 0} onclick={review}>
      {reviewChangesOn() ? 'Review and save' : 'Save'}
    </button>
  </div>
</div>

<style>
  .rows {
    display: flex;
    flex-direction: column;
    gap: var(--s-6);
  }
  .grp {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .gt {
    margin: 0;
    font-size: var(--t-body);
    line-height: 22px;
    font-weight: 600;
    color: var(--ink);
  }
  .row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 260px);
    gap: var(--s-2) var(--s-4);
    align-items: start;
    padding: var(--s-2) var(--s-3);
    margin: 0 calc(var(--s-3) * -1);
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
  .flab {
    display: block;
    margin-bottom: 6px;
  }
  .lab,
  .flab {
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink);
  }
  .now {
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-2);
  }
  .hint {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .how {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-2);
  }
  .how :global(select),
  .how .unit-box {
    width: 100%;
  }
  .sub {
    grid-column: 1 / -1;
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    max-width: 520px;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .unit-box {
    position: relative;
    display: flex;
    align-items: center;
  }
  .unit-box input {
    width: 100%;
  }
  .unit-box input.with-unit {
    padding-right: 64px;
  }
  .unit {
    position: absolute;
    right: 12px;
    font-size: var(--t-meta);
    color: var(--ink-3);
    pointer-events: none;
  }
  .none {
    margin: var(--s-4) 0;
    color: var(--ink-3);
    font-size: var(--t-body);
  }
  /* The save bar belongs to the page: a band at the bottom with one hairline, never floating over fields. */
  .bar {
    position: sticky;
    bottom: 0;
    z-index: 5;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-2);
    margin: var(--s-2) calc(var(--page-pad-x) * -1) -32px;
    padding: var(--s-3) var(--page-pad-x);
    border-top: 1px solid var(--line);
    background: var(--paper);
    font-size: var(--t-body);
  }
  .sp {
    flex: 1;
  }
  .quiet {
    color: var(--ink-3);
  }
  .err {
    color: var(--alarm);
  }
  @media (max-width: 640px) {
    .row {
      grid-template-columns: minmax(0, 1fr);
    }
    .bar {
      margin-inline: calc(var(--s-4) * -1);
      padding-inline: var(--s-4);
    }
  }
</style>
