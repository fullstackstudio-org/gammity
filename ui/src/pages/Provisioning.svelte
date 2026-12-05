<script lang="ts">
  // Provisioning: connect a channel list, see what would change and apply it. A source asks a
  // hook for the provider's channels; the page shows the proposal per source (New, Changed, Gone,
  // Cannot apply) and nothing changes until it is applied (or the source is set to apply by
  // itself). Streams a source made carry a small "from <source>" badge in the Streams list.
  import { onMount } from 'svelte';
  import { auth } from '../lib/auth.svelte';
  import { live } from '../lib/live.svelte';
  import { provisioning } from '../lib/provisioning.svelte';
  import { toasts } from '../lib/toast.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import ProvisionSource from '../lib/components/ProvisionSource.svelte';
  import ProvisioningSourceDialog from '../lib/components/ProvisioningSourceDialog.svelte';
  import ReadOnlyNote from '../lib/components/ReadOnlyNote.svelte';

  const canEdit = $derived(auth.canAdmin && live.canEditConfig);
  let adding = $state(false);

  onMount(() => {
    void provisioning.load();
    live.watchProvisioning();
    return () => live.unwatchProvisioning();
  });

  // The server says something changed (a run ended, a proposal changed, a change was applied).
  let seen: number | null = null;
  $effect(() => {
    const rev = live.provisioningRevision;
    if (rev === null || rev === seen) return;
    const first = seen === null;
    seen = rev;
    if (!first) void provisioning.load();
  });

  /** The source was saved: ask the hook once so its proposal is there at once. */
  async function added(id: string) {
    toasts.show('ok', `Source ${id} added.`);
    await provisioning.load();
    try {
      await provisioning.run(id);
    } catch {
      /* the card shows why the hook did not answer */
    }
  }
</script>

<PageHeader title="Provisioning" context="Streams made and kept in step from a channel list at your provider, and their names and logos kept in step with your CMS.">
  {#snippet actions()}
    <button type="button" class="btn primary" disabled={!canEdit} title={canEdit ? undefined : 'Only administrators change the config'} onclick={() => (adding = true)}>
      <Icon name="plus" size={15} /> Add source
    </button>
  {/snippet}
</PageHeader>

<div class="pg" class:stale={live.stale}>
  {#if !auth.canAdmin}<ReadOnlyNote />{/if}
  {#if provisioning.failure}
    <div class="panel alert" role="alert">{provisioning.failure}</div>
  {/if}

  {#if !provisioning.loaded}
    <p class="t-small" aria-busy="true">Loading the sources.</p>
  {:else if provisioning.sources.length === 0}
    <EmptyState art="streams" title="No source yet." text="A source asks a hook for your channel list and proposes the streams to add, change or turn off, or for the names and logos of the streams you have. You review it before anything changes.">
      <button type="button" class="btn primary" disabled={!canEdit} onclick={() => (adding = true)}><Icon name="plus" size={15} /> Add source</button>
    </EmptyState>
  {:else}
    <div class="fs-list">
      {#each provisioning.sources as s (s.id)}
        <ProvisionSource source={s} proposal={provisioning.proposals[s.id]} />
      {/each}
    </div>
  {/if}
</div>

<ProvisioningSourceDialog bind:open={adding} onadded={(id) => void added(id)} />

<style>
  .pg {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    padding-top: var(--s-3);
  }
  .alert {
    padding: 8px 12px;
    font-size: var(--t-meta);
  }
</style>
