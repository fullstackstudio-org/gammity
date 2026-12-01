<script lang="ts">
  // The live sessions of this stream: the same table as the Sessions page, filtered to it.
  import SessionsTable from '../../lib/components/SessionsTable.svelte';
  import type { StreamState } from './state.svelte';

  let { st }: { st: StreamState } = $props();
</script>

<SessionsTable streamId={st.id} />
