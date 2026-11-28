<script lang="ts">
  // The confirmation before a config change is written: the diff of what changes and, when the
  // server can say so, what saving does to the running channels (its dry-run plan). The confirm
  // button names the impact ("Save and restart 3 channels"). An older server without the plan
  // endpoint gets the diff alone.
  import type { Snippet } from 'svelte';
  import { confirmLabel, fetchPlan, type Plan } from '../plan';
  import DiffView from './DiffView.svelte';
  import ImpactBlock from './ImpactBlock.svelte';
  import Modal from './Modal.svelte';

  let {
    open = $bindable(false),
    title = 'Review the changes',
    before,
    after,
    planPath,
    planBody,
    verb = 'Save',
    saving = false,
    onconfirm,
    note,
  }: {
    open: boolean;
    title?: string;
    before: string;
    after: string;
    /** `POST` path of the plan for this change; without it only the diff is shown. */
    planPath?: string;
    /** Body of the plan request (the body the save would send). */
    planBody?: () => unknown;
    verb?: string;
    saving?: boolean;
    onconfirm: () => void;
    /** Extra text above the diff (the rename note). */
    note?: Snippet;
  } = $props();

  let plan = $state.raw<Plan | null>(null);
  let loading = $state(false);

  $effect(() => {
    if (!open || !planPath) {
      plan = null;
      return;
    }
    let alive = true;
    loading = true;
    plan = null;
    void fetchPlan(planPath, planBody?.()).then((p) => {
      if (!alive) return;
      plan = p;
      loading = false;
    });
    return () => {
      alive = false;
    };
  });

  const invalid = $derived(plan?.validation?.valid === false);
  const label = $derived(confirmLabel(plan, verb));
  const strong = $derived(plan?.severity === 'global' || plan?.severity === 'process_restart');
</script>

<Modal {title} bind:open wide>
  {#if loading}
    <p class="note" aria-busy="true">Checking what this change does to the running channels.</p>
  {:else if plan}
    <ImpactBlock {plan} />
    {#if invalid}
      <ul class="bad" role="alert">
        {#each plan.validation?.problems ?? [] as p, i (i)}<li><code class="mono">{p.path}</code> {p.message}</li>{/each}
      </ul>
    {/if}
  {/if}
  {#if note}{@render note()}{/if}
  <DiffView {before} {after} label="Changes" />
  {#snippet footer()}
    <button type="button" class="btn" disabled={saving} onclick={() => (open = false)}>Back to editing</button>
    <button type="button" class="btn primary" class:danger={strong} disabled={saving || loading || invalid} onclick={onconfirm}>
      {saving ? 'Saving' : label}
    </button>
  {/snippet}
</Modal>

<style>
  .note {
    margin: 0;
    color: var(--muted);
    font-size: 14px;
  }
  .bad {
    margin: 0;
    padding-left: 18px;
    color: var(--alarm);
    font-size: 13.5px;
  }
  button.primary.danger {
    background: var(--alarm);
    border-color: var(--alarm);
    color: var(--surface);
  }
</style>
