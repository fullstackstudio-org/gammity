<script lang="ts">
  // The status strip at the top of every page: streams on air, sessions, load, memory, uptime and
  // the state of the connection to the server.
  import { live } from '../live.svelte';
  import { bytes, clock, duration, int, percent } from '../format';

  const sys = $derived(live.system);
  const link = $derived(
    live.conn === 'open' && !live.stale
      ? { text: 'Live', color: 'var(--ok)' }
      : live.conn === 'connecting'
        ? { text: 'Verbinden', color: 'var(--info)' }
        : { text: 'Niet actueel', color: 'var(--bad)' },
  );
  const cpu = $derived(sys?.cpu_percent ?? null);
</script>

<header
  class="flex flex-wrap items-center gap-x-5 gap-y-1 border-b border-border bg-surface px-4 py-2 text-[13px]"
  aria-label="Systeemstatus"
>
  <div class="flex items-center gap-2" title="Streams die uitzenden / alle streams">
    <span class="text-xs text-muted uppercase">Streams</span>
    {#if sys}
      <span class="num font-semibold">
        <span style:color={sys.streams_onair > 0 ? 'var(--ok)' : 'var(--muted)'}>{sys.streams_onair}</span>
        <span class="text-muted">/ {sys.streams_total}</span>
      </span>
      {#if sys.streams_error > 0}
        <span class="num rounded bg-bad/15 px-1.5 py-0.5 text-xs font-semibold text-bad">{sys.streams_error} fout</span>
      {/if}
    {:else}
      <span class="text-muted">–</span>
    {/if}
  </div>

  <div class="flex items-center gap-2">
    <span class="text-xs text-muted uppercase">Sessies</span>
    <span class="num font-semibold">{sys ? int(sys.sessions) : '–'}</span>
  </div>

  <div class="flex items-center gap-2" title="Processorgebruik van gammity, als deel van de hele machine">
    <span class="text-xs text-muted uppercase">CPU</span>
    <span class="num w-10 font-semibold">{percent(cpu)}</span>
    <span class="relative hidden h-1.5 w-16 overflow-hidden rounded bg-surface-2 sm:block" aria-hidden="true">
      <span
        class="absolute inset-y-0 left-0 rounded"
        style:width="{Math.min(cpu ?? 0, 100)}%"
        style:background={(cpu ?? 0) > 80 ? 'var(--bad)' : (cpu ?? 0) > 50 ? 'var(--warn)' : 'var(--accent)'}
      ></span>
    </span>
  </div>

  <div class="flex items-center gap-2" title="Resident geheugen van gammity">
    <span class="text-xs text-muted uppercase">Geheugen</span>
    <span class="num font-semibold">{sys?.rss_bytes != null ? bytes(sys.rss_bytes) : '–'}</span>
  </div>

  <div class="flex items-center gap-2">
    <span class="text-xs text-muted uppercase">Looptijd</span>
    <span class="num font-semibold">{sys ? duration(sys.uptime_s) : '–'}</span>
  </div>

  <div class="ml-auto flex items-center gap-3 text-xs text-muted">
    {#if live.serverVersion}<span>v{live.serverVersion}</span>{/if}
    {#if live.lastMessageAt > 0}
      <span class="num hidden md:inline" title="Laatste bericht van de server">{clock(live.lastMessageAt)}</span>
    {/if}
    <span class="inline-flex items-center gap-1.5 font-semibold" style:color={link.color} role="status">
      <span
        class="size-2 rounded-full"
        style:background={link.color}
        aria-hidden="true"
      ></span>
      {link.text}
    </span>
  </div>
</header>
