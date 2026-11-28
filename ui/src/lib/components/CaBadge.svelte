<script lang="ts">
  // Conditional access of a stream at a glance: an open lock when the input is descrambled, a
  // lock with a mark when the key is missing or wrong, a closed lock when the output still
  // carries scrambled packets. Clear streams show nothing. Shape and word, never colour alone.
  import type { CaBadge } from '../api-types';
  import Icon from './Icon.svelte';

  let { ca, word = true, size = 14 }: { ca: CaBadge | null | undefined; word?: boolean; size?: number } = $props();

  const meta: Record<Exclude<CaBadge, 'clear'>, { icon: string; label: string; title: string; tone: string }> = {
    descrambled: {
      icon: 'unlock',
      label: 'Descrambled',
      title: 'The input on air is scrambled and descrambled; the output is clear',
      tone: 'ok',
    },
    key_problem: {
      icon: 'lock',
      label: 'No key',
      title: 'The input on air is scrambled and has no usable key. Check the descrambling on the Inputs tab',
      tone: 'warn',
    },
    scrambled_out: {
      icon: 'lock',
      label: 'Scrambled',
      title: 'The outgoing stream carries scrambled packets',
      tone: 'bad',
    },
  };
  const m = $derived(ca && ca !== 'clear' ? meta[ca] : null);
</script>

{#if m}
  <span class="ca {m.tone}" title={m.title} data-ca={ca}>
    <Icon name={m.icon} {size} />
    {#if ca === 'key_problem'}<span class="mark" aria-hidden="true">!</span>{/if}
    {#if word}<span>{m.label}</span>{:else}<span class="sr-only">{m.label}</span>{/if}
  </span>
{/if}

<style>
  .ca {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-weight: 600;
    font-size: 12px;
    white-space: nowrap;
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--caution);
  }
  .bad {
    color: var(--alarm);
  }
  .mark {
    font-weight: 700;
    margin-left: -3px;
  }
</style>
