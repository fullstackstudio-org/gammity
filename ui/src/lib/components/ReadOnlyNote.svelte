<script lang="ts">
  // Shown where editing would be: the reason the config cannot be changed from the dashboard.
  import { auth } from '../auth.svelte';
  import { live } from '../live.svelte';
</script>

{#if auth.canAdmin && !live.configWritable}
  <p class="note" role="note">
    The configuration is read-only on this server (<code class="mono">settings.config_writable</code> is false or gammity runs with
    <code class="mono">--read-only-config</code>). Change the config file on disk and reload it. Restarting streams and closing sessions still work.
  </p>
{:else if !auth.canAdmin}
  <p class="note" role="note">Your role ({auth.role}) can look at the configuration but not change it. Ask an administrator.</p>
{/if}

<style>
  .note {
    margin: 0;
    padding: 10px 14px;
    border: 1px solid color-mix(in srgb, var(--caution) 50%, var(--line));
    border-radius: 8px;
    background: color-mix(in srgb, var(--caution) 9%, var(--surface));
    font-size: 13.5px;
  }
</style>
