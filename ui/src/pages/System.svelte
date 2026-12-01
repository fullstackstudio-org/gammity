<script lang="ts">
  // Host and process numbers: CPU, memory, network, versions. The live numbers come from the
  // WebSocket (once a second); the static facts from GET /system.
  import type { SystemInfo } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { byteRate, bytes, dateTime, duration, int, percent } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import PinDefaults from '../lib/components/PinDefaults.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import GpuPanel from '../lib/components/transcode/GpuPanel.svelte';

  let info = $state<SystemInfo | null>(null);
  let failure = $state<string | null>(null);

  $effect(() => {
    let alive = true;
    let timer: number | undefined;
    async function load() {
      try {
        const next = await api.get<SystemInfo>('/system');
        if (alive) {
          info = next;
          failure = null;
        }
      } catch (e) {
        if (alive) failure = errorText(e);
      }
      if (alive) timer = window.setTimeout(load, 30_000);
    }
    void load();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  });

  const sys = $derived(live.system ?? info?.stats ?? null);
  const memUsed = $derived(
    sys?.mem_total_bytes != null && sys.mem_available_bytes != null ? sys.mem_total_bytes - sys.mem_available_bytes : null,
  );
  const measurable = $derived(sys?.cpu_percent != null || sys?.rss_bytes != null);

  function load(v: number | null | undefined): string {
    return v == null ? '-' : v.toFixed(2);
  }
</script>

<PageHeader title="Host" context="The machine and the process gammity runs in." />

<div class="pg" class:stale={live.stale}>
  {#if failure}
    <p class="note bad" role="alert">Could not load system details: {failure}</p>
  {/if}
  {#if sys && !measurable}
    <p class="note">CPU and memory are only measured on Linux. This platform shows no figures for them.</p>
  {/if}

  <section class="host sunk" aria-label="Host">
    <div class="cpu">
      <div>
        <div class="t-meta label">CPU, gammity process</div>
        <div class="fig num">{percent(sys?.cpu_percent)}</div>
        <div class="t-small num label">Whole machine {percent(sys?.host_cpu_percent)}{info ? `, ${info.cpu_cores} cores` : ''}</div>
      </div>
      <Sparkline values={live.cpuHistory} width={190} height={48} max={100} label="CPU use in the last minute" />
    </div>
    <dl>
      <dt>Memory, gammity process</dt>
      <dd class="num">{sys?.rss_bytes != null ? bytes(sys.rss_bytes) : '-'}{sys?.threads != null ? `, ${sys.threads} threads` : ''}</dd>
      <dt>Memory in use</dt>
      <dd class="num">
        {#if memUsed != null && sys?.mem_total_bytes}
          {bytes(memUsed)} of {bytes(sys.mem_total_bytes)}
          <span class="meter" aria-hidden="true"><span style:width="{Math.min(100, (memUsed / sys.mem_total_bytes) * 100)}%"></span></span>
        {:else}-{/if}
      </dd>
      <dt>Load, 1 / 5 / 15 minutes</dt>
      <dd class="num">{load(sys?.load_1)} / {load(sys?.load_5)} / {load(sys?.load_15)}</dd>
      <dt>Operating system</dt>
      <dd>{info ? `${info.os} (${info.arch})` : '-'}</dd>
      <dt>Host name</dt>
      <dd class="mono">{info?.hostname ?? '-'}</dd>
      <dt>ffmpeg</dt>
      <dd>
        {#if info}
          {#if info.ffmpeg}
            <StatusMark status="onair" label="Found" /> <span class="mono muted">{info.ffmpeg_path}</span>
          {:else}
            <StatusMark status="degraded" label="Not found" />
            <span class="muted">Previews need ffmpeg. Install it or set its path in Settings, System, Transcoding hardware.</span>
          {/if}
        {:else}-{/if}
      </dd>
      <dt>gammity version</dt>
      <dd>{info?.version ?? (live.serverVersion || '-')}</dd>
      <dt>Uptime</dt>
      <dd class="num">{sys ? duration(sys.uptime_s) : '-'}{info ? `, since ${dateTime(info.started_at_ms)}` : ''}</dd>
      <dt>Streams</dt>
      <dd class="num">{sys ? `${sys.streams_onair} online, ${sys.streams_error} with errors, ${sys.streams_total} in total` : '-'}</dd>
      <dt>Sessions</dt>
      <dd class="num">{sys ? int(sys.sessions) : '-'}</dd>
    </dl>
  </section>

  <GpuPanel />

  <section class="section" aria-labelledby="net-title">
    <h3 id="net-title" class="t-section">Network</h3>
    <div class="scroll">
      <table class="tbl">
        <thead>
          <tr><th>Interface</th><th class="r">Receiving</th><th class="r">Sending</th><th class="r">Total received</th><th class="r">Total sent</th></tr>
        </thead>
        <tbody>
          {#each sys?.net ?? [] as n (n.name)}
            <tr>
              <td class="mono">{n.name}</td>
              <td class="r num">{byteRate(n.rx_bps)}</td>
              <td class="r num">{byteRate(n.tx_bps)}</td>
              <td class="r num muted">{bytes(n.rx_bytes)}</td>
              <td class="r num muted">{bytes(n.tx_bytes)}</td>
            </tr>
          {:else}
            <tr><td colspan="5" class="empty">No network figures available on this platform.</td></tr>
          {/each}
        </tbody>
      </table>
    </div>
  </section>

  <PinDefaults />
</div>

<style>
  .note {
    margin: 0;
    color: var(--ink-2);
  }
  .note.bad {
    color: var(--alarm);
  }
  .host {
    display: grid;
    grid-template-columns: minmax(220px, 1fr) minmax(0, 2fr);
    gap: var(--s-5);
    padding: var(--s-4) var(--s-5);
  }
  .cpu {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .label {
    color: var(--ink-2);
  }
  .fig {
    font-size: var(--t-figure);
    line-height: 24px;
    font-weight: 600;
  }
  dl {
    display: grid;
    grid-template-columns: 12rem 1fr;
    gap: var(--s-2) var(--s-4);
    margin: 0;
    font-size: var(--t-body);
  }
  dt {
    color: var(--ink-2);
  }
  dd {
    margin: 0;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .meter {
    display: block;
    max-width: 260px;
    height: 6px;
    margin-top: 5px;
    border-radius: 3px;
    background: var(--line);
    overflow: hidden;
  }
  .meter span {
    display: block;
    height: 100%;
    background: var(--navy);
  }
  .muted {
    color: var(--ink-2);
  }
  .scroll {
    overflow-x: auto;
  }
  .empty {
    padding: var(--s-5) var(--s-4) !important;
    text-align: center;
    color: var(--ink-2);
  }
  h3 {
    margin: 0;
  }
  @media (max-width: 900px) {
    .host {
      grid-template-columns: minmax(0, 1fr);
    }
    dl {
      grid-template-columns: 9rem 1fr;
    }
  }
</style>
