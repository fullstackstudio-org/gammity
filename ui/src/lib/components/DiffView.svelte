<script lang="ts">
  // The lines that change between two texts, with a few unchanged lines around each change.
  // Added and removed lines carry a sign as well as a colour.
  import { changeCount, diffLines, hunks } from '../diff';

  let { before, after, label = 'Changes', flat = false }: { before: string; after: string; label?: string; flat?: boolean } = $props();

  const lines = $derived(diffLines(before, after));
  const shown = $derived(hunks(lines));
  const counts = $derived(changeCount(lines));
</script>

<div class="diff" class:flat role="group" aria-label={label}>
  {#if counts.added === 0 && counts.removed === 0}
    <p class="same">No changes.</p>
  {:else}
    <p class="sum"><span class="plus num">+{counts.added}</span> <span class="minus num">-{counts.removed}</span> lines</p>
    <pre>{#each shown as line, i (i)}{#if line === null}<span class="gap">…</span>{:else}<span class="ln {line.kind}"><span class="no num">{line.oldNo ?? ''}</span><span class="no num">{line.newNo ?? ''}</span><span class="sign" aria-hidden="true">{line.kind === 'add' ? '+' : line.kind === 'del' ? '-' : ' '}</span><span class="sr-only">{line.kind === 'add' ? 'Added: ' : line.kind === 'del' ? 'Removed: ' : ''}</span>{line.text}
</span>{/if}{/each}</pre>
  {/if}
</div>

<style>
  .diff {
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--surface);
    overflow: hidden;
  }
  .same,
  .sum {
    margin: 0;
    padding: 8px 12px;
    font-size: 13px;
    color: var(--muted);
    border-bottom: 1px solid var(--line);
  }
  .sum .plus {
    color: var(--onair);
    font-weight: 600;
  }
  .sum .minus {
    color: var(--alarm);
    font-weight: 600;
  }
  /* Inside a scroll area of its own (the review dialog): no frame and no scrolling of its own. */
  .diff.flat {
    border: 0;
    border-radius: 0;
    overflow: visible;
  }
  .flat .sum,
  .flat .same {
    position: sticky;
    top: 0;
    left: 0;
    z-index: 1;
    background: var(--surface);
  }
  .flat pre {
    max-height: none;
    overflow: visible;
    width: max-content;
    min-width: 100%;
  }
  pre {
    margin: 0;
    max-height: 46vh;
    overflow: auto;
    font-family: var(--font-mono);
    font-size: 12.5px;
    line-height: 1.5;
  }
  .ln {
    display: block;
    white-space: pre;
    padding-right: 12px;
  }
  .no {
    display: inline-block;
    width: 42px;
    padding-right: 8px;
    text-align: right;
    color: var(--muted);
    user-select: none;
  }
  .sign {
    display: inline-block;
    width: 18px;
    text-align: center;
    user-select: none;
  }
  .ln.add {
    background: color-mix(in srgb, var(--onair) 14%, var(--surface));
  }
  .ln.del {
    background: color-mix(in srgb, var(--alarm) 13%, var(--surface));
  }
  .gap {
    display: block;
    padding: 2px 12px 2px 70px;
    color: var(--muted);
    background: var(--surface-2);
    user-select: none;
  }
</style>
