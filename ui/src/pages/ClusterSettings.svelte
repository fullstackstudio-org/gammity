<script lang="ts">
  // Nodes, Settings tab: the cluster section of the config (nodes, groups, scheduler, balancer,
  // standby) as the schema-driven settings form, reviewed and saved like every other setting.
  // Mirror rules, peers and upstreams are on the Nodes list and the node pages. Saved on the controller: the shared
  // configuration reaches the other nodes from there.
  import { settingsGuard } from '../lib/settingsguard.svelte';
  import { CLUSTER_SECTION } from '../lib/settings';
  import SecretRotation from './cluster/SecretRotation.svelte';
  import SettingsForm from './SettingsForm.svelte';
  import './cluster/cluster.css';

  // Leaving the tab with unsaved edits asks first, like the Settings pages do.
  function leave(event: MouseEvent) {
    if (!settingsGuard.leave()) event.preventDefault();
  }
</script>

<svelte:window onclickcapture={(e) => {
  const a = (e.target as Element | null)?.closest?.('a[href^="#/"]');
  if (a && !a.getAttribute('href')?.startsWith('#/nodes/settings')) leave(e);
}} />

<div class="pg">
  <p class="t-meta">Changes are reviewed before they are saved. Peers, upstreams and mirror rules are on the <a href="#/nodes">Nodes</a> page.</p>
  <SecretRotation />
  <SettingsForm section={CLUSTER_SECTION} />
</div>
