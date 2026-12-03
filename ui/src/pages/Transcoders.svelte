<script lang="ts">
  // Transcoded streams (the Transcoders tab before 2026-12-03): the one overview of all transcoding, of both models (a stream that is transcoded
  // itself, and separate rendition streams made by a transcoder), with their pipeline and
  // renditions and the profiles. What this node's ffmpeg and GPUs can do lives in Settings, System. One edit session (the
  // `transcoders` and `transcode_profiles` of the config, plus the streams the helper changes) is
  // shared by the list, the profiles and the transcoder pages, and every write goes through the
  // review dialog. "New transcoded stream" makes separate rendition streams only; transcoding a stream itself
  // is its own Transcoding tab (decision of 2026-12-03).
  import { onMount } from 'svelte';
  import { auth } from '../lib/auth.svelte';
  import { live } from '../lib/live.svelte';
  import { router, streamHref, transcoderHref, transcodersHref } from '../lib/router.svelte';
  import { multiplexesTabShown, streamsTabs } from '../lib/nav';
  import { TranscodeEdit } from '../lib/transcode/edit.svelte';
  import { transcodeLive } from '../lib/transcode/live.svelte';
  import { summary } from '../lib/transcode/caps';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import ConvertDialog from '../lib/components/transcode/ConvertDialog.svelte';
  import TranscodeStreamsDialog from '../lib/components/transcode/TranscodeStreamsDialog.svelte';
  import { afterConvert } from '../lib/transcode/overview';
  import type { Conversion } from '../lib/transcode/types';
  import ProfilesPanel from '../lib/components/transcode/ProfilesPanel.svelte';
  import TranscodeBar from '../lib/components/transcode/TranscodeBar.svelte';
  import TranscoderList from '../lib/components/transcode/TranscoderList.svelte';
  import TranscoderDetail from './TranscoderDetail.svelte';
  import TcSummary from '../lib/components/transcode/TcSummary.svelte';
  import Toolbar from '../lib/components/Toolbar.svelte';
  import { NO_FILTER, buildRows, deviceChoices, filterRows, filtersSet, rowName, searchMatches, stateGroup, type ListFilter, type StateGroup } from '../lib/transcode/overview';

  const s = new TranscodeEdit();

  let ladderOpen = $state(false);
  let convertOpen = $state(false);
  let convertId = $state('');
  let ladderInitial = $state<{ profile?: string | null; sources?: string[] } | undefined>(undefined);

  onMount(() => {
    void s.load();
    void transcodeLive.loadCaps();
    const stop = transcodeLive.watch();
    return stop;
  });

  $effect(() => {
    s.syncCtx();
  });

  // Leaving the page with unsaved edits asks first (the other pages of the shell keep them).
  $effect(() => {
    const off = router.guardLeave((next) => !s.dirty || next.startsWith('#/transcoders') || window.confirm('Discard your unsaved changes?'));
    return off;
  });

  const view = $derived(router.transcodersView);
  const caps = $derived(transcodeLive.caps);

  const sectionTabs = $derived(streamsTabs('/transcoders', true, multiplexesTabShown(live.configRaw)));
  const separateNote = $derived(caps?.separate_streams?.note ?? null);
  const gpuIds = $derived((caps?.gpus ?? []).map((g) => g.id));

  /** Converting rewrites the stored config, so it starts from a clean session. */
  const canConvert = $derived(s.editable && auth.canAdmin && !s.dirty);
  function convert(id: string) {
    convertId = id;
    convertOpen = true;
  }
  function converted(c: Conversion) {
    const to = afterConvert(c);
    window.location.hash = to.kind === 'stream' ? streamHref(to.id, 'transcoding') : transcoderHref(to.id);
    void s.load();
  }

  /** Entries of the draft that are not stored yet: shown in the list as "not saved yet". */
  const unsaved = $derived(
    ((s.draft.transcoders as { id: string; source?: string }[]) ?? []).filter(
      (t) => !((s.baseObj.transcoders as { id: string }[] | undefined) ?? []).some((b) => b.id === t.id),
    ),
  );

  function openLadder(initial?: { profile?: string | null; sources?: string[] }) {
    ladderInitial = initial;
    ladderOpen = true;
  }

  const kindOptions = [
    { key: 'all', label: 'All' },
    { key: 'stream', label: 'In the stream itself' },
    { key: 'separate', label: 'Separate streams' },
  ] as const;
  let search = $state('');
  let filter = $state<ListFilter>({ ...NO_FILTER });
  let group = $state<StateGroup | 'all'>('all');

  const rows = $derived(buildRows(transcodeLive.list, unsaved));
  const devices = $derived(deviceChoices(rows, gpuIds));
  const shown = $derived(filterRows(rows, filter).filter((r) => (group === 'all' || stateGroup(r.state) === group) && searchMatches(r, search)));
  const summaryItems = $derived(
    rows.map((r) => ({ id: r.id, state: r.state, name: rowName(r), href: r.kind === 'inline' && r.stream ? streamHref(r.stream, 'transcoding') : transcoderHref(r.id) })),
  );

  const views = [
    { key: 'live', label: 'Jobs' },
    { key: 'profiles', label: 'Profiles' },
  ] as const;
  const viewKey = $derived(view === 'profiles' ? 'profiles' : 'live');
  function go(k: (typeof views)[number]['key']) {
    window.location.hash = k === 'live' ? transcodersHref() : transcodersHref(k);
  }
</script>

{#snippet sectionRow()}
  <Tabs items={sectionTabs.map((t) => ({ key: t.key, label: t.label }))} current="transcoders" href={(k) => sectionTabs.find((t) => t.key === k)?.href ?? '#/streams'} label="Streams sections" />
{/snippet}

{#snippet filterPanel()}
  <div class="flt" role="group" aria-label="Filter the transcoded streams">
    <div class="seg" role="group" aria-label="Kind">
      {#each kindOptions as k (k.key)}
        <button type="button" aria-pressed={filter.kind === k.key} onclick={() => (filter = { ...filter, kind: k.key })}>{k.label}</button>
      {/each}
    </div>
    <label class="fld">
      <span class="t-label">GPU</span>
      <select class="field" bind:value={filter.gpu}>
        <option value="">Any GPU</option>
        <option value="none">No GPU (software)</option>
        {#each devices as d (d)}<option value={d}>{d}</option>{/each}
      </select>
    </label>
    {#if filtersSet(filter) > 0}
      <button type="button" class="btn small" onclick={() => (filter = { ...NO_FILTER })}>Clear filters</button>
    {/if}
  </div>
{/snippet}

{#snippet trailing()}
  <div class="seg" role="group" aria-label="Transcoded stream views">
    {#each views as v (v.key)}
      <button type="button" aria-pressed={viewKey === v.key} onclick={() => go(v.key)}>{v.label}</button>
    {/each}
  </div>
{/snippet}

{#snippet primary()}
  <button type="button" class="btn primary" onclick={() => openLadder()}><Icon name="plus" size={15} /> New transcoded stream</button>
{/snippet}

{#if view === 'detail' && router.transcoderId}
  {#key router.transcoderId}
    <TranscoderDetail {s} id={router.transcoderId} tab={router.transcoderTab} {caps} onconvert={canConvert ? convert : undefined} />
  {/key}
{:else}
  <PageHeader title="Transcoded streams" context={caps ? summary(caps) : 'Decode once, encode a ladder of renditions with ffmpeg.'} tabs={sectionRow} />

  <div class="pg" class:stale={live.stale}>
    <p class="t-small lead">
      Make new streams from a source in other qualities or codecs. To transcode a stream itself, open its <a href="#/streams">Transcoding tab</a> from the stream list.
    </p>
    {#if separateNote}<p class="t-small lead" role="note">{separateNote}</p>{/if}
    {#if !live.canEditConfig && auth.canAdmin}
      <p class="t-small lead" role="note">The configuration is read-only on this server, so transcoded streams cannot be added or edited here.</p>
    {/if}
    {#if viewKey === 'live' && rows.length > 0}
      <TcSummary items={summaryItems} {group} ongroup={(g) => (group = g)} />
    {/if}
    <div class="bar">
      <Toolbar bind:query={search} placeholder={viewKey === 'live' ? 'Search name, source, device, rendition' : 'Search profiles'} searchLabel="Search transcoded streams" filters={viewKey === 'live' && rows.length > 1 ? filterPanel : undefined} activeFilters={filtersSet(filter)} {trailing} primary={s.editable && auth.canAdmin ? primary : undefined} />
    </div>
    {#if view === 'profiles'}
      <ProfilesPanel {s} {caps} {search} onladder={(profile) => openLadder({ profile })} />
    {:else}
      <TranscoderList rows={shown} total={rows.length} onconvert={canConvert ? convert : undefined} oncreate={s.editable && auth.canAdmin ? () => openLadder() : undefined} />
    {/if}
    <TranscodeBar {s} />
  </div>
{/if}

<TranscodeStreamsDialog bind:open={ladderOpen} {s} {caps} initial={ladderInitial} only="separate" />
<ConvertDialog bind:open={convertOpen} target="inline" id={convertId} onsaved={converted} />

<style>
  .lead {
    margin: 0;
    max-width: 70ch;
    color: var(--ink-3);
  }
  .lead a {
    color: inherit;
    text-decoration: underline;
  }
  .bar :global(.tb) {
    gap: var(--s-3) var(--s-4);
  }
  .bar :global(.trail),
  .bar :global(.prim) {
    gap: var(--s-3);
  }
  .bar :global(.search) {
    flex-basis: 380px;
  }
  .bar :global(.field.compact),
  .bar :global(.btn) {
    min-height: 36px;
  }
  .bar :global(.seg button) {
    min-height: 32px;
    padding: 4px 12px;
  }
  .flt {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-3);
    padding: var(--s-3);
  }
  .fld {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
</style>
