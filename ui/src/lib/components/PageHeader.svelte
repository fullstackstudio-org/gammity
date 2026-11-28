<script lang="ts">
  import { scrollfade } from '../scrollfade';
  // Page header: title with a context line, optional tabs below with an accent underline.
  import type { Snippet } from 'svelte';

  let {
    title,
    context,
    crumb,
    lead,
    tabs,
    actions,
  }: {
    title?: string;
    /** One quiet line under the title that says what the page is for. */
    context?: string;
    /** Small link above the title, for example the way back to the list. */
    crumb?: Snippet;
    /** Replaces the plain title (the stream page builds its own). */
    lead?: Snippet;
    tabs?: Snippet;
    /** Controls on the left under the title row. */
    actions?: Snippet;
  } = $props();
</script>

<header class="head">
  <div class="row">
    <div class="titles">
      {#if crumb}<div class="crumb">{@render crumb()}</div>{/if}
      {#if lead}
        {@render lead()}
      {:else}
        <h1>{title}</h1>
        {#if context}<p class="context">{context}</p>{/if}
      {/if}
    </div>
  </div>
  {#if tabs}
    <div class="tabs hscroll" use:scrollfade>{@render tabs()}</div>
  {/if}
  {#if actions}
    <div class="actions">{@render actions()}</div>
  {/if}
</header>

<style>
  .head {
    padding: 22px 28px 0;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    justify-content: space-between;
    gap: 14px 24px;
  }
  .titles {
    min-width: 0;
  }
  .crumb {
    margin-bottom: 4px;
    font-size: 13px;
  }
  .context {
    margin: 2px 0 0;
    color: var(--muted);
    font-size: 14px;
  }
  h1 {
    font-size: 26px;
    font-weight: 600;
    line-height: 1.2;
    letter-spacing: -0.005em;
  }
  .tabs {
    display: flex;
    gap: 2px;
    margin-top: 14px;
    border-bottom: 1px solid var(--line);
  }
  .actions {
    margin-top: 16px;
  }
</style>
