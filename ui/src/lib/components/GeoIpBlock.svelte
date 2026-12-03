<script lang="ts">
  // Settings, Storage: the state of the country database, as the lead of the Countries group (the
  // form section around it comes from SettingsForm). The database is downloaded by gammity in the
  // background; this says what is in use, how old it is, whether a download is running or failed,
  // and carries the credit that DB-IP's licence (CC BY 4.0) asks for wherever countries are shown.
  import { onMount } from 'svelte';
  import { api } from '../api';
  import type { GeoIpStatus } from '../api-types';
  import { live } from '../live.svelte';

  const date = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short', year: 'numeric' });
  const dateTime = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit', hour12: false });

  let status = $state.raw<GeoIpStatus | null>(null);
  let failed = $state(false);

  async function load() {
    try {
      status = await api.get<GeoIpStatus>('/geoip');
      failed = false;
    } catch {
      failed = true;
    }
  }

  onMount(() => {
    void load();
    // While the first download runs the state changes in seconds; otherwise it hardly changes.
    const timer = setInterval(() => void load(), 5000);
    return () => clearInterval(timer);
  });
  // A changed setting (on, off, another file or address) shows its new state at once.
  $effect(() => {
    void live.configChange.seq;
    void load();
  });

  const when = (iso: string | null | undefined, fmt = dateTime) => (iso ? fmt.format(new Date(iso)) : '');
  /** "DBIP-Country-Lite" as "DB-IP Country Lite"; other names lose their hyphens. */
  function kind(t: string): string {
    const m = /^DBIP-(.*)$/.exec(t);
    const rest = (m ? m[1] : t).replace(/-/g, ' ');
    return m ? `DB-IP ${rest}` : rest;
  }

  const headline = $derived.by(() => {
    if (!status) return failed ? 'The state of the database is not available.' : 'Loading.';
    switch (status.state) {
      case 'disabled':
        return 'Off. Sessions have no country.';
      case 'loading':
        return status.downloading ? 'Downloading the country database.' : 'Waiting for the country database.';
      case 'failed':
        return 'No country database. Sessions have no country.';
      default:
        return `Countries come from ${status.database_type ? kind(status.database_type) : 'the database'}.`;
    }
  });
</script>

<div class="geo" aria-busy={status?.state === 'loading'}>
  <p class="lead">{headline}</p>
  {#if status && status.state !== 'disabled'}
    {#if status.state === 'loaded'}
      <dl class="facts">
        <div>
          <dt>Source</dt>
          <dd>{status.source === 'file' ? 'A file on this server' : 'Downloaded by gammity, renewed monthly'}</dd>
        </div>
        {#if status.build_date}
          <div>
            <dt>Built</dt>
            <dd>{when(status.build_date, date)}</dd>
          </div>
        {/if}
        {#if status.downloaded_at}
          <div>
            <dt>Downloaded</dt>
            <dd>{when(status.downloaded_at)}{#if status.downloading}<span class="muted"> · renewing</span>{/if}</dd>
          </div>
        {:else if status.loaded_at}
          <div>
            <dt>Read</dt>
            <dd>{when(status.loaded_at)}</dd>
          </div>
        {/if}
      </dl>
    {/if}
    {#if status.error}
      <p class="bad" role="status">
        {status.state === 'loaded' ? 'The last renewal failed, the current database stays in use. ' : ''}{status.error}
      </p>
    {/if}
    {#if status.attribution}
      <p class="muted small"><a href="https://db-ip.com" target="_blank" rel="noopener noreferrer">{status.attribution}</a> (CC BY 4.0).</p>
    {/if}
  {/if}
</div>

<style>
  .geo {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    min-width: 0;
  }
  .geo p {
    margin: 0;
  }
  .lead {
    font-size: var(--t-body);
    font-weight: 600;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    gap: 0 var(--s-5);
    margin: 0;
  }
  .facts > div {
    min-width: 0;
    padding: var(--s-3) 0;
    border-top: 1px solid var(--line);
  }
  .facts dt {
    margin-bottom: 2px;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .facts dd {
    margin: 0;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .muted {
    color: var(--ink-2);
  }
  .small {
    font-size: var(--t-small);
  }
  .bad {
    color: var(--alarm);
    overflow-wrap: anywhere;
  }
</style>
