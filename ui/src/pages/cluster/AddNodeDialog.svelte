<script lang="ts">
  // Cluster, Add node: makes a join code for a new node (`POST /cluster/join-codes`). The new node
  // enters the code in its own dashboard ("Connect with a code"); nobody types a secret. The code is
  // shown once, with its expiry and the certificate fingerprint of this server.
  import { api, errorText } from '../../lib/api';
  import { numberedId } from '../../lib/ids';
  import { live } from '../../lib/live.svelte';
  import { CLUSTER_ROLES, EXPIRY_CHOICES, ROLE_TEXT, addressProblem, advertisedAddress, listenersOf, prefillUrl, rememberAddress, rememberedAddress, type ClusterRoleName, type CreatedCode } from '../../lib/pairing';
  import AddressPicker from '../../lib/components/AddressPicker.svelte';
  import InsecurePairing from '../../lib/components/InsecurePairing.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import SearchableSelect from '../../lib/form/SearchableSelect.svelte';
  import { refOptions } from '../../lib/form/refs';
  import PairingCode from '../../lib/components/PairingCode.svelte';
  import '../link/drawer.css';

  let {
    open = $bindable(false),
    taken,
    oncreated,
  }: {
    open: boolean;
    /** Ids of the nodes that exist. */
    taken: string[];
    oncreated?: () => void;
  } = $props();

  const uid = $props.id();

  let nodeId = $state('');
  let roles = $state<ClusterRoleName[]>(['deliver']);
  let zone = $state('');
  let expires = $state(900);
  let insecure = $state(false);
  // The address the new node reaches this server at: this node's `url` in the cluster, else the
  // one this browser used last, else the dashboard's own. Sent as `url` when it differs from this
  // node's configured address (which the server uses by default, so an older server still works).
  let url = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);
  let created = $state.raw<CreatedCode | null>(null);

  // A fresh form each time the dialog opens.
  $effect(() => {
    if (!open) return;
    nodeId = numberedId('node', taken);
    roles = ['deliver'];
    zone = '';
    expires = 900;
    insecure = false;
    url = advertisedAddress(live.configRaw, 'cluster') ?? rememberedAddress('cluster') ?? prefillUrl(window.location, listenersOf(live.configRaw), 'cluster');
    error = null;
    created = null;
  });

  const urlError = $derived(url.trim() === '' ? null : addressProblem(url));

  function toggle(role: ClusterRoleName, on: boolean) {
    roles = on ? [...roles, role] : roles.filter((r) => r !== role);
  }

  async function submit() {
    if (busy) return;
    error = null;
    if (urlError) {
      error = urlError;
      return;
    }
    busy = true;
    try {
      const body: Record<string, unknown> = { roles: CLUSTER_ROLES.filter((r) => roles.includes(r)), expires_in_s: expires };
      if (nodeId.trim() !== '') body.node_id = nodeId.trim();
      if (zone.trim() !== '') body.zone = zone.trim();
      if (insecure) body.allow_insecure = true;
      if (url.trim() !== '' && url.trim().replace(/\/$/, '') !== advertisedAddress(live.configRaw, 'cluster')) body.url = url.trim();
      created = await api.post<CreatedCode>('/cluster/join-codes', body);
      if (url.trim() !== '') rememberAddress('cluster', url);
      oncreated?.();
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title={created ? 'Join code for the new node' : 'Add a node'} bind:open wide>
  {#if created}
    <PairingCode {created} where="On the new node, open its dashboard, Cluster, and choose Connect with a code. Paste this code there." />
  {:else}
    <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void submit())}>
      <p class="ld-hint">Makes a one-time code. The new node enters it and receives the cluster secret from this server over a pinned connection. You never type a secret.</p>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-id">Node id</label>
        <input id="{uid}-id" class="field mono" autocomplete="off" spellcheck="false" bind:value={nodeId} placeholder="node-2" />
        <p class="ld-hint">How the cluster names the new node.</p>
      </div>
      <fieldset class="ld-field" style="border:0;padding:0;margin:0">
        <legend class="ld-label">What the node does</legend>
        <div class="ld-checks">
          {#each CLUSTER_ROLES as r (r)}
            <label class="ld-check"><input type="checkbox" checked={roles.includes(r)} onchange={(e) => toggle(r, e.currentTarget.checked)} /><span>{ROLE_TEXT[r]}</span></label>
          {/each}
        </div>
      </fieldset>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-zone">Zone (location) <span class="opt">(optional)</span></label>
        <SearchableSelect id="{uid}-zone" label="Zone (location)" options={refOptions('zone-names', live.configRaw)} bind:value={zone} placeholder="ams" clearable noneLabel="No zone" free mono />
        <p class="ld-hint">A site or data centre name, e.g. ams. Used to keep streams, transport and viewers local. <a href="https://gammity.com/docs/cluster#zones" target="_blank" rel="noopener noreferrer">How it works</a></p>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-exp">Code is valid for</label>
        <select id="{uid}-exp" class="field" bind:value={expires}>
          {#each EXPIRY_CHOICES as c (c.seconds)}<option value={c.seconds}>{c.label}</option>{/each}
        </select>
      </div>
      <AddressPicker bind:value={url} role="cluster" invalid={!!urlError} help={urlError ?? 'The address the new node uses to reach this server. Choose another when the nodes sit on a separate network.'} />
      <InsecurePairing bind:allow={insecure} />
      {#if error}<p class="ld-err" role="alert">{error}</p>{/if}
      <button type="submit" hidden aria-hidden="true" tabindex="-1">Make code</button>
    </form>
  {/if}
  {#snippet footer()}
    {#if created}
      <button type="button" class="btn primary" onclick={() => (open = false)}>I have copied it</button>
    {:else}
      <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
      <button type="button" class="btn primary" disabled={busy || roles.length === 0} onclick={() => void submit()}>{busy ? 'Making code' : 'Make join code'}</button>
    {/if}
  {/snippet}
</Modal>

<style>
  .opt {
    color: var(--ink-3);
    font-weight: 400;
  }
</style>
