<script lang="ts">
  // The page `#/streams/+new` (and `+new/<id>` for Duplicate): four steps, Source, Outputs, Name &
  // guide and Review. It builds a stream in the draft of an edit session and writes nothing until
  // "Create stream" on the last step. With `ui.review_changes` on that opens the review dialog (the
  // diff of the new stream and what it does to the running channels); off, it saves at once, like
  // every other page, and lands on the new stream. Opened from "New stream", from a scanned DVB
  // service or a catalogue row (the sources are handed over, the page starts at Outputs) and from
  // Duplicate (a copy, starts at the name).
  //
  // The steps are history entries: the browser's Back goes to the previous step, and from the first
  // one it leaves the page (asking first when something was entered).
  import { onMount, untrack } from 'svelte';
  import type { AdapterServicesInfo } from '../../lib/api-types';
  import { api } from '../../lib/api';
  import { followLabel } from '../../lib/descramble';
  import { describeValue } from '../../lib/fallback';
  import { EditSession } from '../../lib/editsession.svelte';
  import { streamKind } from '../../lib/editkinds';
  import Autocomplete from '../../lib/form/Autocomplete.svelte';
  import Field from '../../lib/form/Field.svelte';
  import FormScope from '../../lib/form/FormScope.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import { newItem, nextItemId, nextOutputId, refusedTypes } from '../../lib/form/layout';
  import { live } from '../../lib/live.svelte';
  import { describePath } from '../../lib/pathlabel';
  import { playUrls } from '../../lib/playurls';
  import type { InputConfig } from '../../lib/prefill';
  import { router } from '../../lib/router.svelte';
  import type { Node } from '../../lib/schema';
  import { describeItem, typeWord, variantProps } from '../../lib/streamkeys';
  import { clone } from '../../lib/streamedit';
  import DiffView from '../../lib/components/DiffView.svelte';
  import EpgChannelField from '../../lib/components/EpgChannelField.svelte';
  import ItemEditor from '../../lib/components/ItemEditor.svelte';
  import QuickSaveDialogs from '../../lib/components/QuickSaveDialogs.svelte';
  import ReviewDialog from '../../lib/components/ReviewDialog.svelte';
  import Toggle from '../../lib/components/Toggle.svelte';
  import SourceStep, { type Kind } from '../../lib/components/SourceStep.svelte';
  import WizardSteps from '../../lib/components/WizardSteps.svelte';

  type Obj = Record<string, unknown>;

  let { from = null }: { from?: string | null } = $props();

  // svelte-ignore state_referenced_locally
  const s = new EditSession(streamKind, 'new', null, from);

  const HERE = '#/streams/+new';
  const steps = [
    { key: 'source', title: 'Source' },
    { key: 'outputs', title: 'Outputs' },
    { key: 'name', title: 'Name & guide' },
    { key: 'review', title: 'Review' },
  ];
  const last = steps.length - 1;

  let step = $state(0);
  s.goTab = (tab) => enter(tab === 'inputs' ? 0 : tab === 'outputs' ? 1 : 2, false);
  $effect(() => s.syncCtx());

  // ---- the steps in the browser history ------------------------------------------------------

  /** How many steps were pushed on top of the entry the page was opened at. */
  let depth = 0;
  let initialStep = 0;
  function enter(n: number, push: boolean) {
    const nextDepth = push ? depth + 1 : depth;
    const state = { nsStep: n, nsDepth: nextDepth };
    if (push) window.history.pushState(state, '', window.location.href);
    else window.history.replaceState(state, '', window.location.href);
    depth = nextDepth;
    step = n;
  }
  function onpop(e: PopStateEvent) {
    // Leaving the page is the router's business (and its guard's).
    if (!window.location.hash.startsWith(HERE)) return;
    const st = e.state as { nsStep?: number; nsDepth?: number } | null;
    step = st?.nsStep ?? initialStep;
    depth = st?.nsDepth ?? 0;
  }
  function back() {
    if (((window.history.state as { nsDepth?: number } | null)?.nsDepth ?? 0) > 0) window.history.back();
    else enter(Math.max(0, step - 1), false);
  }
  function next() {
    if (!canNext(step)) return;
    if (step === last) s.review();
    else enter(step + 1, true);
  }
  function cancel() {
    window.location.hash = '#/streams';
  }

  // ---- the source (step 1) -------------------------------------------------------------------

  let kind = $state<Kind | undefined>(undefined);
  let picked = $state<InputConfig | null>(null);
  let backupKind = $state<Kind | undefined>(undefined);
  let backupPicked = $state<InputConfig | null>(null);
  let changing = $state(false);
  let addingBackup = $state(false);

  const inputs = $derived((s.draft?.inputs ?? []) as Obj[]);
  /**
   * The page was opened with a source (a scanned service, a copy): the step shows it with a way to
   * change it. Without one the cards stay on screen for the whole step, so typing an address is
   * never interrupted by it turning into a summary. `null` until the stream is read.
   */
  let started = $state<boolean | null>(null);
  const showPicker = $derived(started === false || changing);

  // Inputs are numbered like on the Inputs tab: nobody types an id.
  $effect(() => {
    const p = picked;
    if (!p) return;
    untrack(() => {
      const next = { ...(clone(p) as Obj), id: nextItemId([]) };
      s.draft.inputs = [next, ...(inputs.slice(1) as Obj[])];
      scrambled = false;
    });
  });
  $effect(() => {
    const b = backupPicked;
    if (!b) return;
    untrack(() => {
      const next = { ...(clone(b) as Obj), id: nextItemId([String(inputs[0]?.id)]) };
      s.draft.inputs = [inputs[0], next].filter(Boolean);
    });
  });
  /** "Skip, add a source later": the stream is created without inputs (it shows its fallback or stays off air). */
  function skipSource() {
    picked = null;
    kind = undefined;
    backupPicked = null;
    backupKind = undefined;
    addingBackup = false;
    changing = false;
    started = false;
    s.draft.inputs = [];
    enter(1, true);
  }
  /** The fallback the new stream gets: its own `backup.fallback`, else the server default. */
  const fallbackNow = $derived.by(() => {
    const own = (s.draft?.backup as { fallback?: unknown } | null | undefined)?.fallback;
    const global = (live.configRaw as { settings?: { failover?: { fallback?: unknown } } } | null)?.settings?.failover?.fallback;
    const v = own !== undefined && own !== null ? own : global;
    const what = describeValue(v, (id) => live.streams.find((r) => r.id === id)?.name ?? id);
    return what === 'none' ? null : what;
  });
  function dropBackup() {
    backupPicked = null;
    backupKind = undefined;
    addingBackup = false;
    s.draft.inputs = inputs.slice(0, 1);
  }

  /** The service of a DVB source is scrambled: the descrambling choice shows (it follows the global setting by default). */
  let scrambled = $state(false);
  const first = $derived(inputs[0]);
  $effect(() => {
    const input = first;
    if (!input || input.type !== 'dvb' || typeof input.adapter !== 'string') {
      scrambled = false;
      return;
    }
    const adapter = input.adapter;
    const pnr = input.pnr;
    let alive = true;
    void api
      .get<AdapterServicesInfo>(`/adapters/${encodeURIComponent(adapter)}/services`)
      .then((info) => alive && (scrambled = info.services.some((x) => x.pnr === pnr && x.scrambled)))
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  });
  const inputNode = $derived(s.ctx && s.props.inputs ? (s.ctx.model.shape(s.props.inputs).item as Node) : undefined);
  const descrambleNode = $derived(s.ctx && inputNode ? variantProps(s.ctx.model, inputNode, String(first?.type ?? 'dvb')).props.descramble : undefined);
  const showDescramble = $derived(!!descrambleNode && (scrambled || first?.descramble != null));

  // ---- the outputs (step 2) ------------------------------------------------------------------

  const PROTOCOLS = [
    { type: 'http_ts', label: 'HTTP-TS', note: 'MPEG-TS over HTTP, for players and other servers' },
    { type: 'hls', label: 'HLS', note: 'Playlist and segments for browsers and phones' },
    { type: 'dash', label: 'DASH', note: 'Manifest and segments' },
    { type: 'udp', label: 'UDP multicast', note: 'Raw transport stream to an address on the network' },
    { type: 'srt', label: 'SRT listener', note: 'Receivers connect to a port of this server' },
    { type: 'rist', label: 'RIST listener', note: 'Receivers connect to a port of this server' },
    { type: 'rtmp', label: 'RTMP push', note: 'Publishes to an RTMP server' },
  ];

  const outputs = $derived((s.draft?.outputs ?? []) as Obj[]);
  const outputNode = $derived(s.ctx && s.props.outputs ? (s.ctx.model.shape(s.props.outputs).item as Node) : undefined);
  const indexOf = (type: string) => outputs.findIndex((o) => o.type === type);

  /** Addresses of the UDP outputs and ports of the SRT listeners in the running config, to suggest a free one. */
  function usedOutputs(kind: 'udp' | 'srt' | 'rist'): { address: string; port: number }[] {
    const out: { address: string; port: number }[] = [];
    for (const st of Object.values(live.streamConfig)) {
      for (const o of st.outputs ?? []) if (o.type === kind) out.push({ address: String(o.address ?? ''), port: Number(o.port ?? 0) });
    }
    return out;
  }
  function suggest(kind: 'udp' | 'srt' | 'rist'): Obj {
    const used = usedOutputs(kind);
    if (kind === 'srt') {
      let port = 9000;
      while (used.some((u) => u.port === port) || outputs.some((o) => o.type === 'srt' && o.port === port)) port += 1;
      return { mode: 'listener', port };
    }
    if (kind === 'rist') {
      // An even port: the simple profile needs one, and the others do no harm with it.
      let port = 8000;
      while (used.some((u) => u.port === port) || outputs.some((o) => o.type === 'rist' && o.port === port)) port += 2;
      return { mode: 'listener', port };
    }
    for (let n = 10; n < 250; n += 1) {
      const address = `239.255.0.${n}`;
      if (!used.some((u) => u.address === address) && !outputs.some((o) => o.type === 'udp' && o.address === address)) return { address, port: 1234 };
    }
    return { address: '239.255.1.10', port: 1234 };
  }
  function addOutput(type: string) {
    if (!s.ctx || !outputNode) return;
    const taken = outputs.map((o) => String(o.id ?? ''));
    const item = newItem(s.ctx.model, outputNode, type, taken);
    item.id = nextOutputId(taken);
    if (type === 'udp' || type === 'srt' || type === 'rist') Object.assign(item, suggest(type));
    if (type === 'rtmp') item.mode = 'push';
    s.draft.outputs = [...outputs, item];
  }
  function toggleOutput(type: string, on: boolean) {
    if (on && indexOf(type) < 0) addOutput(type);
    if (!on) s.draft.outputs = outputs.filter((o) => o.type !== type);
  }
  /** Another stream already sends to the same multicast address and port. */
  const clash = (o: Obj) => o.type === 'udp' && usedOutputs('udp').some((u) => u.address === o.address && u.port === o.port);

  // ---- name & guide (step 3) -------------------------------------------------------------------

  const categories = $derived([...new Set(live.streams.map((r) => r.category).filter((c): c is string => !!c))].sort());
  const categoryChoices = (q: string) => categories.filter((c) => c.toLowerCase().includes(q.toLowerCase())).map((value) => ({ value }));
  const idTaken = $derived(typeof s.draft?.id === 'string' && s.draft.id !== '' && (streamKind.takenIds?.() ?? []).includes(s.draft.id));
  const onDemand = $derived(Boolean(s.draft?.on_demand));

  // ---- review (step 4) -------------------------------------------------------------------------

  let showConfig = $state(false);
  const urls = $derived(
    s.loaded && s.mine.id
      ? playUrls({ id: String(s.mine.id), inputs: [], outputs: (s.mine.outputs ?? []) as { id: string; type: string }[] }, live.configRaw, {
          protocol: window.location.protocol,
          hostname: window.location.hostname,
          port: window.location.port,
        })
      : [],
  );

  // ---- leaving -----------------------------------------------------------------------------------

  const canNext = (i: number) => {
    if (!s.loaded || s.saving) return false;
    if (i === 0) return showPicker ? picked !== null : inputs.length > 0;
    if (i === 2) return typeof s.draft.id === 'string' && s.draft.id.trim() !== '' && !idTaken;
    return true;
  };
  const ok = $derived(canNext(step));
  /** Why Next is off, in words, shown next to the button; empty while it is on or while the page is busy. */
  const whyNot = $derived.by((): string => {
    if (ok || !s.loaded || s.saving) return '';
    if (step === 0) return kind === undefined ? 'Choose a kind of source to go on, or skip it.' : 'Fill in the fields marked * to go on, or skip it.';
    if (step === 2) return typeof s.draft.id === 'string' && s.draft.id.trim() !== '' ? 'This ID is already taken. Pick another one.' : 'Give the stream an ID to go on.';
    return '';
  });

  /** What the page started with; anything else is data the operator entered. */
  let baseline = '';
  const entered = $derived(s.loaded && s.dirty && JSON.stringify(s.mine) !== baseline);

  onMount(() => {
    void (async () => {
      await s.load();
      if (!s.loaded) return;
      started = (s.draft.inputs as Obj[]).length > 0;
      // The review shows the whole stream as new, not as a change to the starting point.
      s.baseObj = {};
      if (!from && (s.draft.outputs as Obj[]).length === 0) {
        addOutput('http_ts');
        addOutput('hls');
      }
      initialStep = from ? 2 : inputs.length > 0 ? 1 : 0;
      enter(initialStep, false);
      baseline = JSON.stringify(s.mine);
    })();
    const warn = (e: BeforeUnloadEvent) => {
      if (entered) e.preventDefault();
    };
    window.addEventListener('beforeunload', warn);
    window.addEventListener('popstate', onpop);
    const unguard = router.guardLeave((to) => !entered || to.startsWith(HERE) || window.confirm('Discard what you entered?'));
    return () => {
      window.removeEventListener('beforeunload', warn);
      window.removeEventListener('popstate', onpop);
      unguard();
    };
  });

  // Messages sit above the bar instead of covering its buttons.
  $effect(() => {
    if (!s.loaded) return;
    document.documentElement.style.setProperty('--toast-bottom', '84px');
    return () => document.documentElement.style.removeProperty('--toast-bottom');
  });
</script>

{#if s.failure}
  <p class="fail" role="alert">Could not open the page: {s.failure}</p>
{:else if s.ctx && s.loaded}
  {#key s.ctx}
    <FormScope ctx={s.ctx}>
      <WizardSteps {steps} {step} />

      <!-- Every step stays in the page (hidden unless it is the current one), so what was typed in
           the source form and the outputs is still there after Back. -->
      <div class="step" hidden={step !== 0}>
        {#if showPicker}
          <SourceStep bind:kind bind:value={picked} takenIds={[]} />
          {#if changing}<button type="button" class="link" onclick={() => ((changing = false), (picked = null), (kind = undefined))}>Keep the current source</button>{/if}
          <button type="button" class="link skip" onclick={skipSource}>Skip — add a source later</button>
        {:else if started}
          <div class="chosen sunk">
            <div>
              <span class="t-label">Source</span>
              <p class="what"><b>{typeWord(String(first?.type))}</b> <span class="mono">{describeItem(first)}</span></p>
            </div>
            <button type="button" class="btn" onclick={() => ((changing = true), (picked = null), (kind = undefined))}>Change source</button>
          </div>
        {/if}

        {#if showDescramble && descrambleNode}
          <div class="desc" data-setting="descramble">
            <p class="t-meta">This service is scrambled.</p>
            <Field
              node={descrambleNode}
              bind:value={first.descramble}
              path="inputs[0].descramble"
              label="Descrambling"
              exclude={refusedTypes('inputs[0]', 'descramble', first)}
              follow={followLabel(live.configRaw, first)}
            />
          </div>
        {/if}

        {#if inputs.length > 1}
          <div class="chosen sunk">
            <div>
              <span class="t-label">Backup source</span>
              <p class="what"><b>{typeWord(String(inputs[1].type))}</b> <span class="mono">{describeItem(inputs[1])}</span></p>
            </div>
            <button type="button" class="btn" onclick={dropBackup}>Remove</button>
          </div>
        {:else if addingBackup}
          <div class="backup sunk">
            <span class="t-label">Backup source (used when the first one fails)</span>
            <SourceStep bind:kind={backupKind} bind:value={backupPicked} takenIds={[String(first?.id ?? '')]} />
            <button type="button" class="link" onclick={dropBackup}>No backup</button>
          </div>
        {:else if first}
          <button type="button" class="link" onclick={() => (addingBackup = true)}>+ Add backup source</button>
        {/if}
      </div>

      <div class="step" hidden={step !== 1}>
        <FormSection title="Outputs" intro="Where the stream is delivered. Switch on the ones you want; each shows its key fields, and its own More options.">
          <div class="protos">
            {#each PROTOCOLS as p (p.type)}
              {@const at = indexOf(p.type)}
              <Toggle checked={at >= 0} label={p.label} help={p.note} onchange={(on) => toggleOutput(p.type, on)}>
                {#if at >= 0}
                  <ItemEditor {s} list="outputs" index={at} hideType />
                  {#if clash(outputs[at])}
                    <p class="warnnote" role="alert">Another stream already sends to this address and port. Pick another one.</p>
                  {/if}
                {/if}
              </Toggle>
            {/each}
          </div>
          {#each outputs.filter((o) => !PROTOCOLS.some((p) => p.type === o.type)) as o (o.id)}
            <p class="t-meta">Also copied: {typeWord(String(o.type))} {describeItem(o)}. Change it on the stream page.</p>
          {/each}
        </FormSection>
      </div>

      <div class="step fs-stack" hidden={step !== 2}>
        <div class="fs-list">
          <FormSection title="Name and ID" intro="How the stream is called in the dashboard and in its play address.">
            <div class="fs-grid">
              <div data-setting="name"><Field node={s.props.name} bind:value={s.draft.name} path="name" label="Name" /></div>
              <div data-setting="id">
                <Field node={s.props.id} bind:value={s.draft.id} path="id" label="ID" required />
                {#if idTaken}<p class="err">A stream or multiplex with this id already exists. Pick another id.</p>{/if}
              </div>
            </div>
          </FormSection>
          <FormSection title="Guide and grouping" intro="Where the stream is listed and which programme guide belongs to it.">
            <div class="fs-grid">
              <div class="f" data-setting="category">
                <label class="t-label" for="wiz-category">Category</label>
                <Autocomplete id="wiz-category" label="Category" bind:value={s.draft.category} source={categoryChoices} placeholder="Search or create" />
                <p class="help">Groups streams in the list. Pick one or type a new one.</p>
              </div>
              <div data-setting="tags"><Field node={s.props.tags} bind:value={s.draft.tags} path="tags" label="Tags" /></div>
              <EpgChannelField {s} nameHint={String(s.draft.name ?? '')} />
            </div>
          </FormSection>
          <FormSection title="Start" intro="Whether the stream runs all the time or only while someone watches.">
            <div class="fs-grid">
              <div class="f" data-setting="on_demand">
                <span class="t-label" id="wiz-start">Start</span>
                <div class="seg" role="group" aria-labelledby="wiz-start">
                  <button type="button" aria-pressed={!onDemand} onclick={() => (s.draft.on_demand = null)}>Always on</button>
                  <button type="button" aria-pressed={onDemand} onclick={() => (s.draft.on_demand = {})}>On demand</button>
                </div>
                <p class="help">{onDemand ? 'On demand: it starts when the first viewer arrives and stops after the last one.' : 'Always on: it runs as soon as it is created.'}</p>
              </div>
            </div>
          </FormSection>
        </div>
      </div>

      <div class="step fs-stack" hidden={step !== last}>
        <div class="fs-list">
          <FormSection title="Summary" intro="What will be created.">
            <dl class="fs-grid sum">
              <div class="fs-kv">
                <dt>Source</dt>
                {#if first}
                  <dd><b>{typeWord(String(first.type))}</b> <span class="mono">{describeItem(first)}</span>{#if inputs.length > 1} <span class="t-meta">backup: {describeItem(inputs[1])}</span>{/if}</dd>
                {:else}
                  <dd data-testid="no-source">
                    {fallbackNow
                      ? `No source yet: the stream shows its fallback (${fallbackNow}) until you add one.`
                      : 'No source yet: the stream stays off air until you add one.'}
                  </dd>
                {/if}
              </div>
              <div class="fs-kv">
                <dt>Outputs</dt>
                <dd>
                  {#each outputs as o (o.id)}
                    <div><b>{typeWord(String(o.type))}</b> <span class="mono">{urls.find((u) => u.output === o.id)?.url ?? describeItem(o)}</span></div>
                  {:else}
                    <span class="t-meta">None yet; add them later on the stream page.</span>
                  {/each}
                </dd>
              </div>
              <div class="fs-kv"><dt>Name</dt><dd>{s.draft.name || s.draft.id} <span class="mono t-meta">{s.draft.id}</span></dd></div>
              {#if s.draft.category}<div class="fs-kv"><dt>Category</dt><dd>{s.draft.category}</dd></div>{/if}
              {#if s.draft.epg?.channel}<div class="fs-kv"><dt>EPG channel</dt><dd class="mono">{s.draft.epg.channel}</dd></div>{/if}
              <div class="fs-kv"><dt>Start</dt><dd>{onDemand ? 'On demand' : 'Always on'}</dd></div>
            </dl>
          </FormSection>

          <FormSection title="Configuration" intro="Nothing is saved until you press Create stream.">
            <button type="button" class="link" aria-expanded={showConfig} aria-controls="ns-config" onclick={() => (showConfig = !showConfig)}>
              {showConfig ? 'Hide the config' : 'Show the config'}
            </button>
            {#if showConfig}
              <div id="ns-config"><DiffView before={s.before} after={s.after} /></div>
            {/if}
          </FormSection>

          {#if s.clientIssues.length > 0 || s.serverIssues.length > 0}
            <ul class="problems" role="alert">
              {#each [...s.clientIssues, ...s.serverIssues] as p, i (i)}
                <li><b>{describePath(p.path, live.configRaw)}</b> {p.message}</li>
              {/each}
            </ul>
          {/if}
          {#if s.conflict}
            <div class="conflict" role="alert">
              <p>
                <b>The configuration changed while you were creating this stream.</b> Nothing was saved. Reload the latest version and review again.
              </p>
              <button type="button" class="btn primary" onclick={() => void s.reapplyAndReview()}>Reload and try again</button>
            </div>
          {/if}
          {#if s.general}<p class="err" role="alert">{s.general}</p>{/if}
        </div>
      </div>

      <div class="bar" role="region" aria-label="New stream">
        <button type="button" class="btn ghost" onclick={cancel}>Cancel</button>
        <span class="count t-meta" aria-live="polite">Step {step + 1} of {steps.length}</span>
        <span class="sp"></span>
        {#if whyNot}<span class="why t-meta" role="status">{whyNot}</span>{/if}
        {#if step > 0}<button type="button" class="btn" disabled={s.saving} onclick={back}>Back</button>{/if}
        <button type="button" class="btn primary" disabled={!ok} onclick={next}>
          {step === last ? (s.saving ? 'Creating' : 'Create stream') : 'Next'}
        </button>
      </div>

      <QuickSaveDialogs
        bind:confirm={s.confirming}
        saving={s.saving}
        onsave={() => s.save()}
        ondetails={() => (s.reviewing = true)}
        last={s.lastChange}
        bind:showLast={s.showLast}
      />
      <ReviewDialog
        bind:open={s.reviewing}
        title="Create stream"
        before={s.before}
        after={s.after}
        planPath={s.planPath}
        planBody={s.planBody}
        verb="Create stream"
        saving={s.saving}
        onconfirm={() => s.save()}
        describe={s.describe}
      />
    </FormScope>
  {/key}
{:else}
  <p class="muted" aria-busy="true">Opening the page.</p>
{/if}

<style>
  .step[hidden] {
    display: none;
  }
  .step {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .help {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .chosen {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    padding: var(--s-3) var(--s-4);
  }
  .what {
    margin: 2px 0 0;
  }
  .link {
    all: unset;
    cursor: pointer;
    color: var(--navy);
    align-self: flex-start;
  }
  .link:hover {
    text-decoration: underline;
  }
  .link:focus-visible {
    outline: 2px solid var(--navy);
  }
  .skip {
    color: var(--ink-3);
    font-size: var(--t-meta);
  }
  .desc {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .backup {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    padding: var(--s-3) var(--s-4);
  }
  .protos {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    max-width: 640px;
  }
  .warnnote {
    margin: var(--s-2) 0 0;
    color: var(--warn);
    font-size: var(--t-meta);
  }
  .conflict {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-2);
    padding: var(--s-3);
    border: 1px solid var(--warn);
    border-radius: var(--r-control);
    background: var(--warn-tint);
    font-size: var(--t-body);
  }
  .conflict p {
    margin: 0;
  }
  .err {
    margin: 4px 0 0;
    color: var(--alarm);
    font-size: var(--t-meta);
  }
  .sum {
    margin: 0;
  }
  .problems {
    margin: 0;
    padding: var(--s-3) var(--s-4);
    list-style: none;
    border: 1px solid var(--alarm);
    border-radius: var(--r-control);
    background: var(--alarm-tint);
  }
  .fail,
  .muted {
    padding: var(--s-5);
    color: var(--ink-2);
  }
  /* The sticky footer: the same bar as the other pages' save bar. */
  .bar {
    position: sticky;
    bottom: 0;
    z-index: 20;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px 10px;
    margin: auto calc(var(--page-pad-x) * -1) -32px;
    padding: 12px var(--page-pad-x);
    border-top: 1px solid var(--line);
    background: var(--surface);
    font-size: 13.5px;
  }
  @media (max-width: 640px) {
    .bar {
      margin-inline: calc(var(--s-4) * -1);
      padding-inline: var(--s-4);
    }
  }
  .sp {
    flex: 1;
  }
  .why {
    color: var(--ink-2);
    text-align: right;
  }
</style>
