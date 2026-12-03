<script lang="ts">
  // "This server", the first section of Settings, System: the machine and the process gammity runs in
  // as plain facts (host name, system, CPU, memory, version, uptime) and the network rates. The live numbers come from the
  // WebSocket (once a second); the static facts from GET /system.
  import type { SystemInfo } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { byteRate, bytes, dateTime, duration, int, ofTotal, percent } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import FormSection from '../lib/form/FormSection.svelte';
  import ResourceCell from '../lib/components/ResourceCell.svelte';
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
  // A cell without a figure is left out, not drawn with a dash: on a platform that measures nothing the note says why.
  const hasCpu = $derived(sys?.host_cpu_percent != null);
  const hasMemory = $derived(memUsed != null && !!sys?.mem_total_bytes);
  const nets = $derived(sys?.net ?? []);
  const version = $derived(info?.version ?? (live.serverVersion || null));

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
      <p class="note">CPU, memory and network figures are only measured on Linux. This platform shows none.</p>
    {/if}

    {#if hasCpu || hasMemory || disk}
    <div class="res" aria-label="Resources">
      {#if hasCpu && sys}
      <ResourceCell
        label={info ? `CPU · ${info.cpu_cores} cores` : 'CPU'}
        value={percent(sys?.host_cpu_percent)}
        fraction={sys?.host_cpu_percent != null ? Math.min(1, sys.host_cpu_percent / 100) : null}
        meterLabel="CPU in use"
        detail={`gammity ${percent(sys.cpu_percent)} · load ${load(sys.load_1)} / ${load(sys.load_5)} / ${load(sys.load_15)}`}
        title={info?.cpu_model ?? undefined}
      >
        {#snippet side()}<Sparkline values={live.cpuHistory} width={64} height={24} max={100} label="CPU use in the last minute" />{/snippet}
      </ResourceCell>
      {/if}
      {#if hasMemory && sys && memUsed != null && sys.mem_total_bytes}
      <ResourceCell
        label="Memory"
        value={percent((memUsed / sys.mem_total_bytes) * 100)}
        fraction={Math.min(1, memUsed / sys.mem_total_bytes)}
        meterLabel="Memory in use"
        detail={`${ofTotal(memUsed, sys.mem_total_bytes)}${sys.rss_bytes != null ? ` · gammity ${bytes(sys.rss_bytes)}` : ''}${sys.threads != null ? `, ${sys.threads} threads` : ''}`}
      />
      {/if}
      {#if disk}
        <ResourceCell
          label="Disk of the data directory"
          value={percent(diskUsed * 100)}
          fraction={diskUsed}
          meterLabel="Disk in use"
          detail={`${ofTotal(disk.total_bytes - disk.free_bytes, disk.total_bytes)} · ${disk.path}`}
          title={disk.path}
        />
      {/if}
    </div>
    {/if}

    <dl class="facts">
      {#if info?.hostname}
        <div>
          <dt>Host name</dt>
          <dd class="mono">{info.hostname}</dd>
        </div>
      {/if}
      {#if info}
        <div>
          <dt>Operating system</dt>
          <dd>{info.os} ({info.arch})</dd>
        </div>
      {/if}
      {#if version}
        <div>
          <dt>gammity version</dt>
          <dd class="num">{version}</dd>
        </div>
      {/if}
      {#if sys}
        <div>
          <dt>Uptime</dt>
          <dd class="num">{duration(sys.uptime_s)}</dd>
          {#if info}<dd class="sub">Since {dateTime(info.started_at_ms)}</dd>{/if}
        </div>
        <div>
          <dt>Streams</dt>
          <dd class="num">{sys.streams_onair} online</dd>
          <dd class="sub num">{sys.streams_error} with errors, {sys.streams_total} in total</dd>
        </div>
        <div>
          <dt>Viewer sessions</dt>
          <dd class="num">{int(sys.sessions)}</dd>
        </div>
      {/if}
    </dl>

    {#if nets.length > 0}
      <div class="net">
        <h4>Network</h4>
        {#each nets as n (n.name)}
          <div class="nrow">
            <span class="mono">{n.name}</span>
            <span class="num">In {byteRate(n.rx_bps)}</span>
            <span class="num">Out {byteRate(n.tx_bps)}</span>
            <span class="num muted">{bytes(n.rx_bytes)} received, {bytes(n.tx_bytes)} sent in total</span>
          </div>
        {/each}
      </div>
    {/if}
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
  dt {
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  dd {
    margin: 0;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  dd.sub {
    display: block;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .res {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(170px, 1fr));
    gap: var(--s-4) var(--s-5);
    padding-bottom: var(--s-3);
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
