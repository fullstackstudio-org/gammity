<script lang="ts">
  import LogView from '../lib/components/LogView.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
</script>

<PageHeader title="Logs" context="Live server log." />
<div class="pg">
  <LogView />
</div>
