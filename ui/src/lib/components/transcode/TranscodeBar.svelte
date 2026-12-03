<script lang="ts">
  // The sticky footer of the Transcoders pages: how many entries have unsaved changes, Discard and
  // Save. With review on (`ui.review_changes`) Save opens the review dialog (the diff and the plan
  // of what saving restarts); off (the default) it saves at once and only asks first when the
  // change restarts channels (lib/directsave.ts). Conflicts, server problems and a changed config
  // are shown above the page content.
  import { onMount } from 'svelte';
  import { describePath } from '../../pathlabel';
  import { reviewChangesOn, type QuickConfirm } from '../../directsave';
  import { live } from '../../live.svelte';
  import type { TranscodeEdit } from '../../transcode/edit.svelte';
  import ConfirmButton from '../ConfirmButton.svelte';
  import QuickSaveDialogs from '../QuickSaveDialogs.svelte';
  import ReviewDialog from '../ReviewDialog.svelte';

  let { s }: { s: TranscodeEdit } = $props();

  /** Review off: the short confirmation of a change that restarts channels. */
  let confirming = $state<QuickConfirm | null>(null);
  let showLast = $state(false);
  async function save() {
    confirming = await s.saveOrReview();
  }
  async function commit() {
    confirming = null;
    await s.save();
  }

  const visible = $derived(s.loaded && s.editable);

  $effect(() => {
    if (!visible) return;
    document.documentElement.style.setProperty('--toast-bottom', '84px');
    return () => document.documentElement.style.removeProperty('--toast-bottom');
  });

  onMount(() => {
    const warn = (e: BeforeUnloadEvent) => {
      if (s.dirty) e.preventDefault();
    };
    window.addEventListener('beforeunload', warn);
    return () => window.removeEventListener('beforeunload', warn);
  });
</script>

{#if s.conflict}
  <div class="note warn" role="alert">
    <span>The config changed while you were editing (revision {s.conflict.revision ?? 'unknown'}).</span>
    <button type="button" class="btn small" onclick={() => s.reapplyAndReview()}>Reload and review my edits</button>
  </div>
{:else if s.changedElsewhere && !s.dirty}
  <div class="note" role="status">
    <span>The config was changed elsewhere.</span>
    <button type="button" class="btn small" onclick={() => s.load()}>Reload</button>
  </div>
{/if}
{#if s.general}<div class="note warn" role="alert">{s.general}</div>{/if}
{#if s.serverIssues.length > 0}
  <div class="note warn" role="alert">
    <ul>
      {#each s.serverIssues as i (i.path + i.message)}<li><strong>{describePath(i.path, live.configRaw)}</strong> {i.message}</li>{/each}
    </ul>
  </div>
{/if}

{#if visible}
  <div class="bar" class:dirty={s.dirty} role="region" aria-label="Unsaved changes">
    <span class="count" aria-live="polite">
      {#if s.saving}
        Saving.
      {:else if s.dirty}
        <strong class="num">{s.changeCount}</strong> unsaved {s.changeCount === 1 ? 'change' : 'changes'}
      {:else}
        <span class="quiet">No changes</span>
      {/if}
    </span>
    <span class="sp"></span>
    {#if s.dirty}
      <ConfirmButton label="Discard" confirmText="Discard all unsaved changes?" disabled={s.saving} onconfirm={() => s.discard()} />
    {/if}
    <button type="button" class="btn primary" disabled={s.saving || !s.dirty} onclick={save}>
      {s.saving ? 'Saving' : reviewChangesOn() ? 'Review and save' : 'Save'}
    </button>
  </div>
{/if}

<ReviewDialog
  bind:open={s.reviewing}
  before={s.before}
  after={s.after}
  planPath="/config/plan"
  planBody={s.planBody}
  saving={s.saving}
  onconfirm={() => s.save()}
/>
<QuickSaveDialogs bind:confirm={confirming} saving={s.saving} onsave={() => void commit()} ondetails={() => ((confirming = null), (s.reviewing = true))} bind:showLast />

<style>
  .bar {
    position: sticky;
    bottom: 0;
    z-index: 20;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px 10px;
    margin: auto calc(var(--page-pad-x) * -1) -32px;
    padding: 12px var(--page-pad-x);
    border-top: 1px solid var(--line);
    background: var(--surface);
    font-size: 13.5px;
  }
  .bar.dirty {
    box-shadow: 0 -2px 0 color-mix(in srgb, var(--caution) 55%, var(--line));
  }
  @media (max-width: 640px) {
    .bar {
      margin-inline: calc(var(--s-4) * -1);
      padding-inline: var(--s-4);
    }
  }
  .quiet {
    color: var(--muted);
  }
  .sp {
    flex: 1;
  }
  .note {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px;
    margin: 0 0 12px;
    padding: 9px 14px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--surface-2);
    font-size: 14px;
  }
  .note.warn {
    border-color: color-mix(in srgb, var(--caution) 55%, var(--line));
    background: color-mix(in srgb, var(--caution) 10%, var(--surface));
  }
  .note ul {
    margin: 0;
    padding-left: 18px;
  }
</style>
