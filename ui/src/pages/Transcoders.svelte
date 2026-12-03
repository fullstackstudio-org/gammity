<script lang="ts">
  // Transcoded streams (the Transcoders tab before 2026-12-03): the one overview of all transcoding, of both models (a stream that is transcoded
  // itself, and separate rendition streams made by a transcoder), with their pipeline and
  // renditions, the profiles, and what this node's ffmpeg and GPUs can do. One edit session (the
  // `transcoders` and `transcode_profiles` of the config, plus the streams the helper changes) is
  // shared by the list, the profiles and the transcoder pages, and every write goes through the
  // review dialog. "Transcode streams" transcodes the stream itself; the separate-streams model is
  // offered only where the server says so (decision of 2026-12-01).
  import { onMount } from 'svelte';
  import { auth } from '../lib/auth.svelte';
  import { live } from '../lib/live.svelte';
  import { router, streamHref, transcoderHref, transcodersHref } from '../lib/router.svelte';
  import { multiplexesTabShown, streamsTabs } from '../lib/nav';
  import { TranscodeEdit } from '../lib/transcode/edit.svelte';
  import { numberedId } from '../lib/ids';
  import { transcodeLive } from '../lib/transcode/live.svelte';
  import { summary } from '../lib/transcode/caps';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import CapabilitiesPanel from '../lib/components/transcode/CapabilitiesPanel.svelte';
  import ConvertDialog from '../lib/components/transcode/ConvertDialog.svelte';
  import TranscodeStreamsDialog from '../lib/components/transcode/TranscodeStreamsDialog.svelte';
  import { SEPARATE_CREATES, afterConvert, separateOffered } from '../lib/transcode/overview';
  import type { Conversion } from '../lib/transcode/types';
  import ProfilesPanel from '../lib/components/transcode/ProfilesPanel.svelte';
  import TranscodeBar from '../lib/components/transcode/TranscodeBar.svelte';
  import TranscoderList from '../lib/components/transcode/TranscoderList.svelte';
  import TranscoderDetail from './TranscoderDetail.svelte';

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
  const separate = $derived(separateOffered(caps));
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

  function addTranscoder() {
    const ids = ((s.draft.transcoders as { id: string }[]) ?? []).map((t) => t.id);
    const id = numberedId('transcoder', ids);
    const firstStream = (s.streams as { id: string; inputs?: { type: string }[] }[]).find((st) => !(st.inputs ?? []).some((i) => i.type === 'transcode'));
    s.add('transcoders', {
      id,
      source: firstStream?.id ?? '',
      renditions: [{ id: '720p', video: { codec: 'h264', width: 1280, height: 720, bitrate_kbps: 2800 } }],
    });
    window.location.hash = transcoderHref(id, 'settings');
  }

  function openLadder(initial?: { profile?: string | null; sources?: string[] }) {
    ladderInitial = initial;
    ladderOpen = true;
  }

  const views = [
    { key: 'live', label: 'Jobs' },
    { key: 'profiles', label: 'Profiles' },
    { key: 'capabilities', label: 'Capabilities and GPUs' },
  ] as const;
  const viewKey = $derived(view === 'profiles' ? 'profiles' : view === 'capabilities' ? 'capabilities' : 'live');
  function go(k: (typeof views)[number]['key']) {
    window.location.hash = k === 'live' ? transcodersHref() : transcodersHref(k);
  }
</script>

{#snippet sectionRow()}
  <Tabs items={sectionTabs.map((t) => ({ key: t.key, label: t.label }))} current="transcoders" href={(k) => sectionTabs.find((t) => t.key === k)?.href ?? '#/streams'} label="Streams sections" />
{/snippet}

{#if view === 'detail' && router.transcoderId}
  {#key router.transcoderId}
    <TranscoderDetail {s} id={router.transcoderId} tab={router.transcoderTab} {caps} onconvert={canConvert ? convert : undefined} />
  {/key}
{:else}
  <PageHeader title="Transcoded streams" context={caps ? summary(caps) : 'Decode once, encode a ladder of renditions with ffmpeg.'} tabs={sectionRow}>
    {#snippet actions()}
      <div class="seg" role="group" aria-label="Transcoded stream views">
        {#each views as v (v.key)}
          <button type="button" aria-pressed={viewKey === v.key} onclick={() => go(v.key)}>{v.label}</button>
        {/each}
      </div>
      {#if s.editable && auth.canAdmin}
        <button type="button" class="btn primary" onclick={() => openLadder()}><Icon name="plus" size={15} /> New transcoded stream</button>
        {#if separate}
          <button type="button" class="btn" title={SEPARATE_CREATES} onclick={addTranscoder}>New rendition streams</button>
        {/if}
      {:else if !live.canEditConfig && auth.canAdmin}
        <span class="t-small" role="note">The configuration is read-only on this server, so transcoded streams cannot be added or edited here.</span>
      {/if}
    {/snippet}
  </PageHeader>

  <div class="pg" class:stale={live.stale}>
    <p class="intro">Make new streams from a source in other qualities or codecs; to change a stream itself, use its Transcoding tab.</p>
    {#if view === 'profiles'}
      <ProfilesPanel {s} {caps} onladder={(profile) => openLadder({ profile })} />
    {:else if view === 'capabilities'}
      <CapabilitiesPanel />
    {:else}
      {#if separateNote}<p class="t-small sepnote" role="note">{separateNote}</p>{/if}
      <TranscoderList {unsaved} gpus={gpuIds} onconvert={canConvert ? convert : undefined} oncreate={s.editable && auth.canAdmin ? () => openLadder() : undefined} />
    {/if}
    <TranscodeBar {s} />
  </div>
{/if}

<TranscodeStreamsDialog bind:open={ladderOpen} {s} {caps} initial={ladderInitial} />
<ConvertDialog bind:open={convertOpen} target="inline" id={convertId} onsaved={converted} />

<style>
  .seg {
    margin-right: 4px;
  }
  .intro {
    margin: 0 0 var(--s-3);
    color: var(--ink-2);
  }
  .sepnote {
    margin: 0 0 var(--s-3);
    color: var(--ink-2);
  }
</style>
