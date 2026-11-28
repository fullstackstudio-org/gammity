<script lang="ts">
  // All servers: this one and every server of `ui.servers`, with stream counts and health. This
  // server asks the others itself (`GET /servers/overview`), so the page needs no token.
  import { api, errorText } from '../lib/api';
  import type { ServerOverview } from '../lib/api-types';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import { duration, int } from '../lib/format';
  import { servers } from '../lib/servers.svelte';
  import { target } from '../lib/target.svelte';
  import { toasts } from '../lib/toast.svelte';

  const REFRESH_MS = 10_000;

  let rows = $state<ServerOverview[]>([]);
  let loaded = $state(false);
  let failure = $state<string | null>(null);

  async function refresh() {
    try {
      rows = await api.get<ServerOverview[]>('/servers/overview');
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
    loaded = true;
  }

  $effect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), REFRESH_MS);
    return () => window.clearInterval(timer);
  });

  const totals = $derived.by(() => {
    const up = rows.filter((r) => r.reachable);
    return {
      servers: rows.length,
      down: rows.length - up.length,
      streams: up.reduce((n, r) => n + (r.streams_total ?? 0), 0),
      onair: up.reduce((n, r) => n + (r.streams_onair ?? 0), 0),
      errors: up.reduce((n, r) => n + (r.streams_error ?? 0), 0),
      sessions: up.reduce((n, r) => n + (r.sessions ?? 0), 0),
    };
  });

  async function open(row: ServerOverview) {
    await servers.select(row.local ? null : (row.name ?? null));
    if (servers.needsToken) {
      toasts.show('warn', `Choose ${row.name} in the server switcher to enter its API token.`);
      return;
    }
    if (servers.error) {
      toasts.show('bad', servers.error);
      return;
    }
    window.location.hash = '#/overview';
  }

  function shown(row: ServerOverview): boolean {
    return row.local ? !target.remote : target.name === row.name;
  }
</script>

<PageHeader title="All servers" context="This server and the servers in ui.servers, refreshed every 10 seconds." />

<div class="pg">
  <p class="sum num" role="status">
    {#if loaded}
      {totals.servers} servers{#if totals.down > 0}, <span class="bad">{totals.down} unreachable</span>{/if}.
      {int(totals.onair)} of {int(totals.streams)} streams online{#if totals.errors > 0}, <span class="bad">{int(totals.errors)} with errors</span>{/if},
      {int(totals.sessions)} sessions.
    {:else}
      Asking the servers.
    {/if}
  </p>
  {#if failure}<p class="bad">{failure}</p>{/if}

  <div class="panel scroll">
    <table class="tbl">
      <thead>
        <tr>
          <th>Server</th>
          <th>State</th>
          <th class="r">Online</th>
          <th class="r">Errors</th>
          <th class="r">Sessions</th>
          <th>Version</th>
          <th class="r">Uptime</th>
          <th class="r"><span class="sr">Actions</span></th>
        </tr>
      </thead>
      <tbody>
        {#each rows as row (row.local ? '' : row.name)}
          <tr class:down={!row.reachable}>
            <td>
              <div class="name display">{row.local ? 'This server' : row.name}</div>
              <div class="mono muted">{row.local ? (row.hostname ?? '') : row.url}</div>
            </td>
            <td>
              {#if row.reachable}
                <span class="state ok"><svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true"><circle cx="5" cy="5" r="4.5" fill="currentColor" /></svg> Reachable</span>
              {:else}
                <span class="state bad" title={row.error ?? undefined}><svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true"><rect x="0.75" y="0.75" width="8.5" height="8.5" fill="currentColor" /></svg> {row.error ?? 'Unreachable'}</span>
              {/if}
            </td>
            <td class="r num">{row.reachable ? `${row.streams_onair ?? 0} of ${row.streams_total ?? 0}` : '-'}</td>
            <td class="r num" class:bad={(row.streams_error ?? 0) > 0}>{row.reachable ? (row.streams_error ?? 0) : '-'}</td>
            <td class="r num">{row.reachable ? int(row.sessions ?? 0) : '-'}</td>
            <td class="num muted">{row.version ?? '-'}</td>
            <td class="r num">{row.uptime_s !== undefined && row.uptime_s !== null ? duration(row.uptime_s) : '-'}</td>
            <td class="r">
              {#if shown(row)}
                <span class="muted">Shown</span>
              {:else if row.reachable}
                <button type="button" class="btn small" onclick={() => void open(row)}>Show</button>
              {/if}
            </td>
          </tr>
        {:else}
          <tr><td colspan="8" class="empty">{loaded ? 'No servers.' : 'Loading.'}</td></tr>
        {/each}
      </tbody>
    </table>
  </div>
</div>

<style>
  .sum {
    font-size: 14.5px;
  }
  .bad {
    color: var(--alarm);
  }
  .name {
    font-size: 16px;
    font-weight: 600;
  }
  .muted {
    color: var(--muted);
  }
  .state {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 13.5px;
  }
  .state.ok {
    color: var(--onair);
  }
  tr.down .name {
    color: var(--muted);
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
</style>
