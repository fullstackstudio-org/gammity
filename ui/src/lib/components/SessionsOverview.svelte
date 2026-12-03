<script lang="ts">
  // The key figures of the global Sessions page (Live tab): viewers now and what goes out to them
  // (live, from the WebSocket, with a sparkline over the time the page is open), sessions and
  // watch time of the last 24 hours, and the protocol and client used most (from the session
  // statistics, `/stats/summary`, completed with the sessions that are still open). Under the
  // strip, one calm status line.
  import { onMount } from 'svelte';
  import type { SessionSummary } from '../api-types';
  import { api } from '../api';
  import { bitrate, bitrateParts, bytes, duration, int } from '../format';
  import { live } from '../live.svelte';
  import StatStrip, { type Figure } from './StatStrip.svelte';

  const DAY = 24 * 60 * 60_000;
  const REFRESH_MS = 30_000;
  /** Seconds of samples kept for the sparklines (kept while the page is open). */
  const KEEP = 600;
  const PROTOCOLS: Record<string, string> = { http_ts: 'HTTP-TS', hls: 'HLS', dash: 'DASH', srt: 'SRT', rtmp: 'RTMP', rtsp: 'RTSP', icecast: 'Radio' };
  const protocolName = (p: string) => PROTOCOLS[p] ?? p;

  const open = $derived(live.sessions);
  const viewers = $derived(open.length);
  const rate = $derived(open.reduce((sum, s) => sum + s.bitrate_bps, 0));
  const streams = $derived(new Set(open.map((s) => s.stream)).size);

  // ---- the last 24 hours, from the records of finished sessions ----------------------------
  let byProtocol = $state<SessionSummary | null>(null);
  let byClient = $state<SessionSummary | null>(null);
  let failed = $state(false);

  async function load() {
    const to = new Date();
    const q = new URLSearchParams({ from: new Date(to.getTime() - DAY).toISOString(), to: to.toISOString() });
    try {
      const [p, c] = await Promise.all([
        api.get<SessionSummary>(`/stats/summary?${q}&group_by=protocol`),
        api.get<SessionSummary>(`/stats/summary?${q}&group_by=client`),
      ]);
      byProtocol = p;
      byClient = c;
      failed = false;
    } catch {
      failed = true;
    }
  }

  // ---- viewers and delivered bit rate, one sample a second ----------------------------------
  let viewerHist = $state.raw<number[]>([]);
  let rateHist = $state.raw<number[]>([]);

  onMount(() => {
    void load();
    const refresh = setInterval(() => void load(), REFRESH_MS);
    const sample = setInterval(() => {
      viewerHist = [...viewerHist, viewers].slice(-KEEP);
      rateHist = [...rateHist, rate].slice(-KEEP);
    }, 1000);
    return () => {
      clearInterval(refresh);
      clearInterval(sample);
    };
  });

  const peak = (values: number[]) => (values.length > 0 ? Math.max(...values) : 0);

  // Sessions still open belong to the 24 hours as well: records are written when a session ends.
  const now = $derived(live.now + live.clockOffsetMs);
  const openWatch = $derived(open.reduce((sum, s) => sum + Math.max(0, (now - s.started_at_ms) / 1000), 0));
  const totals = $derived(byProtocol?.totals);
  const ready = $derived(totals !== undefined);
  const sessions24 = $derived((totals?.sessions ?? 0) + viewers);
  const avgWatch = $derived(sessions24 > 0 ? ((totals?.watch_seconds ?? 0) + openWatch) / sessions24 : 0);
  const peakViewers = $derived(Math.max(totals?.peak_concurrent ?? 0, peak(viewerHist), viewers));

  /** Share of the sessions per key, biggest first, finished and open sessions together. */
  function shares(rows: { key: string; n: number }[], now: Map<string, number>): { key: string; n: number }[] {
    const all = new Map<string, number>();
    for (const r of rows) if (r.key) all.set(r.key, (all.get(r.key) ?? 0) + r.n);
    for (const [k, n] of now) if (k) all.set(k, (all.get(k) ?? 0) + n);
    return [...all.entries()].map(([key, n]) => ({ key, n })).sort((a, b) => b.n - a.n || a.key.localeCompare(b.key));
  }
  function countOpen(key: (s: (typeof open)[number]) => string | null | undefined): Map<string, number> {
    const m = new Map<string, number>();
    for (const s of open) {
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
  const pct = (n: number) => `${Math.round((n / protocolTotal) * 100)}%`;

  /** "38 min" as a number and a unit, so it is set like the other figures; longer spans stay whole. */
  function watchParts(seconds: number): { value: string; unit?: string } {
    const text = duration(seconds);
    const m = /^(\d+) (s|min|h|d)$/.exec(text);
    return m ? { value: m[1], unit: m[2] } : { value: text };
  }

  const out = $derived(bitrateParts(rate));
  const avg = $derived(watchParts(avgWatch));
  const dash = '–';
  const waiting = $derived(failed ? 'Statistics unavailable' : 'Loading');
  const figures = $derived<Figure[]>([
    {
      key: 'viewers',
      label: 'Viewers now',
      value: int(viewers),
      spark: { values: viewerHist, label: 'Viewers, since this page was opened' },
      sub: ready ? `Peak ${int(peakViewers)} in the last 24 h` : `Peak ${int(peakViewers)} so far`,
    },
    {
      key: 'out',
      label: 'Going out',
      value: out.value,
      unit: out.unit,
      spark: { values: rateHist, color: 'var(--series-2)', label: 'Bit rate to the viewers, since this page was opened' },
      sub: peak(rateHist) > 0 ? `Peak ${bitrate(peak(rateHist))} so far` : 'To all viewers',
    },
    {
      key: 'sessions',
      label: 'Sessions, 24 h',
      value: ready ? int(sessions24) : dash,
      sub: ready ? `${bytes(totals?.bytes ?? 0)} delivered` : waiting,
    },
    {
      key: 'watch',
      label: 'Average watch time',
      value: ready && sessions24 > 0 ? avg.value : dash,
      unit: ready && sessions24 > 0 ? avg.unit : undefined,
      sub: ready ? (sessions24 > 0 ? `${duration((totals?.watch_seconds ?? 0) + openWatch)} watched in total` : 'No sessions in the last 24 h') : waiting,
    },
    {
      key: 'protocol',
      label: 'Top protocol',
      value: protocols.length > 0 ? protocolName(protocols[0].key) : dash,
      unit: protocols.length > 0 ? pct(protocols[0].n) : undefined,
      sub:
        protocols.length > 1
          ? protocols
              .slice(1, 3)
              .map((p) => `${protocolName(p.key)} ${pct(p.n)}`)
              .join(', ')
          : protocols.length === 1
            ? 'The only protocol in use'
            : ready
              ? 'No sessions in the last 24 h'
              : waiting,
    },
    {
      key: 'client',
      label: 'Top client',
      value: clients.length > 0 ? clients[0].key : dash,
      sub:
        clients.length > 0
          ? `${int(clients[0].n)} ${clients[0].n === 1 ? 'session' : 'sessions'} in the last 24 h`
          : ready
            ? 'No known client in 24 h'
            : waiting,
    },
  ]);

  const statusText = $derived(
    viewers === 0
      ? 'No viewers right now'
      : `${int(viewers)} ${viewers === 1 ? 'viewer' : 'viewers'} on ${int(streams)} ${streams === 1 ? 'stream' : 'streams'}`,
  );
</script>

<div class="overview">
  <StatStrip {figures} label="Summary" />

  <p class="status num" role="status">
    <span class="dot" class:on={viewers > 0} aria-hidden="true"></span>
    <strong>{statusText}</strong>
    {#if viewers > 0}
      <span class="t-small sep">{bitrate(rate)} going out</span>
    {/if}
  </p>
</div>

<style>
  .overview {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    margin-bottom: var(--s-4);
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
</style>
