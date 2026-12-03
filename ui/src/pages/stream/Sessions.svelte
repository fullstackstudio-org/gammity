<script lang="ts">
  // The Sessions tab of a stream: key figures for this stream (viewers now, what goes out to them,
  // sessions and watch time in the last 24 hours, the protocol and client most used), one calm
  // status line, then the live sessions of the stream. Live numbers come from the WebSocket; the
  // 24-hour numbers come from the session statistics (`/stats/summary`, finished sessions) and
  // are completed with the sessions that are still open.
  import { onMount } from 'svelte';
  import type { SessionSummary } from '../../lib/api-types';
  import { api } from '../../lib/api';
  import { bitrate, bitrateParts, bytes, duration, int } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import SessionsTable from '../../lib/components/SessionsTable.svelte';
  import StatStrip, { type Figure } from '../../lib/components/StatStrip.svelte';
  import type { StreamState } from './state.svelte';

  let { st }: { st: StreamState } = $props();

  const DAY = 24 * 60 * 60_000;
  const REFRESH_MS = 30_000;
  /** Seconds of delivered bit rate kept for the sparkline (the page keeps it while the tab is open). */
  const KEEP = 600;
  const PROTOCOLS: Record<string, string> = { http_ts: 'HTTP-TS', hls: 'HLS', dash: 'DASH', srt: 'SRT', rtmp: 'RTMP', rtsp: 'RTSP', icecast: 'Radio' };
  const protocolName = (p: string) => PROTOCOLS[p] ?? p;

  const mine = $derived(live.sessions.filter((s) => s.stream === st.id));
  const viewers = $derived(mine.length);
  const rate = $derived(mine.reduce((sum, s) => sum + s.bitrate_bps, 0));

  // ---- the last 24 hours, from the records of finished sessions ----------------------------
  let byProtocol = $state<SessionSummary | null>(null);
  let byClient = $state<SessionSummary | null>(null);
  let failed = $state(false);

  async function load(id: string) {
    const to = new Date();
    const q = new URLSearchParams({ from: new Date(to.getTime() - DAY).toISOString(), to: to.toISOString(), stream: id });
    try {
      const [p, c] = await Promise.all([
        api.get<SessionSummary>(`/stats/summary?${q}&group_by=protocol`),
        api.get<SessionSummary>(`/stats/summary?${q}&group_by=client`),
      ]);
      if (id !== st.id) return;
      byProtocol = p;
      byClient = c;
      failed = false;
    } catch {
      if (id === st.id) failed = true;
    }
  }

  // ---- delivered bit rate, one sample a second ----------------------------------------------
  let delivered = $state.raw<number[]>([]);

  onMount(() => {
    const id = st.id;
    void load(id);
    const refresh = setInterval(() => void load(id), REFRESH_MS);
    const sample = setInterval(() => (delivered = [...delivered, rate].slice(-KEEP)), 1000);
    return () => {
      clearInterval(refresh);
      clearInterval(sample);
    };
  });

  const peak = (values: number[]) => (values.length > 0 ? Math.max(...values) : 0);

  // Sessions still open belong to the 24 hours as well: records are written when a session ends.
  const now = $derived(live.now + live.clockOffsetMs);
  const openWatch = $derived(mine.reduce((sum, s) => sum + Math.max(0, (now - s.started_at_ms) / 1000), 0));
  const totals = $derived(byProtocol?.totals);
  const ready = $derived(totals !== undefined);
  const sessions24 = $derived((totals?.sessions ?? 0) + viewers);
  const avgWatch = $derived(sessions24 > 0 ? ((totals?.watch_seconds ?? 0) + openWatch) / sessions24 : 0);
  const peakViewers = $derived(Math.max(totals?.peak_concurrent ?? 0, peak(st.hist?.viewers ?? []), viewers));

  /** Share of the sessions per key, biggest first, finished and open sessions together. */
  function shares(rows: { key: string; n: number }[], open: Map<string, number>): { key: string; n: number }[] {
    const all = new Map<string, number>();
    for (const r of rows) if (r.key) all.set(r.key, (all.get(r.key) ?? 0) + r.n);
    for (const [k, n] of open) if (k) all.set(k, (all.get(k) ?? 0) + n);
    return [...all.entries()].map(([key, n]) => ({ key, n })).sort((a, b) => b.n - a.n || a.key.localeCompare(b.key));
  }
  function countOpen(key: (s: (typeof mine)[number]) => string | null | undefined): Map<string, number> {
    const m = new Map<string, number>();
    for (const s of mine) {
      const k = key(s);
      if (k) m.set(k, (m.get(k) ?? 0) + 1);
    }
    return m;
  }

  const protocols = $derived(
    shares(
      (byProtocol?.rows ?? []).map((r) => ({ key: r.protocol ?? '', n: r.sessions })),
      countOpen((s) => s.protocol),
    ),
  );
  const clients = $derived(
    shares(
      (byClient?.rows ?? []).map((r) => ({ key: r.client ?? '', n: r.sessions })),
      countOpen((s) => s.client),
    ),
  );
  const protocolTotal = $derived(protocols.reduce((sum, p) => sum + p.n, 0));

  /** "38 min" as a number and a unit, so it is set like the other figures; longer spans stay whole. */
  function watchParts(seconds: number): { value: string; unit?: string } {
    const text = duration(seconds);
    const m = /^(\d+) (s|min|h|d)$/.exec(text);
    return m ? { value: m[1], unit: m[2] } : { value: text };
  }

  const out = $derived(bitrateParts(rate));
  const avg = $derived(watchParts(avgWatch));
  const dash = '–';
  const figures = $derived<Figure[]>([
    {
      key: 'viewers',
      label: 'Viewers',
      value: int(viewers),
      spark: { values: st.hist?.viewers ?? [], label: 'Viewers of this stream, last minutes' },
      sub: ready ? `Peak ${int(peakViewers)} in the last 24 h` : `Peak ${int(peakViewers)} so far`,
    },
    {
      key: 'out',
      label: 'Going out',
      value: out.value,
      unit: out.unit,
      spark: { values: delivered, color: 'var(--series-2)', label: 'Bit rate to the viewers, since this tab was opened' },
      sub: peak(delivered) > 0 ? `Peak ${bitrate(peak(delivered))} so far` : 'To the viewers of this stream',
    },
    {
      key: 'sessions',
      label: 'Sessions, 24 h',
      value: ready ? int(sessions24) : dash,
      sub: ready ? `${bytes(totals?.bytes ?? 0)} delivered` : failed ? 'Statistics unavailable' : 'Loading',
    },
    {
      key: 'watch',
      label: 'Average watch time',
      value: ready && sessions24 > 0 ? avg.value : dash,
      unit: ready && sessions24 > 0 ? avg.unit : undefined,
      sub: ready ? (sessions24 > 0 ? `${duration((totals?.watch_seconds ?? 0) + openWatch)} watched in total` : 'No sessions in the last 24 h') : failed ? 'Statistics unavailable' : 'Loading',
    },
    {
      key: 'protocol',
      label: 'Top protocol',
      value: protocols.length > 0 ? protocolName(protocols[0].key) : dash,
      unit: protocols.length > 0 ? `${Math.round((protocols[0].n / protocolTotal) * 100)}%` : undefined,
      sub:
        protocols.length > 1
          ? protocols
              .slice(1, 3)
              .map((p) => `${protocolName(p.key)} ${Math.round((p.n / protocolTotal) * 100)}%`)
              .join(', ')
          : protocols.length === 1
            ? 'The only protocol in use'
            : ready ? 'No sessions in the last 24 h' : failed ? 'Statistics unavailable' : 'Loading',
    },
    {
      key: 'client',
      label: 'Top client',
      value: clients.length > 0 ? clients[0].key : dash,
      sub:
        clients.length > 0
          ? `${int(clients[0].n)} ${clients[0].n === 1 ? 'session' : 'sessions'} in the last 24 h`
          : ready ? 'No known client in the last 24 h' : failed ? 'Statistics unavailable' : 'Loading',
    },
  ]);

  const statusText = $derived.by(() => {
    if (viewers === 0) return 'No viewers right now';
    return `${int(viewers)} ${viewers === 1 ? 'viewer' : 'viewers'} now`;
  });
</script>

<div class="tab" class:stale={live.stale}>
  <StatStrip {figures} label="Summary" />

  <p class="status num" role="status">
    <span class="dot" class:on={viewers > 0} aria-hidden="true"></span>
    <strong>{statusText}</strong>
    {#if viewers > 0}
      <span class="t-small sep">{bitrate(rate)} going out</span>
    {/if}
    {#if ready}
      <span class="t-small sep">{sessions24 === 0 ? 'No sessions in the last 24 h' : `${int(sessions24)} ${sessions24 === 1 ? 'session' : 'sessions'} in the last 24 h`}</span>
    {/if}
  </p>

  <section class="block" aria-labelledby="live-sessions-h">
    <div class="head">
      <h3 id="live-sessions-h">Live sessions</h3>
      <p>Everyone connected to this stream right now. Open a row for the address, the player and the request.</p>
    </div>
    <SessionsTable streamId={st.id} tiles={false} />
  </section>
</div>

<style>
  .tab {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .status {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
    margin: 0;
  }
  .status strong {
    font-weight: 600;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--ink-3);
  }
  .dot.on {
    background: var(--onair);
  }
  .sep::before {
    content: '';
    display: inline-block;
    width: 1px;
    height: 14px;
    margin-right: var(--s-3);
    background: var(--line-strong);
    vertical-align: -2px;
  }
  .block {
    margin-top: var(--s-4);
    padding-top: var(--s-5);
    border-top: 1px solid var(--line);
  }
  .head {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-bottom: var(--s-4);
  }
  h3 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
    color: var(--ink);
  }
  .head p {
    margin: 0;
    max-width: 62ch;
    font-size: var(--t-body);
    line-height: 21px;
    color: var(--ink-2);
  }
</style>
