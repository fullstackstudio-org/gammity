<script lang="ts">
  import LogView from '../lib/components/LogView.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
</script>

<PageHeader title="Logs" context="What gammity is writing right now." />
<div class="pg">
  <LogView />
</div>
