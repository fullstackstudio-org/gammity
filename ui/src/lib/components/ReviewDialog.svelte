<script lang="ts">
  // The confirmation before a config change is written: the diff of what changes and, when the
  // server can say so, what saving does to the running channels (its dry-run plan). The confirm
  // button names the impact ("Save and restart 3 channels"). An older server without the plan
  // endpoint gets the diff alone.
  import type { Snippet } from 'svelte';
  import { reviewChangesOn } from '../directsave';
  import { live } from '../live.svelte';
  import { followersOf, followersSentence } from '../linkrenames';
  import { describePath } from '../pathlabel';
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
    diff,
    blocked = false,
    describe,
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
    /** Replaces the single diff (a bulk edit shows one per stream). */
    diff?: Snippet;
    /** The change is refused already (the caller says why in `note`): saving is off. */
    blocked?: boolean;
    /**
     * Names the setting a problem is about and, when the page can, takes the person there: the
     * dialog closes, the right tab opens and the field gets the focus.
     */
    describe?: (path: string) => { label: string; go?: () => void };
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

  const named = (path: string) => describe?.(path) ?? { label: describePath(path, live.configRaw) };

  const invalid = $derived(plan?.validation?.valid === false);
  /** More than a few problems fold away behind their count; the list opens on request. */
  const FOLD_AFTER = 5;
  let showProblems = $state(false);
  const problemCount = $derived(plan?.validation?.problems?.length ?? 0);
  const collapsible = $derived(problemCount > FOLD_AFTER);
  const expanded = $derived(!collapsible || showProblems);
  $effect(() => {
    // A new plan starts folded again.
    void plan;
    showProblems = false;
  });
  const label = $derived(confirmLabel(plan, verb));
  /**
   * Review is off (`ui.review_changes`) and the server refuses the change: only the problems are
   * shown, with the way to each field; the diff and the impact are what a review is for.
   */
  const problemsOnly = $derived(invalid && !reviewChangesOn());
  /** A rename of a stream that other servers pull: they follow (the plan names them). */
  const followers = $derived(followersOf(plan));
  const strong = $derived(plan?.severity === 'global' || plan?.severity === 'process_restart');
</script>

<Modal title={problemsOnly ? 'This cannot be saved yet' : title} bind:open wide={!problemsOnly} fill={!problemsOnly}>
  {#if loading}
    <p class="note" aria-busy="true">Checking what this change does to the running channels.</p>
  {:else if plan}
    {#if !problemsOnly}<div class="impact-cap"><ImpactBlock {plan} /></div>{/if}
    {#if invalid}
      {@const list = plan.validation?.problems ?? []}
      <section class="problems" role="alert" aria-label="Problems with this change">
        <p class="phead">
          <strong>{list.length} {list.length === 1 ? 'problem' : 'problems'}</strong>
          <span class="why">This cannot be saved until {list.length === 1 ? 'it is' : 'they are'} fixed.</span>
          {#if collapsible}
            <button type="button" class="link" aria-expanded={expanded} onclick={() => (showProblems = !showProblems)}>
              {expanded ? 'Hide the list' : 'Show the list'}
            </button>
          {/if}
        </p>
        {#if expanded}
          <ul class="bad">
            {#each list as p, i (i)}
              {@const where = named(p.path)}
              <li>
                <strong class="where">{where.label}</strong>
                <span class="msg">{p.message}</span>
                {#if where.go}
                  <button
                    type="button"
                    class="link"
                    onclick={() => {
                      open = false;
                      where.go?.();
                    }}>Go to field</button
                  >
                {/if}
                {#if p.path}<span class="raw mono">{p.path}</span>{/if}
              </li>
            {/each}
          </ul>
        {/if}
      </section>
    {/if}
  {/if}
  {#if plan?.skipped?.length}
    <div class="panel skipped" role="note">
      <strong>Nothing to change here</strong>
      <ul>
        {#each plan.skipped as s, i (i)}<li><span class="mono">{s.id}</span> operation {s.operation + 1}: {s.message}</li>{/each}
      </ul>
    </div>
  {/if}
  {#if followers.length > 0}
    <div class="panel followers" role="note" data-link-followers>
      <strong>Other servers follow</strong>
      <p>{followersSentence(followers)}</p>
    </div>
  {/if}
  {#if !problemsOnly}
    {#if note}<div class="note-cap">{@render note()}</div>{/if}
    <!-- The one place that scrolls: the diff takes the height the dialog has left. -->
    <div class="fills diffarea" data-review-diff>
      {#if diff}{@render diff()}{:else}<DiffView {before} {after} label="Changes" flat />{/if}
    </div>
  {/if}
  {#snippet footer()}
    <button type="button" class="btn" class:primary={problemsOnly} disabled={saving} onclick={() => (open = false)}>Back to editing</button>
    {#if !problemsOnly}<button type="button" class="btn primary" class:danger={strong} disabled={saving || loading || invalid || blocked} onclick={onconfirm}>
      {saving ? 'Saving' : label}
    </button>{/if}
  {/snippet}
</Modal>

<style>
  .note {
    margin: 0;
    color: var(--muted);
    font-size: 14px;
  }
  .note-cap {
    max-height: 20dvh;
    overflow-y: auto;
  }
  .impact-cap {
    max-height: 24dvh;
    overflow-y: auto;
  }
  .problems {
    border: 1px solid color-mix(in srgb, var(--alarm) 35%, var(--line));
    border-radius: var(--r-control);
    padding: var(--s-2) var(--s-3);
    color: var(--alarm);
    font-size: 13.5px;
  }
  .phead {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px 10px;
    margin: 0;
  }
  .why {
    color: var(--muted);
  }
  .phead .link {
    margin-left: auto;
  }
  .bad {
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin: var(--s-2) 0 0;
    padding-left: 18px;
    max-height: 26dvh;
    overflow-y: auto;
  }
  .diffarea {
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--surface);
    overflow: auto;
    min-height: 140px;
  }
  .bad li {
    display: block;
  }
  .followers {
    padding: 8px 12px;
    font-size: 13.5px;
  }
  .followers p {
    margin: 4px 0 0;
    color: var(--muted);
  }
  .skipped {
    max-height: 18dvh;
    overflow-y: auto;
    padding: 8px 12px;
    font-size: 13.5px;
  }
  .skipped ul {
    margin: 4px 0 0;
    padding-left: 18px;
    color: var(--muted);
  }
  .where {
    display: block;
    font-weight: 600;
  }
  .raw {
    display: block;
    margin-top: 2px;
    color: var(--muted);
    font-size: 11.5px;
  }
  .link {
    all: unset;
    cursor: pointer;
    margin-left: 6px;
    color: var(--accent);
    text-decoration: underline;
  }
  .link:focus-visible {
    outline: 2px solid var(--accent);
  }
  button.primary.danger {
    background: var(--alarm);
    border-color: var(--alarm);
    color: var(--surface);
  }
</style>
