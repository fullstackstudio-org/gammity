<script lang="ts">
  // The credit line of the country database, where countries are shown. DB-IP's free database
  // (CC BY 4.0) asks for it; a database of the operator's own carries none, so then nothing shows.
  import { onMount } from 'svelte';
  import { geoip } from '../geoip.svelte';

  onMount(() => void geoip.load());
</script>

{#if geoip.status?.attribution}
  <p class="credit t-small"><a href="https://db-ip.com" target="_blank" rel="noopener noreferrer">{geoip.status.attribution}</a></p>
{/if}

<style>
  .credit {
    margin: 0;
    color: var(--ink-3);
  }
  .credit a {
    color: inherit;
  }
</style>
