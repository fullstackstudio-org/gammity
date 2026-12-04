<script lang="ts">
  // The archives (catch-up) that come over the link from one upstream: relayed on request, or kept as
  // a copy. A stream shows here when it is configured with a catch-up source or derived from an
  // upstream, and the archive says that this upstream is where it comes from.
  import { api } from '../../lib/api';
  import type { DvrSyncInfo, StreamDvrInfo } from '../../lib/api-types';
  import { bytes, int } from '../../lib/format';
  import { lagText } from '../../lib/link';
  import { live } from '../../lib/live.svelte';
  import './nodepage.css';

  let { upstream }: { upstream: string } = $props();

  interface Row {
    stream: string;
    name: string;
    sync: DvrSyncInfo;
  }
  let rows = $state.raw<Row[]>([]);

  const MIRROR_STATE: Record<string, string> = {
    starting: 'Starting',
    syncing: 'Catching up',
    live: 'Up to date',
    paused: 'Paused',
    not_shared: 'Not shared by the upstream',
    provider_incompatible: 'Upstream too old',
    unavailable: 'Upstream unavailable',
    error: 'Error',
  };
  const modeWord = (m: string) => (m === 'mirror' ? 'Copy' : m === 'proxy' ? 'Relay' : 'Repair');

  /** Streams whose archive can come over the link: configured with a catch-up source, or derived. */
  const candidates = $derived.by(() => {
    const config = (live.configRaw ?? {}) as { streams?: { id?: string; dvr?: { sync?: unknown } }[] };
    const configured = (config.streams ?? []).filter((s) => s.dvr?.sync).map((s) => String(s.id));
    const derived = live.streams.filter((s) => s.origin && s.dvr).map((s) => s.id);
    return [...new Set([...configured, ...derived])].slice(0, 24);
  });
  const key = $derived(candidates.join('\n'));

  $effect(() => {
    void key;
    const ids = candidates;
    let alive = true;
    const load = async () => {
      const found = await Promise.all(
        ids.map(async (id): Promise<Row | null> => {
          try {
            const info = await api.get<StreamDvrInfo>(`/streams/${encodeURIComponent(id)}/dvr`);
            if (!info.sync || info.sync.provider !== upstream) return null;
            return { stream: id, name: live.streams.find((s) => s.id === id)?.name ?? id, sync: info.sync };
          } catch {
            return null;
          }
        }),
      );
      if (alive) rows = found.filter((r): r is Row => r !== null);
    };
    void load();
    const timer = window.setInterval(() => void load(), 5000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  });
</script>

{#if rows.length === 0}
  <p class="np-empty">No archive comes from this server now.</p>
{:else}
  <table class="np-table" aria-label="Archives over the link">
    <thead><tr><th>Stream</th><th>How</th><th>State</th><th class="r">Behind</th></tr></thead>
    <tbody>
      {#each rows as a (a.stream)}
        <tr data-archive={a.stream}>
          <td><a href="#/streams/{encodeURIComponent(a.stream)}">{a.name}</a></td>
          <td>{modeWord(a.sync.mode)}</td>
          <td>
            {#if a.sync.mode === 'mirror'}
              {MIRROR_STATE[a.sync.state ?? ''] ?? a.sync.state ?? '–'}
              {#if a.sync.error}<span class="sub bad">{a.sync.error}</span>{/if}
              {#if (a.sync.diverged ?? 0) > 0}<span class="sub">{int(a.sync.diverged ?? 0)} {a.sync.diverged === 1 ? 'copy differs' : 'copies differ'} from the upstream's and {a.sync.diverged === 1 ? 'was' : 'were'} kept</span>{/if}
            {:else}
              <span class="sub">Requests go to the upstream</span>
            {/if}
          </td>
          <td class="r num" data-lag>
            {#if a.sync.mode === 'mirror' && a.sync.lag_s !== null && a.sync.lag_s !== undefined}
              {lagText(a.sync.lag_s)}{#if a.sync.bytes_behind}<span class="sub">{bytes(a.sync.bytes_behind)} to copy</span>{/if}
            {:else}–{/if}
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
{/if}
