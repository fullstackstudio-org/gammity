<script lang="ts">
  // Transcoders: the running transcoders with their pipeline and renditions, the profiles, and what
  // this node's ffmpeg and GPUs can do. One edit session (the `transcoders` and `transcode_profiles`
  // of the config, plus the streams a ladder adds) is shared by the list, the profiles and the
  // transcoder pages, and every write goes through the review dialog.
  import { onMount } from 'svelte';
  import { auth } from '../lib/auth.svelte';
  import { live } from '../lib/live.svelte';
  import { router, transcoderHref, transcodersHref } from '../lib/router.svelte';
  import { streamsTabs } from '../lib/nav';
  import { TranscodeEdit } from '../lib/transcode/edit.svelte';
  import { freeId } from '../lib/transcode/ladder';
  import { transcodeLive } from '../lib/transcode/live.svelte';
  import { summary } from '../lib/transcode/caps';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import CapabilitiesPanel from '../lib/components/transcode/CapabilitiesPanel.svelte';
  import LadderDialog from '../lib/components/transcode/LadderDialog.svelte';
  import ProfilesPanel from '../lib/components/transcode/ProfilesPanel.svelte';
  import TranscodeBar from '../lib/components/transcode/TranscodeBar.svelte';
  import TranscoderList from '../lib/components/transcode/TranscoderList.svelte';
  import TranscoderDetail from './TranscoderDetail.svelte';

  const s = new TranscodeEdit();

  let ladderOpen = $state(false);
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

  const sectionTabs = $derived(streamsTabs('/transcoders'));

  /** Entries of the draft that are not stored yet: shown in the list as "not saved yet". */
  const unsaved = $derived(
    ((s.draft.transcoders as { id: string; source?: string }[]) ?? []).filter(
      (t) => !((s.baseObj.transcoders as { id: string }[] | undefined) ?? []).some((b) => b.id === t.id),
    ),
  );

  function addTranscoder() {
    const ids = ((s.draft.transcoders as { id: string }[]) ?? []).map((t) => t.id);
    const id = freeId('transcoder', ids);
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
    { key: 'live', label: 'Transcoders' },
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
    <TranscoderDetail {s} id={router.transcoderId} tab={router.transcoderTab} {caps} />
  {/key}
{:else}
  <PageHeader title="Transcoders" context={caps ? summary(caps) : 'Decode once, encode a ladder of renditions with ffmpeg.'} tabs={sectionRow}>
    {#snippet actions()}
      <div class="seg" role="group" aria-label="Transcoder views">
        {#each views as v (v.key)}
          <button type="button" aria-pressed={viewKey === v.key} onclick={() => go(v.key)}>{v.label}</button>
        {/each}
      </div>
      {#if s.editable && auth.canAdmin}
        <button type="button" class="btn primary" onclick={addTranscoder}><Icon name="plus" size={15} /> New transcoder</button>
        <button type="button" class="btn" onclick={() => openLadder()}>Create ladder</button>
      {:else if !live.canEditConfig && auth.canAdmin}
        <span class="t-small" role="note">The configuration is read-only on this server, so transcoders cannot be added or edited here.</span>
      {/if}
    {/snippet}
  </PageHeader>

  <div class="pg" class:stale={live.stale}>
    {#if view === 'profiles'}
      <ProfilesPanel {s} {caps} onladder={(profile) => openLadder({ profile })} />
    {:else if view === 'capabilities'}
      <CapabilitiesPanel />
    {:else}
      <TranscoderList {unsaved} />
    {/if}
    <TranscodeBar {s} />
  </div>
{/if}

<LadderDialog bind:open={ladderOpen} {s} {caps} initial={ladderInitial} />

<style>
  .seg {
    margin-right: 4px;
  }
</style>
