<script lang="ts">
  // Client sessions across all streams, pushed live over the WebSocket.
  import PageHeader from '../lib/components/PageHeader.svelte';
  import SessionsTable from '../lib/components/SessionsTable.svelte';
</script>

<PageHeader title="Sessions" context="Viewers and destinations connected right now." />

<div class="pg">
  <SessionsTable />
</div>
