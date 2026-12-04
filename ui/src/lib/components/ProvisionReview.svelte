<script lang="ts">
  // What applying a proposal does, shown before it is written: the change plan of the server for
  // the chosen keys (what restarts, what is refused) and the items in a few words. The same plan
  // block the other config changes show. Nothing is written until "Apply".
  import type { ProvisioningItem, ProvisioningProposal } from '../api-types';
  import { errorText } from '../api';
  import { confirmLabel } from '../plan';
  import { provisioning } from '../provisioning.svelte';
  import { itemWords, summaryWords } from '../provisionview';
  import ImpactBlock from './ImpactBlock.svelte';
  import Modal from './Modal.svelte';

  let {
    open = $bindable(false),
    source,
    keys,
    items,
    saving = false,
    onconfirm,
  }: {
    open: boolean;
    source: string;
    /** The channel keys to apply. */
    keys: string[];
    /** The items of the proposal (the review lists the ones named in `keys`). */
    items: ProvisioningItem[];
    saving?: boolean;
    onconfirm: () => void;
  } = $props();

  let proposal = $state.raw<ProvisioningProposal | null>(null);
  let loading = $state(false);
  let failure = $state<string | null>(null);

  $effect(() => {
    if (!open) {
      proposal = null;
      failure = null;
      return;
    }
    let alive = true;
    loading = true;
    failure = null;
    provisioning
      .planFor(source, keys)
      .then((p) => {
        if (alive) proposal = p;
      })
      .catch((e) => {
        if (alive) failure = errorText(e);
      })
      .finally(() => {
        if (alive) loading = false;
      });
    return () => {
      alive = false;
    };
  });

  const chosen = $derived(items.filter((i) => keys.includes(i.key)));
  const plan = $derived(proposal?.plan ?? null);
  const invalid = $derived(plan?.validation?.valid === false);
  const problems = $derived(plan?.validation?.problems ?? []);
  const label = $derived(confirmLabel(plan, `Apply ${chosen.length === 1 ? '1 change' : `${chosen.length} changes`}`));
</script>

<Modal title="Apply to {source}" bind:open>
  <div class="review">
    <p class="t-small">Applies {summaryWords(chosen)} in one save. Nothing else changes.</p>
    <ul class="items" aria-label="What is applied">
      {#each chosen.slice(0, 8) as i (i.key)}
        <li><span class="mono">{i.stream}</span> <span class="what">{itemWords(i)}</span></li>
      {/each}
      {#if chosen.length > 8}<li class="what">and {chosen.length - 8} more</li>{/if}
    </ul>
    {#if loading}
      <p class="t-small" aria-busy="true">Checking what this does to the running channels.</p>
    {:else if failure}
      <div class="panel alert" role="alert">{failure}</div>
    {:else if plan}
      <ImpactBlock {plan} />
      {#if invalid}
        <div class="panel alert" role="alert">
          <strong>This cannot be applied yet.</strong>
          <ul>{#each problems as p, n (n)}<li>{p.message}</li>{/each}</ul>
        </div>
      {/if}
    {/if}
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={saving || loading || failure !== null || invalid || chosen.length === 0} onclick={onconfirm}>{saving ? 'Applying' : label}</button>
  {/snippet}
</Modal>

<style>
  .review {
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-width: min(480px, 80vw);
  }
  .review p {
    margin: 0;
  }
  .items {
    margin: 0;
    padding-left: 18px;
    display: flex;
    flex-direction: column;
    gap: 3px;
    font-size: var(--t-meta);
  }
  .what {
    color: var(--ink-2);
  }
  .alert {
    padding: 8px 12px;
    font-size: var(--t-meta);
  }
  .alert ul {
    margin: 4px 0 0;
    padding-left: 18px;
  }
</style>
