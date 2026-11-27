<script lang="ts">
  // Host and process numbers: CPU, memory, network, versions. The live numbers come from the
  // WebSocket (once a second); the static facts from GET /system.
  import type { SystemInfo } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { byteRate, bytes, dateTime, duration, int, percent } from '../lib/format';
  import { live } from '../lib/live.svelte';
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
  const measurable = $derived(sys?.cpu_percent != null || sys?.rss_bytes != null);

  function load(v: number | null | undefined): string {
    return v == null ? '–' : v.toFixed(2).replace('.', ',');
  }
</script>

<section class="flex flex-col gap-4">
  <h1 class="text-lg font-semibold tracking-tight">Systeem</h1>

  {#if failure}
    <div class="rounded-md border border-warn/40 bg-warn/10 px-3 py-2 text-sm text-warn">
      Systeemgegevens konden niet worden opgehaald: {failure}
    </div>
  {/if}
  {#if sys && !measurable}
    <div class="rounded-md border border-border bg-surface px-3 py-2 text-sm text-muted">
      CPU en geheugen worden alleen op Linux gemeten; op dit platform ontbreken die cijfers.
    </div>
  {/if}

  <div class="grid grid-cols-2 gap-3 md:grid-cols-4" class:opacity-60={live.stale}>
    <div class="card col-span-2 flex items-center justify-between gap-3 px-4 py-3">
      <div>
        <div class="text-xs text-muted uppercase">CPU (gammity)</div>
        <div class="num text-2xl font-semibold">{percent(sys?.cpu_percent)}</div>
        <div class="num text-xs text-muted">hele machine: {percent(sys?.host_cpu_percent)}{info ? ` · ${info.cpu_cores} kernen` : ''}</div>
      </div>
      <Sparkline values={live.cpuHistory} width={170} height={48} max={100} label="CPU-gebruik van de laatste minuut" />
    </div>
    <div class="card px-4 py-3">
      <div class="text-xs text-muted uppercase">Geheugen (gammity)</div>
      <div class="num text-2xl font-semibold">{sys?.rss_bytes != null ? bytes(sys.rss_bytes) : '–'}</div>
      <div class="num text-xs text-muted">{sys?.threads != null ? `${sys.threads} threads` : ''}</div>
    </div>
    <div class="card px-4 py-3">
      <div class="text-xs text-muted uppercase">Belasting (1 / 5 / 15 min)</div>
      <div class="num text-2xl font-semibold">{load(sys?.load_1)}</div>
      <div class="num text-xs text-muted">{load(sys?.load_5)} · {load(sys?.load_15)}</div>
    </div>
  </div>

  <div class="grid gap-3 lg:grid-cols-2">
    <div class="card px-4 py-3">
      <div class="mb-2 text-sm font-semibold">Machine</div>
      <dl class="grid grid-cols-[10rem_1fr] gap-x-4 gap-y-1.5 text-[13px]">
        <dt class="text-muted">Geheugen in gebruik</dt>
        <dd class="num">
          {#if memUsed != null && sys?.mem_total_bytes}
            {bytes(memUsed)} van {bytes(sys.mem_total_bytes)}
            <span class="relative mt-1 block h-1.5 max-w-xs overflow-hidden rounded bg-surface-2" aria-hidden="true">
              <span
                class="absolute inset-y-0 left-0 rounded bg-accent"
                style:width="{Math.min(100, (memUsed / sys.mem_total_bytes) * 100)}%"
              ></span>
            </span>
          {:else}–{/if}
        </dd>
        <dt class="text-muted">Besturingssysteem</dt>
        <dd>{info ? `${info.os} (${info.arch})` : '–'}</dd>
        <dt class="text-muted">Hostnaam</dt>
        <dd class="font-mono text-xs">{info?.hostname ?? '–'}</dd>
        <dt class="text-muted">ffmpeg</dt>
        <dd>
          {#if info}
            {#if info.ffmpeg}
              <span class="font-semibold text-ok">aanwezig</span>
              <span class="font-mono text-xs text-muted">{info.ffmpeg_path}</span>
            {:else}
              <span class="text-warn">niet gevonden</span>
              <span class="text-muted">(nodig voor previews, fase 3)</span>
            {/if}
          {:else}–{/if}
        </dd>
      </dl>
    </div>

    <div class="card px-4 py-3">
      <div class="mb-2 text-sm font-semibold">gammity</div>
      <dl class="grid grid-cols-[10rem_1fr] gap-x-4 gap-y-1.5 text-[13px]">
        <dt class="text-muted">Versie</dt>
        <dd>{info?.version ?? live.serverVersion ?? '–'}</dd>
        <dt class="text-muted">Looptijd</dt>
        <dd class="num">{sys ? duration(sys.uptime_s) : '–'}</dd>
        <dt class="text-muted">Gestart op</dt>
        <dd class="num">{info ? dateTime(info.started_at_ms) : '–'}</dd>
        <dt class="text-muted">Streams</dt>
        <dd class="num">
          {sys ? `${sys.streams_onair} on air, ${sys.streams_error} fout, ${sys.streams_total} in totaal` : '–'}
        </dd>
        <dt class="text-muted">Sessies</dt>
        <dd class="num">{sys ? int(sys.sessions) : '–'}</dd>
      </dl>
    </div>
  </div>

  <div class="card overflow-x-auto" class:opacity-60={live.stale}>
    <div class="border-b border-border px-4 py-2 text-sm font-semibold">Netwerk</div>
    <table class="tbl">
      <thead>
        <tr><th>Interface</th><th class="r">Ontvangen</th><th class="r">Verzonden</th><th class="r">Totaal ontvangen</th><th class="r">Totaal verzonden</th></tr>
      </thead>
      <tbody>
        {#each sys?.net ?? [] as n (n.name)}
          <tr>
            <td class="font-mono text-xs">{n.name}</td>
            <td class="r num">{byteRate(n.rx_bps)}</td>
            <td class="r num">{byteRate(n.tx_bps)}</td>
            <td class="r num text-muted">{bytes(n.rx_bytes)}</td>
            <td class="r num text-muted">{bytes(n.tx_bytes)}</td>
          </tr>
        {:else}
          <tr><td colspan="5" class="px-4 py-6 text-center text-muted">Geen netwerkgegevens beschikbaar.</td></tr>
        {/each}
      </tbody>
    </table>
  </div>
</section>
