<script lang="ts">
  // What a settings tab shows while the stored settings are not there yet (or could not be read),
  // and the form scope its fields need once they are.
  import type { Snippet } from 'svelte';
  import type { EditSession } from '../../lib/editsession.svelte';
  import FormScope from '../../lib/form/FormScope.svelte';

  let { s, children }: { s: EditSession; children: Snippet } = $props();
</script>

{#if s.failure}
  <div class="panel note alert">Could not open the settings: {s.failure}</div>
{:else if !s.ctx || !s.loaded}
  <div class="panel note muted" aria-busy="true">Loading the settings.</div>
{:else}
  {#key s.ctx}
    <FormScope ctx={s.ctx}>{@render children()}</FormScope>
  {/key}
{/if}

<style>
  .note {
    padding: var(--s-5);
    text-align: center;
  }
  .alert {
    color: var(--alarm);
  }
  .muted {
    color: var(--ink-2);
  }
</style>
