<script lang="ts">
  // Placeholder until the Cluster page lands (tasks 15.14 and 15L.12): the route and the rail item
  // (shown when the config has a cluster or link peers) exist already.
  import EmptyState from '../lib/components/EmptyState.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
</script>

<PageHeader title="Cluster" context="Nodes, link sessions and topology." />

<div class="pg">
  <EmptyState title="The cluster view is not available yet." text="Peers and upstreams are configured under Settings, Link and cluster." />
</div>
