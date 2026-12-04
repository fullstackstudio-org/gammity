<script lang="ts">
  // Transcoding on a node of the cluster: its GPUs and the ladders it runs now, and the shared
  // profiles it runs with lighter settings (its `transcoding`, AD-N13). The streams of a ladder stay
  // the same on every node; only how this node encodes them changes.
  import { onMount } from 'svelte';
  import { api } from '../../lib/api';
  import type { NodeEntryDetail, TranscodeProfilesView, TranscodeProfileUsage } from '../../lib/api-types';
  import Icon from '../../lib/components/Icon.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import { gpuLines } from '../../lib/cluster';
  import {
    addChange,
    changesOf,
    changeWords,
    HW_CHOICES,
    ladderLines,
    ON_FULL_CHOICES,
    parsePositive,
    removeChange,
    RENDITION_FIELDS,
    sessionsWord,
    withRendition,
    withSetting,
    type RenditionField,
  } from '../../lib/nodetranscoding';
  import './nodepage.css';

  type Obj = Record<string, unknown>;

  let {
    entry = $bindable(),
    part,
    canEdit,
  }: {
    entry: Obj;
    part: NodeEntryDetail;
    canEdit: boolean;
  } = $props();

  const uid = $props.id();
  let profiles = $state.raw<TranscodeProfileUsage[] | null>(null);
  onMount(() => {
    api
      .get<TranscodeProfilesView>('/transcoding/profiles')
      .then((v) => (profiles = v.profiles))
      .catch(() => (profiles = []));
  });

  const status = $derived(part.cluster?.status ?? null);
  const gpus = $derived(gpuLines(status?.capacity?.gpus));
  const sessions = $derived(sessionsWord(status?.capacity?.gpus));
  const ladders = $derived(ladderLines(status?.jobs));
  const changes = $derived(changesOf(entry));
  const unchanged = $derived((profiles ?? []).filter((p) => !changes.some((c) => c.id === p.id)));

  /** The rendition ids of profile `id`: the profile's, else (it is gone) those the node changes. */
  function renditionsOf(id: string): string[] {
    const p = (profiles ?? []).find((x) => x.id === id);
    if (p) return p.renditions;
    return Object.keys(changes.find((c) => c.id === id)?.renditions ?? {});
  }
  const missing = (id: string) => profiles !== null && !profiles.some((p) => p.id === id);

  const FIELD: Record<RenditionField, { label: string; unit: string }> = {
    bitrate_kbps: { label: 'Bit rate', unit: 'kbit/s' },
    width: { label: 'Width', unit: 'px' },
    height: { label: 'Height', unit: 'px' },
  };

  let adding = $state('');
  function add(id: string) {
    if (id) entry = addChange(entry, id);
    adding = '';
  }
</script>

<FormSection
  title="Transcoding"
  intro="The GPUs of this node and the ladders it runs, and the profiles it runs with lighter settings. The renditions stay the same on every node; only how this node encodes them changes."
>
  <div class="np-fields" data-section="transcoding">
    <div data-part="gpus">
      <h4 class="np-h">GPUs</h4>
      {#if gpus.length > 0}
        {#if sessions}<p class="np-count">{sessions}</p>{/if}
        <table class="np-table" aria-label="GPUs of the node">
          <thead><tr><th>GPU</th><th>Sessions</th><th>Memory</th></tr></thead>
          <tbody>
            {#each gpus as g (g.id)}
              <tr>
                <td>{g.name}{#if g.degraded}<span class="sub bad">Avoided after an error</span>{/if}</td>
                <td class="num">{g.sessions}</td>
                <td class="num">{g.memory ?? '–'}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <p class="np-empty">{status ? 'No GPU: ladders run on the CPU here.' : 'The cluster has no report of this node.'}</p>
      {/if}
    </div>

    <div data-part="ladders">
      <h4 class="np-h">Ladders here</h4>
      {#if ladders.length > 0}
        <table class="np-table" aria-label="Ladders on the node">
          <thead><tr><th>Ladder</th><th>Where it runs</th><th>State</th></tr></thead>
          <tbody>
            {#each ladders as l (l.id)}
              <tr data-ladder={l.id}>
                <td class="mono">{l.id}</td>
                <td>{l.where}{#if l.degraded}<span class="sub bad">A GPU it wants is avoided after an error</span>{/if}</td>
                <td>{l.state}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <p class="np-empty">No ladder runs on this node.</p>
      {/if}
    </div>

    <div data-part="overrides">
      <h4 class="np-h">Lighter profiles on this node</h4>
      <p class="np-note">
        What you set here replaces the profile's value on this node only. A stream that sets a value itself keeps its own. Every node of the
        cluster needs gammity 0.8.2 or later before this applies.
      </p>
      {#each changes as c (c.id)}
        <div class="np-sel tc-change" data-profile={c.id}>
          <div class="tc-head">
            <div>
              <strong class="mono">{c.id}</strong>
              <span class="tc-sum">{changeWords(c)}</span>
              {#if missing(c.id)}<p class="ld-err">This profile does not exist (any more). Remove the change or add the profile again.</p>{/if}
            </div>
            {#if canEdit}
              <button type="button" class="btn small" onclick={() => (entry = removeChange(entry, c.id))} aria-label="Stop changing profile {c.id} on this node">
                <Icon name="close" size={14} /> Remove
              </button>
            {/if}
          </div>
          <div class="np-two">
            <div class="ld-field">
              <label class="ld-label" for="{uid}-{c.id}-hw">Hardware</label>
              <select id="{uid}-{c.id}-hw" class="field" disabled={!canEdit} value={c.hw ?? ''} onchange={(e) => (entry = withSetting(entry, c.id, 'hw', e.currentTarget.value || null))}>
                <option value="">As the profile</option>
                {#each HW_CHOICES as h (h.value)}<option value={h.value}>{h.label}</option>{/each}
              </select>
            </div>
            <div class="ld-field">
              <label class="ld-label" for="{uid}-{c.id}-full">When the GPUs are full</label>
              <select id="{uid}-{c.id}-full" class="field" disabled={!canEdit} value={c.on_full ?? ''} onchange={(e) => (entry = withSetting(entry, c.id, 'on_full', e.currentTarget.value || null))}>
                <option value="">As the profile</option>
                {#each ON_FULL_CHOICES as h (h.value)}<option value={h.value}>{h.label}</option>{/each}
              </select>
            </div>
          </div>
          {#if renditionsOf(c.id).length > 0}
            <table class="np-table tc-renditions" aria-label="Renditions of {c.id} on this node">
              <thead>
                <tr>
                  <th>Rendition</th>
                  {#each RENDITION_FIELDS as f (f)}<th>{FIELD[f].label} <span class="tc-unit">{FIELD[f].unit}</span></th>{/each}
                </tr>
              </thead>
              <tbody>
                {#each renditionsOf(c.id) as r (r)}
                  <tr data-rendition={r}>
                    <td class="mono">{r}</td>
                    {#each RENDITION_FIELDS as f (f)}
                      <td>
                        <input
                          class="field num"
                          type="number"
                          min="1"
                          step="1"
                          aria-label="{FIELD[f].label} of {r}"
                          disabled={!canEdit}
                          value={c.renditions[r]?.[f] ?? ''}
                          placeholder="As the profile"
                          oninput={(e) => (entry = withRendition(entry, c.id, r, f, parsePositive(e.currentTarget.value)))}
                        />
                      </td>
                    {/each}
                  </tr>
                {/each}
              </tbody>
            </table>
          {/if}
        </div>
      {:else}
        <p class="np-empty">This node runs every profile as it is.</p>
      {/each}
      {#if canEdit && unchanged.length > 0}
        <div class="ld-field tc-add">
          <label class="ld-label" for="{uid}-add">Run a profile lighter here</label>
          <select id="{uid}-add" class="field" bind:value={adding} onchange={() => add(adding)}>
            <option value="">Choose a profile</option>
            {#each unchanged as p (p.id)}<option value={p.id}>{p.id}{p.description ? ` (${p.description})` : ''}</option>{/each}
          </select>
        </div>
      {:else if canEdit && profiles !== null && profiles.length === 0}
        <p class="np-note">There are no transcode profiles yet.</p>
      {/if}
    </div>
  </div>
</FormSection>

<style>
  .np-h {
    margin: 0 0 var(--s-2);
    font-size: var(--t-body);
    font-weight: 600;
  }
  .tc-change {
    gap: var(--s-4);
  }
  .tc-head {
    display: flex;
    justify-content: space-between;
    align-items: flex-start;
    gap: var(--s-3);
  }
  .tc-sum {
    display: block;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .tc-unit {
    color: var(--ink-3);
    font-weight: 400;
  }
  .tc-renditions input {
    width: 100%;
    max-width: 140px;
  }
  .tc-add {
    max-width: 360px;
  }
</style>
