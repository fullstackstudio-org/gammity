<script lang="ts">
  // The page of one stream: a header every tab shares, ten tabs (Overview, Inputs, Processing,
  // Transcoding, DVR, Outputs, Cluster (only with a cluster or link peers), Settings, Analysis, Sessions) and a bar at the bottom that collects the unsaved changes of
  // all tabs. The state comes live over the WebSocket (see ./state.svelte.ts); the settings are
  // edited in place in the tabs through one edit session (lib/editsession.svelte.ts), and every
  // write goes through its review dialog.
  import { onMount, type ComponentProps } from 'svelte';
  import { auth } from '../../lib/auth.svelte';
  import { EditSession } from '../../lib/editsession.svelte';
  import { streamKind } from '../../lib/editkinds';
  import { live } from '../../lib/live.svelte';
  import { clusterPresent } from '../../lib/nav';
  import { router, streamHref, streamTabs, type StreamTab } from '../../lib/router.svelte';
  import { deleteStream } from '../../lib/streamactions';
  import DeleteReview from '../../lib/components/DeleteReview.svelte';
  import EditBar from '../../lib/components/EditBar.svelte';
  import EditNotices from '../../lib/components/EditNotices.svelte';
  import LinkDerived from '../../lib/components/LinkDerived.svelte';
  import EmptyState from '../../lib/components/EmptyState.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import PageHeader from '../../lib/components/PageHeader.svelte';
  import StreamSuggestions from '../../lib/components/StreamSuggestions.svelte';
  import Tabs from '../../lib/components/Tabs.svelte';
  import Analysis from './Analysis.svelte';
  import Cluster from './Cluster.svelte';
  import Dvr from './Dvr.svelte';
  import Header from './Header.svelte';
  import Inputs from './Inputs.svelte';
  import Outputs from './Outputs.svelte';
  import Overview from './Overview.svelte';
  import StreamPlayer from './StreamPlayer.svelte';
  import Processing from './Processing.svelte';
  import Sessions from './Sessions.svelte';
  import Settings from './Settings.svelte';
  import Transcoding from './Transcoding.svelte';
  import { StreamState } from './state.svelte';

  let { id, tab }: { id: string; tab: StreamTab } = $props();

  // svelte-ignore state_referenced_locally
  const watched = id;
  // svelte-ignore state_referenced_locally
  const s = new EditSession(streamKind, 'edit', watched);
  s.goTab = (t) => (window.location.hash = streamHref(watched, t as StreamTab));
  $effect(() => s.syncCtx());
  // svelte-ignore state_referenced_locally
  const st = new StreamState(watched, s);

  onMount(() => {
    void s.load();
    // A form with unsaved changes asks before the page is left; moving between the tabs is fine.
    const here = streamHref(watched);
    const stay = (next: string) => next === here || next.startsWith(`${here}/`) || next.startsWith(`${here}?`);
    return router.guardLeave((next) => !s.dirty || stay(next) || window.confirm('Discard your unsaved changes?'));
  });

  // The live player belongs to the page, not to a tab: one instance is mounted for the whole stay on
  // this stream, and put into the Overview on that tab or into the floating mini player on the
  // others, so it keeps playing when the viewer changes tabs. Leaving the stream page destroys it.
  let dock = $state<HTMLDivElement>();
  let host = $state<HTMLDivElement>();
  let player = $state<ComponentProps<typeof StreamPlayer>['player']>();
  let phase = $state('idle');
  const mini = $derived(tab !== 'overview');
  /** The mini player shows only while the stream plays (or is loading to play), not when paused or stopped. */
  const miniShown = $derived(mini && (phase === 'playing' || phase === 'loading'));
  $effect(() => {
    if (!host || !dock) return;
    const target = tab === 'overview' && st.playerSlot ? st.playerSlot : dock;
    if (host.parentElement !== target) {
      target.appendChild(host);
      player?.rehomed();
    }
  });

  const row = $derived(st.row);
  const detail = $derived(st.detail);
  const gone = $derived(st.missing || s.missing);
  const settingsTab = $derived(streamTabs.find((t) => t.key === tab)?.settings === true);

  /** The Cluster tab shows only with a cluster or link peers; without one its settings stay in Settings (placement) and Outputs (replication). */
  const clustered = $derived(clusterPresent(live.configRaw));
  const topKey = (p: string) => p.split(/[.[]/)[0];
  const changedAt = (key: string) => s.changes.some((p) => topKey(p) === key);
  const tabItems = $derived(
    streamTabs
      .filter((t) => t.key !== 'cluster' || clustered || tab === 'cluster')
      .map((t) => {
        // Hidden Cluster tab: its two settings are drawn in Settings and Outputs, so those carry the dot and the problems.
        const home = clustered ? undefined : t.key === 'settings' ? 'placement' : t.key === 'outputs' ? 'cluster' : undefined;
        return {
          key: t.key,
          label: t.label,
          count: t.key === 'sessions' ? (row?.sessions ?? 0) : undefined,
          dirty: s.dirtyTabs.has(t.key) || (!!home && changedAt(home)),
          problems: s.problemsIn(t.key) + (home ? (s.ctx?.under(home) ?? 0) : 0),
        };
      }),
  );

  /** The review of the delete: the stored stream against nothing, sent with the revision it was read at. */
  let del = $state<DeleteReview | undefined>();
  let removing = $state(false);
  async function remove(revision: string): Promise<boolean> {
    if (!row) return false;
    removing = true;
    const done = await deleteStream(watched, row.name, revision);
    removing = false;
    return done;
  }
</script>

{#snippet lead()}
  <Header {st} ondelete={() => void del?.start()} />
{/snippet}

{#snippet tabsRow()}
  <Tabs items={tabItems} current={tab} href={(k) => streamHref(watched, k as StreamTab)} label="Stream sections" />
{/snippet}

{#snippet removeBtn()}
  {#if auth.canAdmin && live.canEditConfig}
    <button type="button" class="btn danger" disabled={removing} onclick={() => void del?.start()}><Icon name="trash" size={15} /> Delete stream</button>
  {/if}
{/snippet}

<PageHeader
  plain
  crumbs={[
    { label: 'Streams', href: '#/streams' },
    { label: row?.name ?? id, href: !gone && tab !== 'overview' ? streamHref(watched) : undefined },
    ...(!gone && tab !== 'overview' ? [{ label: streamTabs.find((t) => t.key === tab)?.label ?? '' }] : []),
  ]}
  lead={gone ? undefined : lead}
  tabs={gone ? undefined : tabsRow}
/>

<div class="dock" class:shown={miniShown} bind:this={dock} role="region" aria-label="Mini player">
  <div class="host" bind:this={host}>
    {#if row && detail}<StreamPlayer {st} {s} compact={mini} bind:player onphase={(p) => (phase = p)} />{/if}
  </div>
  {#if miniShown}
    <div class="minibtns">
      <a class="mb" href={streamHref(watched)} aria-label="Back to Overview" title="Back to Overview">
        <Icon name="back" size={14} />
      </a>
      <button type="button" class="mb" aria-label="Close the player" title="Close the player" onclick={() => player?.close()}>
        <Icon name="close" size={14} />
      </button>
    </div>
  {/if}
</div>

<div class="pg" class:stale={live.stale}>
  {#if gone}
    <EmptyState title="This stream does not exist." text="It may have been removed from the config." art="not-found">
      <a class="btn primary" href="#/streams">Back to the streams</a>
    </EmptyState>
  {:else if !row && !detail}
    <p class="t-meta" aria-busy="true">{st.failure ?? 'Loading stream.'}</p>
  {:else}
    {#if st.failure}
      <div class="notice" role="alert">Could not load the details: {st.failure}. Check that gammity is still running.</div>
    {/if}
    {#if settingsTab}<EditNotices {s} />{/if}
    {#if row && (row.origin || row.derived?.length)}<LinkDerived {row} />{/if}
    <StreamSuggestions {s} {tab} pids={detail?.output_analyzer.pids.map((p) => String(p.pid)) ?? []} />

    {#if tab === 'overview'}
      <Overview {st} />
    {:else if tab === 'inputs'}
      <Inputs {st} />
    {:else if tab === 'outputs'}
      <Outputs {st} />
    {:else if tab === 'cluster'}
      <Cluster {st} />
    {:else if tab === 'processing'}
      <Processing {st} />
    {:else if tab === 'transcoding'}
      <Transcoding {st} />
    {:else if tab === 'analysis'}
      <Analysis {st} />
    {:else if tab === 'dvr'}
      <Dvr {st} />
    {:else if tab === 'settings'}
      <Settings {st} />
    {:else if tab === 'sessions'}
      <Sessions {st} />
    {/if}

    <EditBar {s} remove={auth.canAdmin && live.canEditConfig ? removeBtn : undefined} />
  {/if}
</div>

{#snippet deleteNote()}
  <p>
    <strong>{row?.name ?? id}</strong> and its {row?.outputs_total ?? 0} {row?.outputs_total === 1 ? 'output' : 'outputs'} are removed from the config.
    {#if (row?.sessions ?? 0) > 0}{row?.sessions} {row?.sessions === 1 ? 'viewer is' : 'viewers are'} watching it now and will be disconnected.{/if}
    The config history keeps the previous version.
  </p>
{/snippet}
<DeleteReview bind:this={del} base="/streams" id={watched} noun="stream" note={deleteNote} remove={remove} ondeleted={() => (window.location.hash = '#/streams')} />

<style>
  .notice {
    padding: var(--s-3) var(--s-4);
    border: 1px solid color-mix(in srgb, var(--warn) 45%, var(--line));
    border-radius: var(--r-control);
    background: var(--warn-tint);
  }
  /* The floating mini player: above the save bar, bottom right. Empty (and invisible) on the Overview. */
  .dock {
    display: none;
  }
  .dock.shown {
    position: fixed;
    right: 16px;
    bottom: 84px;
    z-index: 30;
    display: block;
    width: min(320px, calc(100vw - 32px));
    border-radius: var(--r-panel);
    box-shadow: var(--shadow-float);
  }
  .minibtns {
    position: absolute;
    top: 6px;
    right: 6px;
    display: flex;
    gap: 4px;
    opacity: 0;
    transition: opacity 0.2s;
  }
  .dock:hover .minibtns,
  .dock:focus-within .minibtns {
    opacity: 1;
  }
  .mb {
    display: grid;
    place-items: center;
    width: 26px;
    height: 26px;
    padding: 0;
    border: 0;
    border-radius: var(--r-control);
    background: rgb(8 12 22 / 0.7);
    color: #fff;
    cursor: pointer;
  }
  .mb:hover {
    background: rgb(8 12 22 / 0.9);
  }
  .mb:focus-visible {
    outline: 2px solid #fff;
    outline-offset: 1px;
  }
  .pg {
    display: flex;
    flex-direction: column;
    gap: var(--page-gap);
  }
</style>
