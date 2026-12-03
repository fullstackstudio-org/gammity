<script lang="ts">
  // The step row of a guided flow: the titles in a row (the current one marked, earlier ones
  // quieter). Shared by the wizard dialog and the new stream page, so both look the same.
  let { steps, step }: { steps: { key: string; title: string }[]; step: number } = $props();
</script>

<ol class="steps" aria-label="Steps">
  {#each steps as s, i (s.key)}
    <li class:cur={i === step} class:done={i < step} aria-current={i === step ? 'step' : undefined}>
      <span class="n num">{i + 1}</span>
      <span class="t">{s.title}</span>
    </li>
  {/each}
</ol>

<style>
  .steps {
    display: flex;
    gap: var(--s-5);
    list-style: none;
    margin: 0;
    padding: 0 0 var(--s-2);
    border-bottom: 1px solid var(--line);
    overflow-x: auto;
  }
  li {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    padding-bottom: var(--s-2);
    margin-bottom: -9px;
    color: var(--ink-3);
    font-weight: 500;
    white-space: nowrap;
    border-bottom: 2px solid transparent;
  }
  li.done {
    color: var(--ink-2);
  }
  li.cur {
    color: var(--navy);
    font-weight: 600;
    border-bottom-color: var(--navy);
  }
  .n {
    display: inline-grid;
    place-items: center;
    width: 20px;
    height: 20px;
    border-radius: var(--r-control);
    background: var(--frame-bg);
    font-size: var(--t-meta);
  }
  li.cur .n {
    background: var(--navy);
    color: var(--on-navy);
  }
</style>
