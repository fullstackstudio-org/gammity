<script lang="ts">
  // Host and process numbers: CPU, memory, network, versions. The live numbers come from the
  // WebSocket (once a second); the static facts from GET /system.
  import type { SystemInfo } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { byteRate, bytes, dateTime, duration, int, percent } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';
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

<PageHeader title="Host" context="The machine and the process gammity runs in, and the listeners." />

<div class="pg" class:stale={live.stale}>
  {#if failure}
    <div class="panel note bad">Could not load system details: {failure}</div>
  {/if}
  {#if sys && !measurable}
    <div class="panel note">CPU and memory are only measured on Linux. This platform shows no figures for them.</div>
  {/if}

  <div class="tiles">
    <div class="tile wide">
      <div>
        <div class="t-label">CPU, gammity process</div>
        <div class="big num">{percent(sys?.cpu_percent)}</div>
        <div class="t-small num">Whole machine {percent(sys?.host_cpu_percent)}{info ? `, ${info.cpu_cores} cores` : ''}</div>
      </div>
      <Sparkline values={live.cpuHistory} width={190} height={52} max={100} label="CPU use in the last minute" />
    </div>
    <div class="tile">
      <div class="t-label">Memory, gammity process</div>
      <div class="big num">{sys?.rss_bytes != null ? bytes(sys.rss_bytes) : '-'}</div>
      <div class="t-small num">{sys?.threads != null ? `${sys.threads} threads` : ''}</div>
    </div>
    <div class="tile">
      <div class="t-label">Load, 1 / 5 / 15 minutes</div>
      <div class="big num">{load(sys?.load_1)}</div>
      <div class="t-small num">{load(sys?.load_5)} and {load(sys?.load_15)}</div>
    </div>
  </div>

  <div class="two">
    <div class="panel">
      <div class="panel-head">Machine</div>
      <dl>
        <dt>Memory in use</dt>
        <dd class="num">
          {#if memUsed != null && sys?.mem_total_bytes}
            {bytes(memUsed)} of {bytes(sys.mem_total_bytes)}
            <span class="meter" aria-hidden="true"><span style:width="{Math.min(100, (memUsed / sys.mem_total_bytes) * 100)}%"></span></span>
          {:else}-{/if}
        </dd>
        <dt>Operating system</dt>
        <dd>{info ? `${info.os} (${info.arch})` : '-'}</dd>
        <dt>Host name</dt>
        <dd class="mono">{info?.hostname ?? '-'}</dd>
        <dt>ffmpeg</dt>
        <dd>
          {#if info}
            {#if info.ffmpeg}
              <strong class="ok">Found</strong> <span class="mono muted">{info.ffmpeg_path}</span>
            {:else}
              <strong class="warn">Not found</strong>
              <span class="muted">Previews need ffmpeg. Install it or set settings.ffmpeg_path.</span>
            {/if}
          {:else}-{/if}
        </dd>
      </dl>
    </div>

    <div class="panel">
      <div class="panel-head">gammity</div>
      <dl>
        <dt>Version</dt>
        <dd>{info?.version ?? (live.serverVersion || '-')}</dd>
        <dt>Uptime</dt>
        <dd class="num">{sys ? duration(sys.uptime_s) : '-'}</dd>
        <dt>Started at</dt>
        <dd class="num">{info ? dateTime(info.started_at_ms) : '-'}</dd>
        <dt>Streams</dt>
        <dd class="num">{sys ? `${sys.streams_onair} online, ${sys.streams_error} with errors, ${sys.streams_total} in total` : '-'}</dd>
        <dt>Sessions</dt>
        <dd class="num">{sys ? int(sys.sessions) : '-'}</dd>
      </dl>
    </div>
  </div>

  <GpuPanel />

  <div class="panel scroll">
    <div class="panel-head">Network</div>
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
</div>

<style>
  .note {
    padding: 11px 16px;
    font-size: 14px;
    color: var(--muted);
  }
  .note.bad {
    color: var(--alarm);
  }
  .tiles {
    display: grid;
    grid-template-columns: 2fr 1fr 1fr;
    gap: 14px;
  }
  .tile {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 14px 18px;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 8px;
  }
  .tile:not(.wide) {
    flex-direction: column;
    align-items: flex-start;
    justify-content: flex-start;
    gap: 2px;
  }
  .big {
    font-size: 34px;
    font-weight: 600;
    line-height: 1.15;
  }
  .two {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 14px;
  }
  dl {
    display: grid;
    grid-template-columns: 11rem 1fr;
    gap: 9px 16px;
    margin: 0;
    padding: 14px 16px;
    font-size: 14px;
  }
  dt {
    color: var(--muted);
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
    background: var(--surface-2);
    border: 1px solid var(--line);
    overflow: hidden;
  }
  .meter span {
    display: block;
    height: 100%;
    background: var(--accent);
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--caution);
  }
  .muted {
    color: var(--muted);
  }
  .scroll {
    overflow-x: auto;
  }
  .empty {
    padding: 28px 16px !important;
    text-align: center;
    color: var(--muted);
  }
  @media (max-width: 1000px) {
    .tiles {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
    .tile.wide {
      grid-column: 1 / -1;
    }
    .two {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
