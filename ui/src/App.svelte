<script lang="ts">
  import { auth } from './lib/auth.svelte';
  import { api } from './lib/api';
  import type { MeInfo } from './lib/api-types';
  import PasswordDialog from './lib/components/PasswordDialog.svelte';
  import TwoFactorSetup from './lib/components/TwoFactorSetup.svelte';
  import { live } from './lib/live.svelte';
  import { mosaic } from './lib/mosaic.svelte';
  import { router } from './lib/router.svelte';
  import { servers } from './lib/servers.svelte';
  import Login from './pages/Login.svelte';
  import Banners from './lib/components/Banners.svelte';
  import Rail from './lib/components/Rail.svelte';
  import { sectionOf } from './lib/settings';
  import Toasts from './lib/components/Toasts.svelte';
  import Config from './pages/Config.svelte';
  import Epg from './pages/Epg.svelte';
  import Logs from './pages/Logs.svelte';
  import Mosaic from './pages/Mosaic.svelte';
  import Multiplexes from './pages/Multiplexes.svelte';
  import Overview from './pages/Overview.svelte';
  import Sessions from './pages/Sessions.svelte';
  import StreamDetail from './pages/StreamDetail.svelte';
  import Cas from './pages/Cas.svelte';
  import Streams from './pages/Streams.svelte';
  import System from './pages/System.svelte';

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

  // The other servers of `ui.servers` (the switcher may reopen the one of the last visit).
  $effect(() => {
    if (usable && !servers.loaded) void servers.load();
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
  <div class="forced">
    <div class="panel forced-card">
      <h1>Set up two-factor authentication</h1>
      <p>This server asks every account like yours for a code from an authenticator app at sign-in.</p>
      <TwoFactorSetup ondone={() => void loadAccount()} />
      <button type="button" class="btn" onclick={() => void auth.logout()}>Sign out</button>
    </div>
  </div>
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
      {:else if router.path === '/servers'}
        {#await import('./pages/Servers.svelte')}
          <div class="loading" aria-busy="true">Loading the servers.</div>
        {:then page}
          <page.default />
        {/await}
      {:else if router.path === '/streams'}
        {#if router.creating}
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
            {#key router.adapterId}
              <scan.default id={router.adapterId} />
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
            <list.default view={router.adapterView === 'devices' ? 'devices' : 'list'} />
          {/await}
        {/if}
      {:else if router.path === '/sessions'}
        <Sessions />
      {:else if router.path === '/epg'}
        <Epg />
      {:else if router.path === '/logs'}
        <Logs />
      {:else if router.path === '/cas'}
        <Cas />
      {:else if router.path === '/settings'}
        {@const section = sectionOf(router.settingsSection)}
        {#if section}
          {#key section.key}
            {#if section.kind === 'form'}
              {#await import('./pages/SettingsForm.svelte')}
                <div class="loading" aria-busy="true">Loading the settings.</div>
              {:then form}
                <form.default {section} />
              {/await}
            {:else if section.key === 'users'}
              {#await import('./pages/Users.svelte')}
                <div class="loading" aria-busy="true">Loading users.</div>
              {:then users}
                <users.default />
              {/await}
            {:else if section.key === 'system'}
              <System />
            {:else if section.key === 'import'}
              {#await import('./pages/Import.svelte')}
                <div class="loading" aria-busy="true">Loading the import.</div>
              {:then page}
                <page.default />
              {/await}
            {:else if section.key === 'versions'}
              {#await import('./pages/ConfigHistory.svelte')}
                <div class="loading" aria-busy="true">Loading the config versions.</div>
              {:then page}
                <page.default />
              {/await}
            {:else if section.key === 'audit'}
              {#await import('./pages/AuditLog.svelte')}
                <div class="loading" aria-busy="true">Loading the audit log.</div>
              {:then page}
                <page.default />
              {/await}
            {:else}
              <Config />
            {/if}
          {/key}
        {/if}
      {/if}
  </main>
  </div>
</div>

{/if}

<Toasts />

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
  .forced {
    display: grid;
    place-items: center;
    min-height: 100vh;
    padding: 24px 16px;
    box-sizing: border-box;
    background: var(--paper);
  }
  .forced-card {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 14px;
    width: 100%;
    max-width: 440px;
    padding: 28px 24px 24px;
    box-sizing: border-box;
  }
  .forced-card h1 {
    margin: 0;
    font-size: 18px;
    font-weight: 600;
  }
  .forced-card p {
    margin: 0;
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
