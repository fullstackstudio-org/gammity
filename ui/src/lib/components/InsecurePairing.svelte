<script lang="ts">
  import Toggle from './/Toggle.svelte';
  // The "Allow insecure pairing" option of every pairing dialog, under Advanced, with what it
  // costs. Off by default: pairing normally pins the certificate of the server that made the code.
  import type { Snippet } from 'svelte';
  import AdvancedSection from './AdvancedSection.svelte';

  let { allow = $bindable(false), extra }: { allow: boolean; /** More advanced fields of the dialog, above the option. */ extra?: Snippet } = $props();
  const uid = $props.id();
</script>

<AdvancedSection changed={allow ? 1 : 0}>
  {#snippet children()}
    <div class="adv">
      {#if extra}{@render extra()}{/if}
      <Toggle id="{uid}-ins" checked={allow} onchange={(v) => (allow = v)} label="Allow insecure pairing" />
      <p class="warn" role="note">
        Only for a network you fully control. Without a certificate pin the other server cannot check that it talks to the right server, and anyone on the path between the two can read the secret that pairing hands over.
      </p>
    </div>
  {/snippet}
</AdvancedSection>

<style>
  .adv {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .warn {
    margin: 0;
    padding: var(--s-2) var(--s-3);
    border-left: 3px solid var(--alarm);
    background: var(--warn-tint);
    font-size: var(--t-meta);
  }
</style>
