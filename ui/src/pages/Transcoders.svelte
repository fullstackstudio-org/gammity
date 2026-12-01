<script lang="ts">
  // Placeholder until the Transcoders page lands (package P5): the route, the rail section and the
  // Streams tab exist already, so the address works.
  import EmptyState from '../lib/components/EmptyState.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
</script>

<PageHeader title="Streams" />

<div class="pg">
  <EmptyState
    title="Transcoders are coming to the dashboard."
    text="Until then, transcoders and profiles are edited under Settings, Backup and history, Raw config (JSON)."
  />
</div>
