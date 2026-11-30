<script lang="ts" module>
  /** What a test reports back: pass or fail, a headline, a few numbers, the raw answer. */
  export interface TestOutcome {
    ok: boolean;
    /** "Test passed" / "Test failed: no answer from the server" */
    title: string;
    numbers?: { label: string; value: string }[];
    /** The raw response behind a disclosure. */
    raw?: string;
  }
</script>

<script lang="ts">
  // The inline result of a test, next to the form that was tested.
  import StatusMark from './StatusMark.svelte';

  let { result, running = false }: { result?: TestOutcome | null; running?: boolean } = $props();
</script>

{#if running}
  <div class="tr sunk" role="status" aria-live="polite">
    <StatusMark status="starting" word={false} />
    <span class="title">Testing</span>
  </div>
{:else if result}
  <div class="tr sunk" class:bad={!result.ok} role="status" aria-live="polite">
    <div class="line">
      <StatusMark status={result.ok ? 'onair' : 'error'} word={false} />
      <span class="title">{result.title}</span>
    </div>
    {#if result.numbers?.length}
      <dl class="nums">
        {#each result.numbers as n (n.label)}
          <div><dt>{n.label}</dt><dd class="num">{n.value}</dd></div>
        {/each}
      </dl>
    {/if}
    {#if result.raw}
      <details>
        <summary>Raw response</summary>
        <pre class="mono">{result.raw}</pre>
      </details>
    {/if}
  </div>
{/if}

<style>
  .tr {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    padding: var(--s-3) var(--s-4);
    border-left: 0;
  }
  .tr.bad {
    background: var(--alarm-tint);
  }
  .line {
    display: flex;
    align-items: center;
    gap: var(--s-2);
  }
  .title {
    font-weight: 600;
  }
  .nums {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-1) var(--s-5);
    margin: 0;
  }
  .nums div {
    display: flex;
    gap: 6px;
  }
  dt {
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  dd {
    margin: 0;
    font-weight: 500;
  }
  summary {
    cursor: pointer;
    color: var(--navy);
    font-size: var(--t-meta);
    font-weight: 500;
    width: fit-content;
  }
  pre {
    margin: var(--s-2) 0 0;
    padding: var(--s-2) var(--s-3);
    background: var(--paper);
    border-radius: var(--r-control);
    overflow: auto;
    max-height: 200px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
</style>
