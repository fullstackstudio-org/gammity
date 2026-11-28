<script lang="ts">
  // Quality monitoring of one stream: the current state, the loudness per audio track with a
  // five-minute short-term loudness line against the target range, and the last incidents.
  // The state comes live with the stream detail; the histories from
  // `GET /streams/{id}/quality`, fetched again every few seconds and after every quality event.
  import type { QualityInfo, StreamQualityReport } from '../api-types';
  import { api } from '../api';
  import { live } from '../live.svelte';
  import { dateTime, duration } from '../format';

  let { id, quality }: { id: string; quality: QualityInfo | null | undefined } = $props();

  let report = $state<StreamQualityReport | null>(null);
  let failed = $state<string | null>(null);

  const QUALITY_EVENTS = new Set([
    'black_start',
    'black_end',
    'freeze_start',
    'freeze_end',
    'silence_start',
    'silence_end',
    'loudness_out_of_range',
    'loudness_in_range',
  ]);
  const lastEvent = $derived((live.events[id] ?? []).find((e) => QUALITY_EVENTS.has(e.kind))?.at_ms ?? 0);

  async function load() {
    try {
      report = await api.get<StreamQualityReport>(`/streams/${encodeURIComponent(id)}/quality`);
      failed = null;
    } catch (e) {
      report = null;
      failed = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    if (!quality) return;
    void lastEvent;
    void load();
    const t = setInterval(load, 5000);
    return () => clearInterval(t);
  });

  const STATE_TEXT: Record<string, string> = {
    ok: 'OK',
    black: 'Black picture',
    frozen: 'Frozen picture',
    silent: 'Silence',
    loud: 'Too loud',
    quiet: 'Too quiet',
    unavailable: 'Unavailable',
  };
  const KIND_TEXT: Record<string, string> = {
    black: 'Black',
    freeze: 'Frozen',
    silence: 'Silence',
    loudness: 'Loudness',
  };

  const since = $derived.by(() => {
    if (!quality) return null;
    const s =
      quality.state === 'black'
        ? quality.black_since_ms
        : quality.state === 'frozen'
          ? quality.frozen_since_ms
          : quality.state === 'silent'
            ? quality.silent_since_ms
            : quality.state === 'loud' || quality.state === 'quiet'
              ? quality.loudness_since_ms
              : null;
    return s ?? null;
  });

  const lufs = (v: number | null | undefined) => (v == null ? '-' : v.toFixed(1));

  // The loudness line: -60 to 0 LUFS, the target range shaded.
  const W = 240;
  const H = 48;
  const LO = -60;
  const y = (v: number) => H - ((Math.max(LO, Math.min(0, v)) - LO) / -LO) * H;
  function path(points: { at_ms: number; lufs?: number | null }[]): string {
    if (points.length < 2) return '';
    const t0 = points[0].at_ms;
    const span = Math.max(1, points[points.length - 1].at_ms - t0);
    let d = '';
    let pen = false;
    for (const p of points) {
      if (p.lufs == null) {
        pen = false;
        continue;
      }
      const x = ((p.at_ms - t0) / span) * W;
      d += `${pen ? 'L' : 'M'}${x.toFixed(1)} ${y(p.lufs).toFixed(1)}`;
      pen = true;
    }
    return d;
  }
  const series = (pid: number) => report?.loudness_history.find((s) => s.pid === pid)?.points ?? [];
</script>

{#if quality}
  <div class="panel qpanel" data-testid="quality-panel">
    <div class="panel-head">Quality</div>
    <div class="body">
      <div class="state">
        <span class="badge s-{quality.state}">{STATE_TEXT[quality.state] ?? quality.state}</span>
        {#if since}
          <span class="t-small num">since {duration((live.now - since) / 1000)}</span>
        {/if}
        <span class="t-small">Picture: {quality.video}{quality.video_pid != null ? ` (PID ${quality.video_pid})` : ''}, audio: {quality.audio}</span>
      </div>
      {#if quality.reason}<div class="t-small reason">{quality.reason}</div>{/if}

      {#if quality.tracks.length > 0}
        <table class="tracks">
          <thead>
            <tr>
              <th>Audio</th>
              <th class="r">M</th>
              <th class="r">S</th>
              <th class="r">I</th>
              <th class="r">Peak</th>
              <th>Short-term, 5 min</th>
            </tr>
          </thead>
          <tbody>
            {#each quality.tracks as t (t.pid)}
              <tr>
                <td>
                  <span class="mono">{t.pid}</span>
                  {#if t.language}<span class="tag">{t.language}</span>{/if}
                  <span class="t-small">{t.codec}</span>
                  {#if t.silent_since_ms}<span class="bad">silent</span>
                  {:else if t.loudness !== 'in_range'}<span class="warn">{t.loudness}</span>{/if}
                </td>
                <td class="r num">{lufs(t.momentary_lufs)}</td>
                <td class="r num">{lufs(t.short_term_lufs)}</td>
                <td class="r num">{lufs(t.integrated_lufs)}</td>
                <td class="r num">{lufs(t.true_peak_dbtp)}</td>
                <td>
                  {#if report}
                    <svg width={W} height={H} viewBox="0 0 {W} {H}" role="img" aria-label="Short-term loudness of PID {t.pid}">
                      <rect
                        x="0"
                        width={W}
                        y={y(report.target_lufs + report.tolerance_lu)}
                        height={y(report.target_lufs - report.tolerance_lu) - y(report.target_lufs + report.tolerance_lu)}
                        class="band"
                      />
                      <line x1="0" x2={W} y1={y(report.target_lufs)} y2={y(report.target_lufs)} class="target" />
                      <path d={path(series(t.pid))} class="line" />
                    </svg>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
        <div class="t-small">LUFS (EBU R128): momentary, short-term, integrated since the monitor started; true peak in dBTP.{#if report} Target {report.target_lufs} ± {report.tolerance_lu} LU.{/if}</div>
      {/if}

      <div class="counts t-small num">
        Incidents: {quality.incidents_total.black} black, {quality.incidents_total.freeze} frozen,
        {quality.incidents_total.silence} silence, {quality.incidents_total.loudness} loudness
        {#if quality.dropped_chunks > 0}; {quality.dropped_chunks} chunks skipped by the monitor{/if}
        {#if quality.restarts > 0}; ffmpeg restarted {quality.restarts} times{/if}
      </div>

      {#if report && report.incidents.length > 0}
        <table class="incidents">
          <thead><tr><th>Started</th><th>Lasted</th><th>Kind</th><th>Detail</th></tr></thead>
          <tbody>
            {#each report.incidents.slice(0, 20) as i (`${i.kind}-${i.pid}-${i.started_ms}`)}
              <tr>
                <td class="num">{dateTime(i.started_ms)}</td>
                <td class="num">{i.ended_ms ? duration((i.ended_ms - i.started_ms) / 1000) : 'ongoing'}</td>
                <td>{KIND_TEXT[i.kind] ?? i.kind}{i.pid != null ? ` (PID ${i.pid})` : ''}</td>
                <td class="t-small">{i.detail}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else if report}
        <div class="t-small">No incidents yet.</div>
      {:else if failed}
        <div class="t-small">Could not load the incident history: {failed}</div>
      {/if}
    </div>
  </div>
{/if}

<style>
  .body {
    padding: 12px 16px;
    display: grid;
    gap: 10px;
  }
  .state {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 10px;
  }
  .badge {
    font-weight: 700;
  }
  .s-ok {
    color: var(--onair);
  }
  .s-black,
  .s-frozen,
  .s-silent {
    color: var(--alarm);
  }
  .s-loud,
  .s-quiet {
    color: var(--caution);
  }
  .s-unavailable {
    color: var(--idle);
  }
  .reason {
    color: var(--muted);
  }
  table {
    border-collapse: collapse;
    width: 100%;
  }
  th,
  td {
    text-align: left;
    padding: 3px 8px 3px 0;
    vertical-align: middle;
  }
  th {
    font-size: 12px;
    color: var(--muted);
    font-weight: 600;
  }
  .r {
    text-align: right;
  }
  .tag {
    margin-left: 4px;
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
    margin-left: 4px;
  }
  .warn {
    color: var(--caution);
    font-weight: 600;
    margin-left: 4px;
  }
  .band {
    fill: var(--onair);
    opacity: 0.12;
  }
  .target {
    stroke: var(--onair);
    stroke-dasharray: 3 3;
    stroke-width: 1;
  }
  .line {
    fill: none;
    stroke: var(--accent);
    stroke-width: 1.5;
  }
  .incidents td {
    border-top: 1px solid var(--line);
  }
</style>
