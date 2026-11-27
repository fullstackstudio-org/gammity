<script lang="ts">
  // Active client sessions (HTTP-TS viewers), refreshed every two seconds.
  import type { SessionInfo } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { bytes, duration, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { streamHref } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';

  let sessions = $state<SessionInfo[] | null>(null);
  let failure = $state<string | null>(null);
  let search = $state('');

  $effect(() => {
    let alive = true;
    let timer: number | undefined;
    async function poll() {
      try {
        const next = await api.get<SessionInfo[]>('/sessions');
        if (!alive) return;
        sessions = next;
        failure = null;
      } catch (e) {
        if (alive) failure = errorText(e);
      }
      if (alive) timer = window.setTimeout(poll, 2000);
    }
    void poll();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  });

  const names = $derived(Object.fromEntries(live.streams.map((s) => [s.id, s.name])) as Record<string, string>);
  const visible = $derived(
    (sessions ?? []).filter((s) => {
      const q = search.trim().toLowerCase();
      if (!q) return true;
      return [s.stream, names[s.stream] ?? '', s.output, s.remote ?? '', s.user_agent ?? '']
        .join(' ')
        .toLowerCase()
        .includes(q);
    }),
  );
  const totalBytes = $derived(visible.reduce((sum, s) => sum + s.bytes_sent, 0));

  async function close(s: SessionInfo) {
    try {
      await api.delete(`/sessions/${s.id}`);
      toasts.show('ok', `Session ${s.id} closed.`);
      sessions = (sessions ?? []).filter((x) => x.id !== s.id);
    } catch (e) {
      toasts.show('bad', `Session not closed: ${errorText(e)}`);
    }
  }
</script>

<PageHeader title="Sessions" context="Viewers and destinations connected right now." />

<div class="pg" class:stale={live.stale}>
  <div class="bar">
    <label>
      <span class="sr-only">Search sessions</span>
      <input type="search" bind:value={search} placeholder="Search by stream or client" class="field" />
    </label>
    <div class="sums">
      <span class="t-label">Active <strong class="num ink">{int(visible.length)}</strong></span>
      <span class="t-label">Sent <strong class="num ink">{bytes(totalBytes)}</strong></span>
    </div>
  </div>

  {#if failure}
    <div class="panel alert">Could not load sessions: {failure}</div>
  {/if}

  <div class="panel scroll">
    <table class="tbl">
      <thead>
        <tr>
          <th>Stream</th><th>Output</th><th>Client</th><th>Player</th>
          <th class="r">Duration</th><th class="r">Sent</th><th class="r">Missed</th><th class="r">Action</th>
        </tr>
      </thead>
      <tbody>
        {#each visible as s (s.id)}
          <tr>
            <td>
              <a href={streamHref(s.stream)} class="sname">{names[s.stream] ?? s.stream}</a>
              <div class="mono muted">{s.stream}</div>
            </td>
            <td class="mono">{s.output}</td>
            <td class="mono">{s.remote ?? '-'}</td>
            <td class="ua muted" title={s.user_agent ?? ''}>{s.user_agent ?? '-'}</td>
            <td class="r num">{duration(s.age_s)}</td>
            <td class="r num">{bytes(s.bytes_sent)}</td>
            <td class="r num" class:bad={s.dropped_chunks > 0}>{int(s.dropped_chunks)}</td>
            <td class="r"><ConfirmButton label="Close session" confirmText="Close session?" danger small onconfirm={() => close(s)} /></td>
          </tr>
        {:else}
          <tr>
            <td colspan="8" class="empty">
              {sessions === null ? 'Loading sessions.' : 'No active sessions. Viewers show up here as soon as they start watching.'}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</div>

<style>
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }
  .sums {
    display: flex;
    gap: 20px;
  }
  .ink {
    color: var(--ink);
    margin-left: 4px;
  }
  .scroll {
    overflow-x: auto;
  }
  .alert {
    padding: 12px 16px;
    color: var(--alarm);
  }
  .sname {
    font-weight: 600;
    text-decoration: none;
  }
  .sname:hover {
    color: var(--accent);
    text-decoration: underline;
  }
  .muted {
    color: var(--muted);
  }
  .ua {
    max-width: 22rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 13px;
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .empty {
    padding: 36px 16px !important;
    text-align: center;
    color: var(--muted);
  }
</style>
