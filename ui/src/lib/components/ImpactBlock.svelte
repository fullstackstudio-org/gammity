<script lang="ts">
  // What saving a change does to the running channels, from the plan of the server. Small
  // changes get one calm line; a wide change lists the channels it restarts; a global change or a
  // restart of the process says so in plain words and in a strong frame.
  import { live } from '../live.svelte';
  import { atLeast, interruptedStreams, type Plan } from '../plan';
  import Icon from './Icon.svelte';

  let { plan }: { plan: Plan } = $props();

  const names = $derived(new Map(live.streams.map((s) => [s.id, s.name])));
  const label = (id: string) => (names.get(id) && names.get(id) !== id ? `${names.get(id)} (${id})` : id);

  const restarted = $derived(interruptedStreams(plan));
  const strong = $derived(atLeast(plan.severity, 'global'));
  const wide = $derived(plan.severity === 'wide');
  const calm = $derived(!strong && !wide);
  const detail = $derived(plan.items.filter((i) => i.severity !== 'none'));
  const line = $derived.by(() => {
    // An empty plan is a change of the file only (settings written down with their default, ...).
    if (plan.severity === 'none' && plan.items.length === 0) return 'Nothing running changes: only the configuration file is updated, and no channel restarts.';
    if (plan.summary) return plan.summary;
    if (plan.severity === 'none') return 'Nothing running changes.';
    if (restarted.length === 0) return 'Applied live; no channel restarts.';
    return `Restarts ${restarted.map(label).join(', ')} briefly; all other channels keep running.`;
  });
</script>

<section class="impact" class:calm class:wide class:strong role={strong || wide ? 'alert' : 'status'} aria-label="Impact of this change">
  {#if strong}
    <p class="head"><Icon name="warn" size={17} />
      <strong>{plan.severity === 'process_restart' ? 'This change restarts gammity' : 'This change affects every channel'}</strong>
    </p>
    <p class="text">{line}</p>
  {:else if wide}
    <p class="head"><Icon name="warn" size={16} />
      <strong>This restarts {restarted.length} {restarted.length === 1 ? 'channel' : 'channels'}</strong>
    </p>
    <p class="text">{line}</p>
  {:else}
    <p class="text">{line}</p>
  {/if}

  {#if restarted.length > 0 && !calm}
    <ul class="chips" aria-label="Channels that restart">
      {#each restarted as id (id)}<li>{label(id)}</li>{/each}
    </ul>
  {/if}

  {#if detail.length > 0 && !calm}
    <ul class="items">
      {#each detail as item, i (i)}
        <li><span class="what">{item.kind} {item.id}</span> {item.description}</li>
      {/each}
    </ul>
  {/if}
</section>

<style>
  .impact {
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 10px 14px;
    font-size: 14px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .impact.calm {
    background: var(--surface-2);
  }
  .impact.wide {
    border-color: color-mix(in srgb, var(--caution) 70%, var(--line));
    background: color-mix(in srgb, var(--caution) 12%, var(--surface));
  }
  .impact.strong {
    border: 2px solid var(--alarm);
    background: color-mix(in srgb, var(--alarm) 9%, var(--surface));
  }
  p {
    margin: 0;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 7px;
  }
  .strong .head {
    color: var(--alarm);
  }
  .wide .head {
    color: var(--caution);
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin: 2px 0 0;
    padding: 0;
    list-style: none;
  }
  .chips li {
    padding: 1px 8px;
    border: 1px solid var(--line);
    border-radius: 10px;
    background: var(--surface);
    font-size: 13px;
  }
  .items {
    margin: 2px 0 0;
    padding-left: 18px;
    font-size: 13px;
    color: var(--muted);
  }
  .what {
    color: var(--ink);
    font-weight: 500;
  }
</style>
