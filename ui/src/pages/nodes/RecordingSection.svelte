<script lang="ts">
  // Recording on this server (a neighbor): which channels it records, how long it keeps them, whether it
  // exchanges recordings with the other servers and what it does when a recording is not here. These are
  // the `dvr` policy of the node entry (Nodes plan, AD-N11). Retention is typed in days and stored in hours.
  // Like what a node takes of the cluster, the policy is controller-managed: this server edits it only when
  // it is the controller; elsewhere the section is read-only and links to the controller. Below the fields
  // sits what the cluster says the node holds now. The page saves the draft entry like any other change.
  import { onMount } from 'svelte';
  import type { NodeEntryDetail } from '../../lib/api-types';
  import Toggle from '../../lib/components/Toggle.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import { duration } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import {
    clusterFallback,
    effectOf,
    fallbackChoices,
    hasRecording,
    oldestWords,
    parseDays,
    patchRecording,
    recordedCount,
    recordingOf,
    recordingProblem,
    RECORD_CHOICES,
    spaceWords,
    type RecordingChannel,
  } from '../../lib/nodedvr';
  import { emptySelection, type Selection } from '../../lib/nodepage';
  import type { Controller } from '../../lib/sharing';
  import SelectionFields from './SelectionFields.svelte';
  import '../../lib/drawer.css';
  import './nodepage.css';

  type Obj = Record<string, unknown>;

  let {
    entry = $bindable(),
    part,
    canEdit,
    controller = null,
    attempted = false,
  }: {
    entry: Obj;
    part: NodeEntryDetail;
    canEdit: boolean;
    controller?: Controller | null;
    attempted?: boolean;
  } = $props();

  const uid = $props.id();

  // The recordings every node holds come with the cluster updates.
  onMount(() => {
    live.watchCluster();
    return () => live.unwatchCluster();
  });
  const editable = $derived(canEdit && controller?.self === true);
  const form = $derived(recordingOf(entry));
  const problem = $derived(attempted ? recordingProblem(entry) : null);

  /** This server's channels, to count what a selection records and to offer ids, categories and tags. */
  const channels = $derived.by<RecordingChannel[] | null>(() => {
    const list = (live.configRaw as { streams?: RecordingChannel[] } | null)?.streams;
    return Array.isArray(list) ? list : null;
  });
  const recorded = $derived(channels === null ? null : recordedCount(form, channels));
  const uniq = (xs: (string | null | undefined)[]) => [...new Set(xs.filter((x): x is string => !!x))].sort().map((value) => ({ value }));
  const idOptions = $derived(uniq((channels ?? []).filter(hasRecording).map((c) => c.id)));
  const categoryOptions = $derived(uniq((channels ?? []).filter(hasRecording).map((c) => c.category)));
  const tagOptions = $derived(uniq((channels ?? []).filter(hasRecording).flatMap((c) => c.tags ?? [])));

  const cluster = $derived(clusterFallback(live.configRaw));
  const fallbacks = $derived(fallbackChoices(cluster));
  const recordHint = $derived(RECORD_CHOICES.find((c) => c.key === form.record)?.hint);
  const fallbackHint = $derived(fallbacks.find((c) => c.key === form.fallback)?.hint);

  const held = $derived(effectOf(part.row.id, live.cluster?.dvr, part.cluster?.status));
  const now = $derived(Date.now());

  // The text of the days field is its own state, so "1." and "" can be typed; it follows the entry when that changes elsewhere (Discard).
  let days = $state('');
  let typed = false;
  $effect(() => {
    const d = form.days;
    if (typed) {
      typed = false;
      return;
    }
    days = d === null ? '' : String(d);
  });
  const daysBad = $derived(days.trim() !== '' && Number.isNaN(parseDays(days)));
  function setDays(text: string) {
    days = text;
    const d = parseDays(text);
    if (Number.isNaN(d)) return;
    typed = true;
    entry = patchRecording(entry, { days: d });
  }

  function setSelection(v: Selection) {
    entry = patchRecording(entry, { record: 'selection', selection: v });
  }
</script>

<FormSection
  title="Recording on this server"
  intro="Which channels this server records and how long it keeps them. A channel it does not record can still be played back here: it comes from the servers that record it."
>
  <div class="np-fields" data-section="recording">
    {#if controller && !controller.self}
      <p class="np-note" role="note" data-readonly>
        Only the controller changes this.
        {#if controller.id && controller.href}
          <a href="{controller.href}/#/nodes/{encodeURIComponent(part.row.id)}" target="_blank" rel="noopener">Open {controller.id}, the controller</a>.
        {:else if controller.id}
          The controller is {controller.id}.
        {:else}
          There is no controller at the moment.
        {/if}
      </p>
    {/if}

    <div class="np-row" role="group" aria-labelledby="{uid}-rec" data-row="record">
      <div class="ld-field">
        <span class="ld-label" id="{uid}-rec">Records</span>
        <p class="ld-hint">{recordHint}</p>
      </div>
      <div class="seg" role="group" aria-label="What this server records">
        {#each RECORD_CHOICES as c (c.key)}
          <button type="button" aria-pressed={form.record === c.key} disabled={!editable} title={c.hint} onclick={() => (entry = patchRecording(entry, { record: c.key }))}>{c.label}</button>
        {/each}
      </div>
    </div>
    {#if form.record === 'selection'}
      <div class="rec-sel" data-selection>
        <SelectionFields bind:value={() => form.selection, setSelection} label="Channels this server records" {idOptions} {categoryOptions} {tagOptions} disabled={!editable} />
        {#if recorded && !emptySelection(form.selection)}
          <p class="np-count" data-matches>Matches {recorded.records} of {recorded.of} channels with a recording.</p>
        {/if}
        {#if problem}<p class="ld-err">{problem}</p>{/if}
      </div>
    {/if}

    <div class="ld-field" data-row="keep">
      <label class="ld-label" for="{uid}-days">Keep for</label>
      <div class="rec-days">
        <input
          id="{uid}-days"
          class="field num"
          type="text"
          inputmode="decimal"
          autocomplete="off"
          disabled={!editable}
          value={days}
          placeholder="Follows each channel"
          aria-invalid={daysBad}
          oninput={(e) => setDays(e.currentTarget.value)}
        />
        <span class="ld-hint">days</span>
      </div>
      {#if daysBad}
        <p class="ld-err">Enter a number of days above zero, or leave it empty.</p>
      {:else}
        <p class="ld-hint">The most this server keeps of any recording. A channel that keeps less still keeps less.</p>
      {/if}
    </div>

    <Toggle
      checked={form.storageSync}
      disabled={!editable}
      onchange={(v) => (entry = patchRecording(entry, { storageSync: v }))}
      label="Exchange recordings with other servers"
      help="This server copies recordings from the other servers and they copy from it. Off: nothing is copied, in either direction."
    />

    <div class="np-row" role="group" aria-labelledby="{uid}-fb" data-row="fallback">
      <div class="ld-field">
        <span class="ld-label" id="{uid}-fb">When a recording is not here</span>
        <p class="ld-hint">{fallbackHint}</p>
      </div>
      <div class="seg" role="group" aria-label="When a recording is not on this server">
        {#each fallbacks as c (c.key)}
          <button type="button" aria-pressed={form.fallback === c.key} disabled={!editable} title={c.hint} onclick={() => (entry = patchRecording(entry, { fallback: c.key }))}>{c.label}</button>
        {/each}
      </div>
    </div>

    <div data-section="recording-effect">
      <h4 class="rec-h">Now</h4>
      {#if held}
        <dl class="np-facts">
          <dt>Holds recordings of</dt>
          <dd data-effect="holds">{held.holds} {held.holds === 1 ? 'channel' : 'channels'}{#if held.copies > 0}, {held.copies} copied from other servers{/if}</dd>
          <dt>Oldest recording</dt>
          <dd data-effect="oldest">{oldestWords(held.oldestMs, now, duration)}</dd>
          <dt>Archive space</dt>
          <dd data-effect="space">{spaceWords(held.usedGb, held.capacityGb)}</dd>
        </dl>
      {:else}
        <p class="np-empty">The cluster has not reported the recordings of this server yet.</p>
      {/if}
    </div>
  </div>
</FormSection>

<style>
  .rec-sel {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .rec-days {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    max-width: 22rem;
  }
  .rec-days .field {
    flex: 1 1 auto;
    min-width: 0;
  }
  .rec-h {
    margin: 0 0 var(--s-2);
    font-size: var(--t-body);
    font-weight: 600;
  }
</style>
