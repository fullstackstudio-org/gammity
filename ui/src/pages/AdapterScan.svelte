<script lang="ts">
  // The scan wizard of one DVB adapter: set up the scan, watch it, choose services, choose outputs,
  // review and create the streams. The scan runs on the server and reports over the WebSocket topic
  // `adapter:<id>` (`adapter.scan`); the streams are created with one config change that carries
  // the revision the review was made at. Nothing is written before the last button.
  import { onDestroy, onMount } from 'svelte';
  import type { AdapterDetail, AdapterScan, ConfigView, SavedScan, ScanStarted, ScanStreamsResult } from '../lib/api-types';
  import { isSatellite, slug, usesOf } from '../lib/adapters';
  import { getSaved } from '../lib/savedscans';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { shortRevision } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { adapterHref, streamHref } from '../lib/router.svelte';
  import { clashesOf, defaultTemplates, outputsOf, type Clash, type PreviewStream, type Templates } from '../lib/scan';
  import { defaultSetup, requestOf, type SetupState } from '../lib/scansetup';
  import { toasts } from '../lib/toast.svelte';
  import { newItem } from '../lib/form/layout';
  import { loadSchema, type SchemaModel } from '../lib/schema';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import ReadOnlyNote from '../lib/components/ReadOnlyNote.svelte';
  import ScanOutputs from '../lib/components/scan/ScanOutputs.svelte';
  import ScanProgress from '../lib/components/scan/ScanProgress.svelte';
  import ScanReview from '../lib/components/scan/ScanReview.svelte';
  import ScanSelect from '../lib/components/scan/ScanSelect.svelte';
  import SavedScans from '../lib/components/scan/SavedScans.svelte';
  import ScanSetup from '../lib/components/scan/ScanSetup.svelte';

  let { id, saved = null }: { id: string; saved?: string | null } = $props();

  type Step = 'setup' | 'scan' | 'select' | 'outputs' | 'review' | 'done';
  const STEPS: { key: Exclude<Step, 'done'>; label: string }[] = [
    { key: 'setup', label: 'Set up' },
    { key: 'scan', label: 'Scan' },
    { key: 'select', label: 'Services' },
    { key: 'outputs', label: 'Outputs' },
    { key: 'review', label: 'Create' },
  ];

  // svelte-ignore state_referenced_locally
  const watched = id;
  let missing = $state(false);
  let failure = $state<string | null>(null);

  onMount(() => {
    live.watchAdapter(watched);
    void api
      .get<AdapterDetail>(`/adapters/${encodeURIComponent(watched)}`)
      .then((d) => {
        live.seedAdapterDetail(d);
        setup = defaultSetup(String((d.config as { tune?: { system?: string } }).tune?.system ?? d.system));
      })
      .catch((e) => {
        if (e instanceof ApiFailure && e.code === 'adapter_not_found') missing = true;
        else failure = errorText(e);
      });
    void api
      .get<AdapterScan>(`/adapters/${encodeURIComponent(watched)}/scan`)
      .then((s) => live.seedAdapterScan(s))
      .catch(() => undefined);
  });
  onDestroy(() => live.unwatchAdapter(watched));

  const detail = $derived(live.adapterDetails[id]);
  const baseTune = $derived((detail?.config as { tune?: Record<string, unknown> } | undefined)?.tune ?? {});
  const satellite = $derived(isSatellite(String(baseTune.system ?? detail?.system ?? '')));
  const uses = $derived(usesOf(id));
  const ready = $derived(!!detail && detail.enabled && detail.status.state !== 'no_device' && detail.status.state !== 'disabled');
  const notReady = $derived(
    !detail ? '' : !detail.enabled ? 'This adapter is switched off. Turn it on in its settings before scanning.' : 'The device of this adapter was not found, so it cannot scan.',
  );

  let step = $state<Step>('setup');
  let setup = $state<SetupState>(defaultSetup('dvbt2'));
  let starting = $state(false);
  let startFailure = $state<string | null>(null);
  let cancelling = $state(false);
  /** The scan this page started or follows; messages of older scans are ignored. */
  let followId = $state<number | null>(null);

  const latest = $derived(live.adapterScans[id] ?? null);
  const scan = $derived(followId !== null && latest && latest.scan_id >= followId ? latest : null);
  /** The last scan before this page started one: offered on the first step. */
  const previous = $derived(step === 'setup' && followId === null ? latest : null);

  // A scan that is already running (started elsewhere) is followed at once.
  $effect(() => {
    if (step === 'setup' && followId === null && latest?.state === 'running') {
      followId = latest.scan_id;
      step = 'scan';
    }
  });

  async function start() {
    starting = true;
    startFailure = null;
    try {
      const r = await api.post<ScanStarted>(`/adapters/${encodeURIComponent(id)}/scan`, requestOf(setup, baseTune, satellite));
      followId = r.scan_id;
      step = 'scan';
      void api
        .get<AdapterScan>(`/adapters/${encodeURIComponent(id)}/scan`)
        .then((s) => live.seedAdapterScan(s))
        .catch(() => undefined);
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'adapter_in_use') {
        startFailure = 'Streams read from this adapter. Agree to interrupt them, or choose "This transponder".';
      } else if (e instanceof ApiFailure && e.code === 'scan_running') {
        startFailure = 'A scan is already running on this adapter.';
        if (latest) {
          followId = latest.scan_id;
          step = 'scan';
        }
      } else startFailure = errorText(e);
    } finally {
      starting = false;
    }
  }

  async function cancel() {
    cancelling = true;
    try {
      await api.delete(`/adapters/${encodeURIComponent(id)}/scan`);
      toasts.show('ok', 'Scan cancelled.');
    } catch (e) {
      toasts.show('bad', `Scan not cancelled: ${errorText(e)}`);
    } finally {
      cancelling = false;
    }
  }

  function usePrevious() {
    if (!latest) return;
    followId = latest.scan_id;
    toSelect();
  }

  function again() {
    followId = null;
    step = 'setup';
  }

  // ---- services --------------------------------------------------------------------------

  let transponder = $state(0);
  let selected = $state<Set<number>>(new Set());

  function firstWithServices(list: AdapterScan['transponders']) {
    const own = list.findIndex((t) => t.configured && t.services.length > 0);
    const first = list.findIndex((t) => t.services.length > 0);
    return own >= 0 ? own : Math.max(0, first);
  }

  function toSelect() {
    transponder = firstWithServices(scan?.transponders ?? latest?.transponders ?? []);
    selected = new Set();
    step = 'select';
  }

  // A saved result (`?saved=<id>`) is read from the server and opens on the services step. Streams are
  // made from it like from a fresh scan (the request names the saved scan).
  // svelte-ignore state_referenced_locally
  const wantedSaved = saved;
  let savedEntry = $state.raw<SavedScan | null>(null);
  let savedMissing = $state(false);
  onMount(() => {
    if (!wantedSaved) return;
    void getSaved(wantedSaved)
      .then((entry) => {
        savedEntry = entry;
        transponder = firstWithServices(entry.scan.transponders);
        step = 'select';
      })
      .catch(() => (savedMissing = true));
  });
  function leaveSaved() {
    savedEntry = null;
    followId = null;
    step = 'setup';
  }

  const result = $derived(savedEntry ? savedEntry.scan : (scan ?? (followId !== null ? latest : null)));
  const current = $derived(result?.transponders[transponder]);
  const needsApply = $derived(current ? !current.configured : false);

  // ---- outputs and review ----------------------------------------------------------------

  let templates = $state<Templates>(defaultTemplates());
  let preview = $state.raw<PreviewStream[] | null>(null);
  let clashes = $state.raw<Clash[]>([]);
  let loading = $state(false);
  let notice = $state<string | null>(null);
  let reviewFailure = $state<string | null>(null);
  let revision = $state('');
  let applyTune = $state(false);
  let creating = $state(false);
  let created = $state.raw<{ id: string; name?: string }[]>([]);
  let createdRevision = $state('');

  const pnrs = $derived([...selected].sort((a, b) => a - b));

  /** The config schema: the outputs this wizard creates start with the defaults of their settings (task 18.7). */
  let model = $state.raw<SchemaModel | null>(null);
  void loadSchema().then((m) => (model = m));
  const withDefaults = (o: Record<string, unknown>): Record<string, unknown> => {
    const node = model?.def('Output');
    return model && node ? newItem(model, node, String(o.type), [], o) : o;
  };

  function body(write: boolean): Record<string, unknown> {
    const out: Record<string, unknown> = {
      transponder,
      services: pnrs,
      outputs: outputsOf(templates).map(withDefaults),
      write,
    };
    if (savedEntry) out.scan = savedEntry.meta.id;
    if (templates.prefix !== '') out.id_prefix = templates.prefix;
    if (templates.udp) out.port_step = templates.portStep;
    if (needsApply && (!write || applyTune)) out.apply_tune = true;
    return out;
  }

  /** The id each service would get without a clash, to tell the operator when a stream gets a number. */
  function wantedIds(): Map<number, string> {
    const names = new Map((current?.services ?? []).map((s) => [s.pnr, s.name ?? null]));
    return new Map(pnrs.map((p) => [p, `${templates.prefix}${slug(names.get(p) ?? '').slice(0, 48).replace(/-+$/, '') || `${id}-${p}`}`]));
  }

  async function refreshPreview() {
    loading = true;
    reviewFailure = null;
    try {
      revision = (await api.read<ConfigView>('/config')).revision;
      const r = await api.post<ScanStreamsResult>(`/adapters/${encodeURIComponent(id)}/scan/streams`, body(false));
      preview = r.streams as PreviewStream[];
      clashes = clashesOf(preview, live.streamConfig, wantedIds());
    } catch (e) {
      preview = null;
      clashes = [];
      if (e instanceof ApiFailure && e.code === 'scan_not_found') {
        reviewFailure = 'The scan results are gone (the server keeps them for an hour). Scan again.';
      } else if (e instanceof ApiFailure && e.code === 'saved_scan_not_found') {
        reviewFailure = 'This saved scan was removed. Scan again.';
      } else reviewFailure = errorText(e);
    } finally {
      loading = false;
    }
  }

  function toReview() {
    notice = null;
    applyTune = false;
    step = 'review';
    void refreshPreview();
  }

  async function create() {
    creating = true;
    reviewFailure = null;
    try {
      const reply = await api.change<ScanStreamsResult>('POST', `/adapters/${encodeURIComponent(id)}/scan/streams`, revision, body(true));
      created = reply.data.streams as { id: string; name?: string }[];
      createdRevision = reply.revision;
      step = 'done';
      toasts.show('ok', `${created.length} ${created.length === 1 ? 'stream' : 'streams'} created.`);
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 409 && e.code === 'revision_conflict') {
        notice = 'The configuration changed while you were reviewing. The list is up to date again; check it and create the streams.';
        await refreshPreview();
      } else if (e instanceof ApiFailure && e.code === 'stream_exists') {
        notice = 'A stream with one of these ids appeared meanwhile. The list is up to date again.';
        await refreshPreview();
      } else if (e instanceof ApiFailure && e.code === 'scan_not_found') {
        reviewFailure = 'The scan results are gone (the server keeps them for an hour). Scan again.';
      } else if (e instanceof ApiFailure && e.code === 'saved_scan_not_found') {
        reviewFailure = 'This saved scan was removed. Scan again.';
      } else if (e instanceof ApiFailure && e.code === 'config_read_only') {
        reviewFailure = 'The configuration is read-only on this server. Nothing was created.';
      } else reviewFailure = errorText(e);
    } finally {
      creating = false;
    }
  }

  const stepIndex = $derived(step === 'done' ? STEPS.length : STEPS.findIndex((s) => s.key === step));
</script>

<PageHeader
  plain
  crumbs={[
    { label: 'DVB', href: '#/adapters' },
    { label: detail?.name ?? id, href: adapterHref(id, 'services') },
    { label: 'Scan for services' },
  ]}
  context={detail ? `Find the services on ${detail.tune} and make streams of them.` : 'Find services and make streams of them.'}
/>

<div class="pg">
  {#if missing}
    <div class="panel box bad"><strong>This adapter is not in the config.</strong> <a href="#/adapters">Go to the adapter list</a>.</div>
  {:else if failure && !detail}
    <div class="panel box bad">Could not read the adapter: {failure}</div>
  {:else if !auth.canAdmin}
    <div class="panel box">Only administrators can scan. Your role ({auth.role}) can look at the adapter but not scan it.</div>
  {:else if !detail}
    <div class="panel box muted" aria-busy="true">Loading the adapter.</div>
  {:else}
    <ReadOnlyNote />

    <ol class="steps" aria-label="Scan steps">
      {#each STEPS as s, i (s.key)}
        <li class:finished={i < stepIndex} class:now={i === stepIndex} aria-current={i === stepIndex ? 'step' : undefined}>
          <span class="no num">
            {#if i < stepIndex}
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M5 12.5l4.5 4.5L19 7.5" /></svg>
              <span class="sr-only">Done: </span>
            {:else}{i + 1}{/if}
          </span>
          <span>{s.label}</span>
        </li>
      {/each}
    </ol>

    {#if step === 'setup'}
      <ScanSetup
        bind:setup
        {satellite}
        {uses}
        {ready}
        {notReady}
        {starting}
        failure={startFailure}
        {previous}
        onstart={start}
        onuseprevious={usePrevious}
      />
      {#if savedMissing}
        <p class="t-small" role="status">That saved scan is no longer on the server.</p>
      {/if}
      <section class="panel" aria-labelledby="saved-h">
        <div class="panel-head" id="saved-h">Saved scans of this adapter</div>
        <div class="saved-body"><SavedScans adapter={id} compact /></div>
      </section>
    {:else if step === 'scan'}
      <ScanProgress {scan} {cancelling} oncancel={cancel} onnext={toSelect} onrestart={again} />
    {:else if step === 'select' && result}
      <ScanSelect
        scan={result}
        bind:transponder
        bind:selected
        savedAt={savedEntry?.meta.finished_ms ?? null}
        onback={() => (savedEntry ? leaveSaved() : (step = 'scan'))}
        onnext={() => (step = 'outputs')}
        onrescan={savedEntry ? leaveSaved : undefined}
      />
    {:else if step === 'outputs'}
      <ScanOutputs bind:templates count={selected.size} onback={() => (step = 'select')} onnext={toReview} />
    {:else if step === 'review'}
      <ScanReview
        {preview}
        {loading}
        {clashes}
        {notice}
        failure={reviewFailure}
        {needsApply}
        bind:applyTune
        tuneSummary={current?.summary ?? ''}
        {creating}
        canEdit={live.canEditConfig}
        onback={() => (step = 'outputs')}
        oncreate={create}
        onreload={refreshPreview}
      />
    {:else if step === 'done'}
      <section class="panel" aria-labelledby="done-h">
        <div class="panel-head" id="done-h">{created.length} {created.length === 1 ? 'stream' : 'streams'} created</div>
        <div class="done">
          <ul class="made" data-created>
            {#each created as s (s.id)}
              <li><a href={streamHref(s.id)}>{s.name ?? s.id}</a> <span class="mono t-small">{s.id}</span></li>
            {/each}
          </ul>
          <p class="t-small">Written to the config file as revision <span class="mono">{shortRevision(createdRevision)}</span>. The streams are starting.</p>
          <div class="foot">
            <button type="button" class="btn" onclick={again}>Scan again</button>
            <a class="btn" href={adapterHref(id)}>Back to the adapter</a>
            <a class="btn primary" href="#/streams">Go to the streams</a>
          </div>
        </div>
      </section>
    {/if}
  {/if}
</div>

<style>
  .saved-body {
    padding: 4px 16px 12px;
  }
  .box {
    padding: 16px;
  }
  .box.bad {
    color: var(--alarm);
  }
  .box.muted {
    color: var(--muted);
  }
  .steps {
    display: flex;
    flex-wrap: wrap;
    gap: 8px 22px;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .steps li {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    color: var(--muted);
    font-weight: 500;
  }
  .steps .no {
    display: inline-grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    border: 1.5px solid var(--line);
    font-size: 12px;
    font-weight: 600;
  }
  .steps li.now {
    color: var(--ink);
  }
  .steps li.now .no {
    border-color: var(--accent);
    background: var(--accent);
    color: var(--on-accent);
  }
  .steps li.finished .no {
    border-color: var(--onair);
    color: var(--onair);
  }
  .done {
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .made {
    margin: 0;
    padding: 0;
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 15px;
  }
  .done p {
    margin: 0;
  }
  .foot {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: 10px;
  }
</style>
