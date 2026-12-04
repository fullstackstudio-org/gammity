<script lang="ts">
  import { auth } from './lib/auth.svelte';
  import { api } from './lib/api';
  import type { MeInfo } from './lib/api-types';
  import AuthFrame from './lib/components/AuthFrame.svelte';
  import PasswordDialog from './lib/components/PasswordDialog.svelte';
  import TwoFactorSetup from './lib/components/TwoFactorSetup.svelte';
  import { live } from './lib/live.svelte';
  import { mosaic } from './lib/mosaic.svelte';
  import { router } from './lib/router.svelte';
  import { servers } from './lib/servers.svelte';
  import { target } from './lib/target.svelte';
  import Login from './pages/Login.svelte';
  import Banners from './lib/components/Banners.svelte';
  import Rail from './lib/components/Rail.svelte';
  import Toasts from './lib/components/Toasts.svelte';
  import GeneratedSecrets from './lib/components/GeneratedSecrets.svelte';
  import ListenerReconnect from './lib/components/ListenerReconnect.svelte';
  import Epg from './pages/Epg.svelte';
  import Logs from './pages/Logs.svelte';
  import Mosaic from './pages/Mosaic.svelte';
  import Multiplexes from './pages/Multiplexes.svelte';
  import Overview from './pages/Overview.svelte';
  import Sessions from './pages/Sessions.svelte';
  import StreamDetail from './pages/StreamDetail.svelte';
  import Streams from './pages/Streams.svelte';
  import SettingsShell from './pages/SettingsShell.svelte';
  import Transcoders from './pages/Transcoders.svelte';

  // A session may first have to set a new password or set up two-factor authentication
  // (the server refuses everything else until then): the dashboard waits for that.
  let account = $state<MeInfo | null>(null);
  async function loadAccount() {
    try {
      account = await api.get<MeInfo>('/auth/me');
    } catch {
      // Try again shortly; the dashboard stays hidden meanwhile.
      account = null;
      setTimeout(() => {
        if (auth.status === 'ready' && account === null) void loadAccount();
      }, 3000);
    }
  }
  $effect(() => {
    if (auth.status === 'ready') void loadAccount();
    else account = null;
  });
  const pending = $derived(
    account?.must_change_password ? 'password' : account?.two_factor_setup_required ? '2fa' : null,
  );
  const usable = $derived(auth.status === 'ready' && account !== null && pending === null);

  // The live socket runs only while someone is logged in (and may use the dashboard).
  $effect(() => {
    if (usable) live.start();
    else if (auth.status === 'login') live.stop();
  });

  // The other servers the switcher offers (it may reopen the one of the last visit), asked again
  // after a config change (a node was added, removed or given dashboard access).
  $effect(() => {
    if (usable && !servers.loaded) void servers.load();
  });
  $effect(() => {
    void live.configChange.seq;
    if (usable && servers.loaded && !target.remote) void servers.refresh();
  });

  /** Kiosk mode of the mosaic: nothing but the wall. */
  const kiosk = $derived(mosaic.kiosk && router.path === '/mosaic');
</script>

{#if auth.status === 'login'}
  <Login />
{:else if auth.status === 'checking' || (auth.status === 'ready' && account === null)}
  <div class="checking" aria-busy="true"></div>
{:else if pending === 'password'}
  <PasswordDialog forced onchanged={() => void loadAccount()} />
{:else if pending === '2fa'}
  <AuthFrame title="Set up two-factor authentication" lead="This server asks every account like yours for a code from an authenticator app at sign-in." wide>
    <TwoFactorSetup ondone={() => void loadAccount()} />
    <button type="button" class="btn ghost" onclick={() => void auth.logout()}>Sign out</button>
  </AuthFrame>
{:else}

<div class="shell">
  {#if !kiosk}<Rail />{/if}
  <div class="col">
  {#if !kiosk}<Banners />{/if}
  <main class:kiosk>
      {#if router.path === '/overview'}
        <Overview />
      {:else if router.path === '/mosaic'}
        <Mosaic />
      {:else if router.path === '/dev'}
        {#if auth.canAdmin}
          {#await import('./pages/DevComponents.svelte') then page}
            <page.default />
          {/await}
        {/if}
      {:else if router.path === '/nodes'}
        {#if router.nodeId}
          {#await import('./pages/nodes/NodePage.svelte')}
            <div class="loading" aria-busy="true">Loading the node.</div>
          {:then page}
            {#key router.nodeId}
              <page.default id={router.nodeId} />
            {/key}
          {/await}
        {:else}
          {#await import('./pages/Nodes.svelte')}
            <div class="loading" aria-busy="true">Loading the nodes.</div>
          {:then page}
            <page.default />
          {/await}
        {/if}
      {:else if router.path === '/cluster'}
        {#await import('./pages/Cluster.svelte')}
          <div class="loading" aria-busy="true">Loading the cluster.</div>
        {:then page}
          <page.default />
        {/await}
      {:else if router.path === '/servers'}
        {#await import('./pages/Servers.svelte')}
          <div class="loading" aria-busy="true">Loading the servers.</div>
        {:then page}
          <page.default />
        {/await}
      {:else if router.path === '/streams'}
        {#if router.bulk}
          {#await import('./pages/BulkStreams.svelte')}
            <div class="loading" aria-busy="true">Loading the bulk editor.</div>
          {:then page}
            <page.default />
          {/await}
        {:else if router.creating}
          {#key `new:${router.creating.from ?? ''}`}
            <StreamDetail id={null} from={router.creating.from} tab={router.tab} />
          {/key}
        {:else if router.streamId}
          {#key router.streamId}
            <StreamDetail id={router.streamId} tab={router.tab} />
          {/key}
        {:else}
          <Streams />
        {/if}
      {:else if router.path === '/multiplexes'}
        {#if router.muxCreating || router.muxId}
          {#await import('./pages/MuxDetail.svelte')}
            <div class="loading" aria-busy="true">Loading the multiplex.</div>
          {:then detail}
            {#key router.muxCreating ? `new:${router.muxCreating.from ?? ''}` : router.muxId}
              <detail.default id={router.muxCreating ? null : router.muxId} from={router.muxCreating?.from ?? null} tab={router.muxTab} />
            {/key}
          {/await}
        {:else}
          <Multiplexes />
        {/if}
      {:else if router.path === '/adapters'}
        {#if router.adapterView === 'scan' && router.adapterId}
          {#await import('./pages/AdapterScan.svelte')}
            <div class="loading" aria-busy="true">Loading the scan wizard.</div>
          {:then scan}
            {#key `${router.adapterId}|${router.savedScan ?? ''}`}
              <scan.default id={router.adapterId} saved={router.savedScan} />
            {/key}
          {/await}
        {:else if router.adapterView === 'new' || (router.adapterView === 'detail' && router.adapterId)}
          {#await import('./pages/AdapterDetail.svelte')}
            <div class="loading" aria-busy="true">Loading the adapter.</div>
          {:then detail}
            {#key router.adapterView === 'new' ? 'new' : router.adapterId}
              <detail.default id={router.adapterView === 'new' ? null : router.adapterId} tab={router.adapterTab} />
            {/key}
          {/await}
        {:else}
          {#await import('./pages/Adapters.svelte')}
            <div class="loading" aria-busy="true">Loading the adapters.</div>
          {:then list}
            <list.default view={router.adapterView === 'devices' ? 'devices' : router.adapterView === 'scans' ? 'scans' : 'list'} />
          {/await}
        {/if}
      {:else if router.path === '/transcoders'}
        {#await import('./pages/Transcoders.svelte')}
          <div class="loading" aria-busy="true">Loading the transcoded streams.</div>
        {:then page}
          <page.default />
        {/await}
      {:else if router.path === '/media'}
        {#if router.mediaId}
          {#await import('./pages/MediaItem.svelte')}
            <div class="loading" aria-busy="true">Loading the file.</div>
          {:then page}
            {#key router.mediaId}
              <page.default id={router.mediaId} />
            {/key}
          {/await}
        {:else}
          {#await import('./pages/Media.svelte')}
            <div class="loading" aria-busy="true">Loading the media library.</div>
          {:then page}
            <page.default />
          {/await}
        {/if}
      {:else if router.path === '/sessions'}
        <Sessions />
      {:else if router.path === '/epg'}
        <Epg />
      {:else if router.path === '/logs'}
        <Logs />
      {:else if router.path === '/transcoders'}
        <Transcoders />
      {:else if router.path === '/settings'}
        <SettingsShell />
      {/if}
  </main>
  </div>
</div>
<ListenerReconnect />

{/if}

<Toasts />
<GeneratedSecrets />

<style>
  .shell {
    display: flex;
    align-items: flex-start;
    min-height: 100vh;
    background: var(--paper);
  }
  .col {
    flex: 1;
    min-width: 0;
    min-height: 100vh;
    display: flex;
    flex-direction: column;
  }
  .checking {
    min-height: 100vh;
    background: var(--paper);
  }
  .loading {
    padding: 24px 28px;
    color: var(--muted);
  }
  main {
    flex: 1;
    min-width: 0;
    padding-bottom: 32px;
    display: flex;
    flex-direction: column;
  }
  main > :global(.pg) {
    flex: 1;
  }
  main.kiosk {
    padding-bottom: 0;
  }
</style>
