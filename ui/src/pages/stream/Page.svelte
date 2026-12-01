<script lang="ts">
  // The page of one stream: a header every tab shares, six tabs (Overview, Inputs, Outputs,
  // Processing, Analysis, Sessions) and a bar at the bottom that collects the unsaved changes of
  // all tabs. The state comes live over the WebSocket (see ./state.svelte.ts); the settings are
  // edited in place in the tabs through one edit session (lib/editsession.svelte.ts), and every
  // write goes through its review dialog.
  import { onMount } from 'svelte';
  import { auth } from '../../lib/auth.svelte';
  import { EditSession } from '../../lib/editsession.svelte';
  import { streamKind } from '../../lib/editkinds';
  import { live } from '../../lib/live.svelte';
  import { router, streamHref, streamTabs, type StreamTab } from '../../lib/router.svelte';
  import { deleteStream } from '../../lib/streamactions';
  import DeleteReview from '../../lib/components/DeleteReview.svelte';
  import EditBar from '../../lib/components/EditBar.svelte';
  import EditNotices from '../../lib/components/EditNotices.svelte';
  import EmptyState from '../../lib/components/EmptyState.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import PageHeader from '../../lib/components/PageHeader.svelte';
  import StreamSuggestions from '../../lib/components/StreamSuggestions.svelte';
  import Tabs from '../../lib/components/Tabs.svelte';
  import Analysis from './Analysis.svelte';
  import Header from './Header.svelte';
  import Inputs from './Inputs.svelte';
  import Outputs from './Outputs.svelte';
  import Overview from './Overview.svelte';
  import Processing from './Processing.svelte';
  import Sessions from './Sessions.svelte';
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

  const row = $derived(st.row);
  const detail = $derived(st.detail);
  const gone = $derived(st.missing || s.missing);
  const settingsTab = $derived(streamTabs.find((t) => t.key === tab)?.settings === true);

  const tabItems = $derived(
    streamTabs.map((t) => ({
      key: t.key,
      label: t.label,
      count: t.key === 'sessions' ? (row?.sessions ?? 0) : undefined,
      dirty: s.dirtyTabs.has(t.key),
      problems: s.problemsIn(t.key),
    })),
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
    {#if row?.origin}
      <div class="notice" role="note">
        Derived by {row.origin.reason} of the gammity link{row.origin.providers?.length ? ` from ${row.origin.providers.join(', ')}` : ''}. It is not in the config file and is read-only here: change the rule, or add a stream with the same id to override it.
      </div>
    {:else if row?.derived?.length}
      <div class="notice" role="note">
        Taken over from the gammity link (read-only, not in the config file):
        {row.derived.map((p) => `${p.kind} ${p.id} (${p.origin.reason})`).join('; ')}.
      </div>
    {/if}
    <StreamSuggestions {s} {tab} pids={detail?.output_analyzer.pids.map((p) => String(p.pid)) ?? []} />

    {#if tab === 'overview'}
      <Overview {st} />
    {:else if tab === 'inputs'}
      <Inputs {st} />
    {:else if tab === 'outputs'}
      <Outputs {st} />
    {:else if tab === 'processing'}
      <Processing {st} />
    {:else if tab === 'analysis'}
      <Analysis {st} />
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
  .pg {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
</style>
