<script lang="ts">
  import { auth } from './lib/auth.svelte';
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

  // The live socket runs only while someone is logged in.
  $effect(() => {
    if (auth.status === 'ready') live.start();
    else if (auth.status === 'login') live.stop();
  });

  // The other servers of `ui.servers` (the switcher may reopen the one of the last visit).
  $effect(() => {
    if (auth.status === 'ready' && !servers.loaded) void servers.load();
  });

  /** Kiosk mode of the mosaic: nothing but the wall. */
  const kiosk = $derived(mosaic.kiosk && router.path === '/mosaic');
</script>

{#if auth.status === 'login'}
  <Login />
{:else if auth.status === 'checking'}
  <div class="checking" aria-busy="true"></div>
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
      {:else if router.path === '/transcoders'}
        {#await import('./pages/Transcoders.svelte')}
          <div class="loading" aria-busy="true">Loading the transcoders.</div>
        {:then page}
          <page.default />
        {/await}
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
