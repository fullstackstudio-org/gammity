<script lang="ts">
  // Overview of one stream: the pipeline (inputs, processing, outputs), what happened lately and the
  // bit rate, the key settings (name, category, tags, guide channel, always on or on demand) and
  // the one Advanced section with everything else of the stream's top level.
  import type { Node } from '../../lib/schema';
  import { auth } from '../../lib/auth.svelte';
  import { clockShort } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import { placementOf } from '../../lib/streamedit';
  import { labelOf } from '../../lib/schema';
  import Autocomplete from '../../lib/form/Autocomplete.svelte';
  import Field from '../../lib/form/Field.svelte';
  import AdBreakControl from '../../lib/components/AdBreakControl.svelte';
  import AdvancedJson from '../../lib/components/AdvancedJson.svelte';
  import AdvancedSection from '../../lib/components/AdvancedSection.svelte';
  import Chart from '../../lib/components/Chart.svelte';
  import DvrPanel from '../../lib/components/DvrPanel.svelte';
  import EpgChannelField from '../../lib/components/EpgChannelField.svelte';
  import KeySettings from '../../lib/components/KeySettings.svelte';
  import MediaInfo from '../../lib/components/MediaInfo.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import PlacementForm from '../../lib/components/PlacementForm.svelte';
  import PictureControl from '../../lib/components/PictureControl.svelte';
  import PipelineView from '../../lib/components/PipelineView.svelte';
  import PreviewFrame from '../../lib/components/PreviewFrame.svelte';
  import QualityPanel from '../../lib/components/QualityPanel.svelte';
  import { BAD_EVENTS, EVENT_TEXT, type StreamState } from './state.svelte';
  import SettingsBoundary from './SettingsBoundary.svelte';

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  const row = $derived(st.row);
  const detail = $derived(st.detail);

  const dvrKey = 'dvr';
  /** The settings with their own block in Advanced; the rest of the top level follows as plain fields. */
  const OWN = [dvrKey, 'quality', 'epg', 'on_demand'];
  /** In a cluster the placement has a section of its own (group pickers and capacity hints). */
  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster);
  const advancedKeys = $derived(
    Object.keys(s.props).filter((k) => placementOf(k).tab === 'overview' && placementOf(k).area === 'advanced' && !(k === 'placement' && clustered)),
  );
  const plainKeys = $derived(advancedKeys.filter((k) => !OWN.includes(k)));
  const advancedChanged = $derived(new Set(s.changes.map((p) => p.split(/[.[]/)[0]).filter((k) => advancedKeys.includes(k))).size);
  const advancedProblems = $derived([...advancedKeys, 'epg', 'on_demand'].some((k) => (s.ctx?.under(k) ?? 0) > 0));
  let advOpen = $state(false);
  $effect(() => {
    if (advancedProblems) advOpen = true;
  });
  const matches = (key: string, q: string) => q === '' || key.includes(q) || labelOf(key).toLowerCase().includes(q) || (key === dvrKey && 'recording archive'.includes(q));

  // Key settings.
  const categories = $derived([...new Set(live.streams.map((r) => r.category).filter((c): c is string => !!c))].sort());
  const categoryChoices = (q: string) => categories.filter((c) => c.toLowerCase().includes(q.toLowerCase())).map((value) => ({ value }));
  const onDemand = $derived(Boolean(s.draft?.on_demand));
  function setOnDemand(on: boolean) {
    if (!s.loaded || !s.editable || on === onDemand) return;
    s.draft.on_demand = on ? {} : null;
  }
  const idleNode = $derived<Node | undefined>(
    s.ctx && s.props.on_demand ? s.ctx.model.shape(s.props.on_demand).node.properties?.idle_timeout_s : undefined,
  );

  // Rename the id.
  let renaming = $state(false);
  let newId = $state('');
  function startRename() {
    newId = String(s.draft?.id ?? '');
    renaming = true;
  }
  function applyRename() {
    const next = newId.trim();
    if (next !== '' && next !== s.draft.id) s.draft.id = next;
    renaming = false;
  }
  $effect(() => {
    if (st.renameRequest && s.loaded && s.editable) {
      st.renameRequest = false;
      startRename();
    }
  });
  const takenAs = $derived((live.configRaw ? (s.kind.takenIds?.() ?? []) : []).includes(newId.trim()) && newId.trim() !== st.id);

  const recent = $derived(st.events.slice(0, 20));

  // The tracks in and out: read now and every few seconds while this page is visible.
  $effect(() => st.media.start());
</script>

{#if auth.canOperate && st.cfg?.processing?.scte35?.insert}
  <AdBreakControl streamId={st.id} events={st.events} />
{/if}

{#if detail}
  {#if detail.warnings.length > 0}
    <div class="notice" role="note">
      <strong>Check the config:</strong>
      <ul>
        {#each detail.warnings as w (w)}<li>{w}</li>{/each}
      </ul>
    </div>
  {/if}
  {#if row}
    <section class="pipeline" aria-label="Pipeline">
      <PipelineView
        {row}
        {detail}
        cfg={st.cfg}
        outputRates={st.outputRates}
        onopen={(tab, id) => {
          if (tab === 'processing' || tab === 'transcoding') window.location.hash = `#/streams/${encodeURIComponent(st.id)}/${tab}`;
          else {
            st.openRequest = id ? { tab, id } : null;
            window.location.hash = `#/streams/${encodeURIComponent(st.id)}/${tab}`;
          }
        }}
      />
    </section>
  {/if}

  <section class="media" aria-label="Media info">
    <MediaInfo stream={st.id} media={st.media.data} failure={st.media.failure} />
  </section>

  <div class="two">
    <section aria-label="Events">
      <h2 class="t-section">Events</h2>
      {#if recent.length > 0}
        <ol class="events">
          {#each recent as e (`${e.at_ms}-${e.kind}-${e.input ?? ''}-${e.scte35?.seq ?? ''}`)}
            <li>
              <span class="num t-meta">{clockShort(e.at_ms)}</span>
              <span class="kind" class:bad={BAD_EVENTS.has(e.kind)} class:ok={e.kind === 'input_up' || e.kind === 'softcam_recovered'}>{EVENT_TEXT[e.kind] ?? e.kind}</span>
              <span class="why">
                {#if e.kind === 'input_switch' || e.kind === 'manual'}{e.from ? `${e.from} to ${e.input ?? '-'}` : (e.input ?? '')}: {:else if e.input}{e.input}: {/if}{e.reason}
              </span>
            </li>
          {/each}
        </ol>
      {:else if detail.backup.last_switch}
        <p class="t-meta">No events since this page opened. Last switch to {detail.backup.last_switch.to}: {detail.backup.last_switch.reason}.</p>
      {:else}
        <p class="t-meta">No events since this page opened. Input switches and restarts show up here as they happen.</p>
      {/if}
    </section>
    <section aria-label="Bit rate">
      <h2 class="t-section">Bit rate, last 10 minutes</h2>
      <div class="rate">
        <div class="chart">
          <Chart
            times={st.hist?.times ?? []}
            series={st.rateHistory}
            domain={st.histDomain}
            height={120}
            left={{ kind: 'rate' }}
            empty="Collecting samples while this page is open."
            label="Bit rate of the outgoing stream and the input on air, last 10 minutes"
          />
        </div>
        {#if row?.preview}<div class="thumb"><PreviewFrame {row} compact /></div>{/if}
      </div>
    </section>
  </div>
{:else if !st.failure}
  <p class="t-meta" aria-busy="true">Loading the pipeline.</p>
{/if}

<SettingsBoundary {s}>
  <KeySettings title="Key settings" columns={3}>
    <div data-setting="name"><Field node={s.props.name} bind:value={s.draft.name} path="name" label="Name" /></div>
    <div class="f" data-setting="category">
      <label class="t-label" for="stream-category">Category</label>
      <Autocomplete id="stream-category" label="Category" bind:value={s.draft.category} source={categoryChoices} placeholder="Search or create" disabled={!s.editable} />
    </div>
    <div data-setting="tags"><Field node={s.props.tags} bind:value={s.draft.tags} path="tags" label="Tags" /></div>
    <EpgChannelField {s} nameHint={String(s.draft.name ?? '')} disabled={!s.editable} />
    <div class="f" data-setting="on_demand">
      <span class="t-label" id="start-mode">Start</span>
      <div class="seg" role="group" aria-labelledby="start-mode">
        <button type="button" aria-pressed={!onDemand} disabled={!s.editable} onclick={() => setOnDemand(false)}>Always on</button>
        <button type="button" aria-pressed={onDemand} disabled={!s.editable} onclick={() => setOnDemand(true)}>On demand</button>
      </div>
    </div>
    <div class="f" data-setting="id">
      <span class="t-label">ID</span>
      <div class="idrow">
        <span class="mono">{s.draft.id}</span>
        {#if s.editable}<button type="button" class="btn small" onclick={startRename}>Rename</button>{/if}
      </div>
    </div>
  </KeySettings>
  {#if clustered && s.props.placement}
    <section class="grp placement" data-setting="placement" aria-label="Placement">
      <h2 class="t-section">Placement</h2>
      <p class="t-meta">Where the cluster runs this stream: the group that ingests it, the groups that serve viewers and, optionally, record it.</p>
      <PlacementForm kind="stream" bind:value={s.draft.placement} disabled={!s.editable} />
    </section>
  {/if}
  {#if s.renamed}
    <p class="notice" role="note">
      Saving renames this stream to <strong class="mono">{s.mine.id}</strong>. Viewers on the old address are disconnected and its play URLs stop working;
      multiplexes, other streams and EPG mappings that name it are updated.
    </p>
  {/if}

  <AdvancedSection storageKey="stream-overview" changed={advancedChanged} filterable bind:open={advOpen}>
    {#snippet children(q)}
      {#each plainKeys as key (key)}
        {#if matches(key, q)}
          <div data-setting={key}>
            <Field node={s.props[key]} bind:value={s.draft[key]} path={key} />
            {#if key === 'image' && row}<div class="picture"><PictureControl {row} /></div>{/if}
          </div>
        {/if}
      {/each}

      {#if s.props.on_demand && onDemand && idleNode && matches('on_demand', q)}
        <div class="grp" data-setting="on_demand_idle">
          <h3>On demand</h3>
          <Field node={idleNode} bind:value={s.draft.on_demand.idle_timeout_s} path="on_demand.idle_timeout_s" label="Stop after being idle (seconds)" />
        </div>
      {/if}

      {#if s.props.epg && matches('epg', q)}
        <div class="grp" data-setting="epg_more">
          <h3>Guide</h3>
          <Field node={s.props.epg} bind:value={s.draft.epg} path="epg" label="Use EPG for this stream" />
        </div>
      {/if}

      {#if s.props[dvrKey] && matches(dvrKey, q)}
        <div class="grp" data-setting="dvr">
          <h3>Recording</h3>
          {#if st.row}<DvrPanel stream={st.id} name={st.row.name} />{/if}
          <Field node={s.props[dvrKey]} bind:value={s.draft[dvrKey]} path={dvrKey} label="Record this stream (DVR)" />
        </div>
      {/if}

      {#if s.props.quality && matches('quality', q)}
        <div class="grp" data-setting="quality">
          <h3>Quality monitoring</h3>
          {#if detail}<QualityPanel id={st.id} quality={detail.quality} />{/if}
          <Field node={s.props.quality} bind:value={s.draft.quality} path="quality" label="Quality checks" />
        </div>
      {/if}

      {#if q === ''}
        <details class="raw">
          <summary>Raw JSON of this stream</summary>
          <AdvancedJson {s} />
          <p class="t-meta">Changes here join the other unsaved changes. To change the whole config, use Settings, Backup &amp; history, Raw JSON.</p>
        </details>
      {/if}
    {/snippet}
  </AdvancedSection>
</SettingsBoundary>

<Modal title="Rename stream" bind:open={renaming}>
  <p>Viewers on the old address are disconnected and its play URLs stop working. Multiplexes, other streams and EPG mappings that name it are updated. Nothing changes until you save the page.</p>
  <label class="f">
    <span class="t-label">New ID</span>
    <input class="field mono" bind:value={newId} autocomplete="off" spellcheck="false" onkeydown={(e) => e.key === 'Enter' && !takenAs && applyRename()} />
  </label>
  {#if takenAs}<p class="err">A stream or multiplex with this id already exists.</p>{/if}
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (renaming = false)}>Cancel</button>
    <span class="sp"></span>
    <button type="button" class="btn primary" disabled={takenAs || newId.trim() === ''} onclick={applyRename}>Rename</button>
  {/snippet}
</Modal>

<style>
  .pipeline {
    padding-bottom: var(--s-5);
    border-bottom: 1px solid var(--line);
  }
  .media {
    padding-bottom: var(--s-5);
    border-bottom: 1px solid var(--line);
  }
  .two {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--s-6);
  }
  h2 {
    margin: 0 0 var(--s-3);
  }
  .events {
    margin: 0;
    padding: 0;
    list-style: none;
    max-height: 260px;
    overflow-y: auto;
  }
  .events li {
    display: grid;
    grid-template-columns: 5rem 10rem minmax(0, 1fr);
    gap: var(--s-3);
    align-items: baseline;
    padding: 6px 0;
    border-bottom: 1px solid var(--line);
  }
  .events li:last-child {
    border-bottom: 0;
  }
  .kind {
    font-weight: 500;
  }
  .kind.bad {
    color: var(--alarm);
  }
  .kind.ok {
    color: var(--onair);
  }
  .why {
    color: var(--ink-2);
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .rate {
    display: flex;
    gap: var(--s-4);
    align-items: flex-start;
  }
  .chart {
    flex: 1;
    min-width: 0;
  }
  .thumb {
    flex: 0 0 160px;
  }
  .notice {
    margin: 0;
    padding: var(--s-3) var(--s-4);
    border: 1px solid color-mix(in srgb, var(--warn) 45%, var(--line));
    border-radius: var(--r-control);
    background: var(--warn-tint);
  }
  .notice ul {
    margin: 4px 0 0 18px;
    padding: 0;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .idrow {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    min-height: 34px;
  }
  .grp {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    padding-top: var(--s-3);
    border-top: 1px solid var(--line);
  }
  .grp h3 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .placement h2 {
    margin: 0;
  }
  .picture {
    margin-top: var(--s-2);
  }
  .raw summary {
    cursor: pointer;
    font-weight: 500;
    padding: var(--s-2) 0;
  }
  .err {
    margin: 4px 0 0;
    color: var(--alarm);
    font-size: var(--t-meta);
  }
  @media (max-width: 1000px) {
    .two {
      grid-template-columns: minmax(0, 1fr);
    }
    .events li {
      grid-template-columns: 4.5rem minmax(0, 1fr);
    }
    .events .why {
      grid-column: 1 / -1;
    }
  }
  @media (max-width: 560px) {
    .rate {
      flex-direction: column;
    }
    .thumb {
      flex: none;
      width: 100%;
    }
  }
</style>
