<script lang="ts">
  // "This server", the first section of Settings, System: the machine and the process gammity runs in
  // as plain facts (host name, system, CPU, memory, version, uptime) and the network rates. The live numbers come from the
  // WebSocket (once a second); the static facts from GET /system.
  import type { SystemInfo } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { byteRate, bytes, dateTime, duration, int, percent } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import FormSection from '../lib/form/FormSection.svelte';
  import Meter from '../lib/components/Meter.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';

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
  const disk = $derived(info?.data_dir_disk ?? null);
  const diskUsed = $derived(disk && disk.total_bytes > 0 ? Math.min(1, Math.max(0, 1 - disk.free_bytes / disk.total_bytes)) : 0);
  const measurable = $derived(sys?.cpu_percent != null || sys?.rss_bytes != null);

  function load(v: number | null | undefined): string {
    return v == null ? '-' : v.toFixed(2);
  }
</script>

<div class="fs-list host" class:stale={live.stale}>
  <FormSection title="This server" intro="The machine and the process gammity runs in.">
    {#if failure}
      <p class="note bad" role="alert">Could not load system details: {failure}</p>
    {/if}
    {#if sys && !measurable}
      <p class="note">CPU and memory are only measured on Linux. This platform shows no figures for them.</p>
    {/if}

    <dl class="facts">
      <div>
        <dt>Host name</dt>
        <dd class="mono">{info?.hostname ?? '-'}</dd>
      </div>
      <div>
        <dt>Operating system</dt>
        <dd>{info ? `${info.os} (${info.arch})` : '-'}</dd>
      </div>
      <div>
        <dt>gammity version</dt>
        <dd class="num">{info?.version ?? (live.serverVersion || '-')}</dd>
      </div>
      <div>
        <dt>Uptime</dt>
        <dd class="num">{sys ? duration(sys.uptime_s) : '-'}</dd>
        {#if info}<dd class="sub">Since {dateTime(info.started_at_ms)}</dd>{/if}
      </div>
      <div class="wide">
        <dt>CPU{info ? `, ${info.cpu_cores} cores` : ''}</dt>
        {#if info?.cpu_model}<dd class="sub" data-test="cpu-model">{info.cpu_model}</dd>{/if}
        <dd class="cpu">
          <span>
            <span class="num big">{percent(sys?.host_cpu_percent)}</span>
            <span class="sub">whole machine; gammity uses <span class="num">{percent(sys?.cpu_percent)}</span></span>
            <span class="sub num">Load {load(sys?.load_1)} / {load(sys?.load_5)} / {load(sys?.load_15)} (1, 5, 15 minutes)</span>
          </span>
          <Sparkline values={live.cpuHistory} width={170} height={40} max={100} label="CPU use in the last minute" />
        </dd>
      </div>
      <div class="wide">
        <dt>Memory</dt>
        <dd>
          {#if memUsed != null && sys?.mem_total_bytes}
            <span class="num">{bytes(memUsed)} of {bytes(sys.mem_total_bytes)} in use</span>
            <Meter block fraction={Math.min(1, memUsed / sys.mem_total_bytes)} text="" label="Memory in use" />
          {:else}-{/if}
          <span class="sub num">gammity {sys?.rss_bytes != null ? bytes(sys.rss_bytes) : '-'}{sys?.threads != null ? `, ${sys.threads} threads` : ''}</span>
        </dd>
      </div>
      {#if disk}
        <div class="wide">
          <dt>Disk of the data directory</dt>
          <dd>
            <span class="num">{bytes(disk.free_bytes)} free of {bytes(disk.total_bytes)}</span>
            <Meter block fraction={diskUsed} text="" label="Disk in use" />
            <span class="sub mono">{disk.path}</span>
          </dd>
        </div>
      {/if}
      <div>
        <dt>Streams</dt>
        <dd class="num">{sys ? `${sys.streams_onair} online` : '-'}</dd>
        {#if sys}<dd class="sub num">{sys.streams_error} with errors, {sys.streams_total} in total</dd>{/if}
      </div>
      <div>
        <dt>Viewer sessions</dt>
        <dd class="num">{sys ? int(sys.sessions) : '-'}</dd>
      </div>
    </dl>

    <div class="net">
      <h4>Network</h4>
      {#each sys?.net ?? [] as n (n.name)}
        <div class="nrow">
          <span class="mono">{n.name}</span>
          <span class="num">In {byteRate(n.rx_bps)}</span>
          <span class="num">Out {byteRate(n.tx_bps)}</span>
          <span class="num muted">{bytes(n.rx_bytes)} received, {bytes(n.tx_bytes)} sent in total</span>
        </div>
      {:else}
        <p class="muted">No network figures are available on this platform.</p>
      {/each}
    </div>
  </FormSection>
</div>

<style>
  .host {
    padding-bottom: var(--s-2);
    border-bottom: 1px solid var(--line);
  }
  .host.stale {
    opacity: 0.85;
  }
  p {
    margin: 0;
  }
  .note {
    color: var(--ink-2);
  }
  .note.bad {
    color: var(--alarm);
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
    gap: 0 var(--s-5);
    margin: 0;
  }
  .facts > div {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    padding: var(--s-3) 0;
    border-top: 1px solid var(--line);
  }
  .facts > .wide {
    grid-column: 1 / -1;
  }
  dt {
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  dd {
    margin: 0;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  dd .sub,
  dd.sub {
    display: block;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .cpu {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-4);
  }
  .big {
    font-size: var(--t-figure);
    font-weight: 600;
  }
  .net {
    display: flex;
    flex-direction: column;
  }
  h4 {
    margin: 0 0 var(--s-2);
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--ink-2);
  }
  .nrow {
    display: grid;
    grid-template-columns: minmax(6rem, 1fr) 8rem 8rem minmax(0, 2fr);
    gap: var(--s-3);
    padding: var(--s-2) 0;
    border-top: 1px solid var(--line);
    font-size: var(--t-body);
  }
  .muted {
    color: var(--ink-2);
  }
  @media (max-width: 700px) {
    .nrow {
      grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    }
  }
</style>
