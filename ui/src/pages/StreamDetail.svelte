<script lang="ts">
  // One stream in detail: inputs, outputs, sessions, the per-PID table and the PAT/PMT tree.
  // The headline numbers come from the live WebSocket; the detail is polled once a second.
  import type { AnalyzerInfo, OutputInfo, PidKind, PsiTree, StreamStatus } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { bitrate, byteRate, bytes, dateTime, duration, hex, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';
  import StatusBadge from '../lib/components/StatusBadge.svelte';

  let { id }: { id: string } = $props();

  let detail = $state<StreamStatus | null>(null);
  let failure = $state<string | null>(null);
  let missing = $state(false);
  let restarting = $state(false);
  /** Which analyzer is shown: "out" or an input id. */
  let tab = $state('out');
  /** Output bit rates derived from the byte counters of two polls. */
  let outputRates = $state<Record<string, number>>({});

  const row = $derived(live.rows[id] ?? detail?.summary ?? null);

  $effect(() => {
    const streamId = id;
    let alive = true;
    let timer: number | undefined;
    let previous: { at: number; bytes: Record<string, number> } | null = null;

    async function poll() {
      try {
        const next = await api.get<StreamStatus>(`/streams/${encodeURIComponent(streamId)}/status`);
        if (!alive) return;
        const at = Date.now();
        const counters: Record<string, number> = {};
        const rates: Record<string, number> = {};
        for (const o of next.outputs) {
          counters[o.id] = o.bytes;
          const before = previous?.bytes[o.id];
          if (previous && before !== undefined && at > previous.at && o.bytes >= before) {
            rates[o.id] = ((o.bytes - before) * 8 * 1000) / (at - previous.at);
          }
        }
        previous = { at, bytes: counters };
        outputRates = rates;
        detail = next;
        failure = null;
        missing = false;
      } catch (e) {
        if (!alive) return;
        if (e instanceof ApiFailure && e.status === 404) missing = true;
        else failure = errorText(e);
      }
      if (alive) timer = window.setTimeout(poll, 1000);
    }
    void poll();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  });

  async function restart() {
    restarting = true;
    try {
      await api.post(`/streams/${encodeURIComponent(id)}/restart`);
      toasts.show('ok', `Stream ${id} wordt herstart.`);
    } catch (e) {
      toasts.show('bad', `Herstarten mislukt: ${errorText(e)}`);
    } finally {
      restarting = false;
    }
  }

  const analyzer = $derived.by((): AnalyzerInfo | null => {
    if (!detail) return null;
    if (tab === 'out') return detail.output_analyzer;
    return detail.inputs.find((i) => i.id === tab)?.analyzer ?? detail.output_analyzer;
  });
  const pidTotal = $derived(analyzer ? Math.max(analyzer.bitrate_bps, 1) : 1);

  const kindColor: Record<PidKind, string> = {
    video: 'var(--info)',
    audio: 'var(--ok)',
    subtitle: 'var(--warn)',
    teletext: 'var(--warn)',
    data: 'var(--muted)',
    psi: 'var(--accent)',
    null: 'var(--border)',
    unknown: 'var(--muted)',
  };

  const outputColor: Record<OutputInfo['state'], string> = {
    running: 'var(--ok)',
    failed: 'var(--bad)',
    starting: 'var(--info)',
    idle: 'var(--muted)',
    stopped: 'var(--muted)',
    disabled: 'var(--muted)',
  };
  const outputText: Record<OutputInfo['state'], string> = {
    running: 'Actief',
    failed: 'Fout',
    starting: 'Starten',
    idle: 'Wacht',
    stopped: 'Gestopt',
    disabled: 'Uitgeschakeld',
  };
</script>

{#snippet psiTree(psi: PsiTree)}
  <ul class="font-mono text-xs leading-6">
    <li>
      <span class="font-semibold">PAT</span>
      <span class="text-muted">transport stream {psi.transport_stream_id} · versie {psi.version}</span>
      {#if psi.network_pid != null}<span class="text-muted"> · NIT-PID {hex(psi.network_pid)}</span>{/if}
      <ul class="ml-4 border-l border-border pl-3">
        {#each psi.programs as p (p.program_number)}
          <li>
            <span class="font-semibold">Programma {p.program_number}</span>
            <span class="text-muted">
              ({hex(p.program_number)}) → PMT {hex(p.pmt_pid)}
              {#if p.pmt_seen}· versie {p.version} · PCR {hex(p.pcr_pid ?? 0)}{:else}· PMT nog niet ontvangen{/if}
            </span>
            <ul class="ml-4 border-l border-border pl-3">
              {#each p.streams as es (es.pid)}
                <li>
                  <span class="mr-1 inline-block size-2 rounded-full" style:background={kindColor[es.kind]}></span>
                  {hex(es.pid)}
                  <span class="font-sans">{es.codec}</span>
                  <span class="text-muted">
                    type 0x{es.stream_type.toString(16).toUpperCase().padStart(2, '0')}{es.language ? ` · ${es.language}` : ''}
                  </span>
                </li>
              {/each}
            </ul>
          </li>
        {:else}
          <li class="text-muted">geen programma's in de PAT</li>
        {/each}
      </ul>
    </li>
  </ul>
{/snippet}

<section class="flex flex-col gap-4">
  <div>
    <a href="#/streams" class="text-[13px] text-muted hover:text-fg hover:underline">← Alle streams</a>
  </div>

  {#if missing}
    <div class="card px-4 py-10 text-center">
      <p class="font-medium">De stream <span class="font-mono">{id}</span> bestaat niet (meer).</p>
      <p class="mt-1 text-muted">Hij is misschien uit de configuratie verwijderd.</p>
    </div>
  {:else if !row && !detail}
    <div class="card px-4 py-10 text-center text-muted">{failure ?? 'Laden…'}</div>
  {:else if row}
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div class="min-w-0">
        <div class="flex flex-wrap items-center gap-3">
          <h1 class="truncate text-lg font-semibold tracking-tight">{row.name}</h1>
          <StatusBadge status={row.status} />
        </div>
        <div class="mt-0.5 flex flex-wrap items-center gap-2 text-xs text-muted">
          <span class="font-mono">{row.id}</span>
          {#each row.tags as tag (tag)}<span class="rounded bg-surface-2 px-1.5">{tag}</span>{/each}
          {#if row.description}<span>{row.description}</span>{/if}
        </div>
        {#if row.issue}<p class="mt-1 text-sm text-bad">{row.issue}</p>{/if}
      </div>
      <ConfirmButton
        label="Herstart stream"
        confirmText="Stream herstarten?"
        busy={restarting}
        disabled={!row.enabled}
        onconfirm={restart}
      />
    </div>

    {#if failure}
      <div class="rounded-md border border-warn/40 bg-warn/10 px-3 py-2 text-sm text-warn">
        Details konden niet worden opgehaald: {failure}
      </div>
    {/if}

    <div class="grid grid-cols-2 gap-3 md:grid-cols-4 xl:grid-cols-6" class:opacity-60={live.stale}>
      <div class="card col-span-2 flex items-center justify-between gap-3 px-4 py-3">
        <div>
          <div class="text-xs text-muted uppercase">Bitrate uit</div>
          <div class="num text-2xl font-semibold">{row.status === 'off' ? '–' : bitrate(row.bitrate_bps)}</div>
          <div class="num text-xs text-muted">in: {bitrate(row.input_bitrate_bps)}</div>
        </div>
        <Sparkline values={live.spark[id] ?? []} width={170} height={48} color="var(--accent)" />
      </div>
      <div class="card px-4 py-3">
        <div class="text-xs text-muted uppercase">CC-fouten</div>
        <div class="num text-2xl font-semibold" class:text-bad={row.cc_errors_1m > 0}>{int(row.cc_errors_1m)}</div>
        <div class="num text-xs text-muted">laatste minuut · {int(row.cc_errors)} totaal</div>
      </div>
      <div class="card px-4 py-3">
        <div class="text-xs text-muted uppercase">Sessies</div>
        <div class="num text-2xl font-semibold">{int(row.sessions)}</div>
        <div class="num text-xs text-muted">{row.outputs_running}/{row.outputs_total} uitgangen actief</div>
      </div>
      <div class="card px-4 py-3">
        <div class="text-xs text-muted uppercase">Actieve input</div>
        <div class="truncate text-lg font-semibold">{row.active_input?.id ?? '–'}</div>
        <div class="text-xs text-muted">{row.active_input?.kind ?? 'geen'} · {row.inputs_up}/{row.inputs_total} met signaal</div>
      </div>
      <div class="card px-4 py-3">
        <div class="text-xs text-muted uppercase">Herstarts</div>
        <div class="num text-2xl font-semibold" class:text-warn={row.restarts > 0}>{int(row.restarts)}</div>
        <div class="text-xs text-muted">{row.scrambled ? 'scrambled' : 'niet scrambled'}</div>
      </div>
    </div>

    {#if detail}
      {#if detail.warnings.length > 0}
        <div class="rounded-md border border-warn/40 bg-warn/10 px-3 py-2 text-sm">
          <strong class="text-warn">Let op:</strong>
          <ul class="mt-1 list-disc pl-5">
            {#each detail.warnings as w (w)}<li class="break-words">{w}</li>{/each}
          </ul>
        </div>
      {/if}

      <div class="card overflow-x-auto" class:opacity-60={live.stale}>
        <div class="border-b border-border px-4 py-2 text-sm font-semibold">Inputs</div>
        <table class="tbl">
          <thead>
            <tr>
              <th>Input</th><th>Type</th><th>Adres</th><th>Signaal</th><th class="r">Bitrate</th>
              <th class="r">CC-fouten</th><th class="r">Pakketten</th>
            </tr>
          </thead>
          <tbody>
            {#each detail.inputs as input (input.id)}
              <tr class:opacity-50={!input.enabled}>
                <td>
                  <span class="font-mono">{input.id}</span>
                  {#if input.active}
                    <span class="ml-1 rounded bg-accent/15 px-1.5 py-0.5 text-xs font-semibold text-accent">actief</span>
                  {/if}
                </td>
                <td class="font-mono text-xs uppercase">{input.kind}</td>
                <td class="max-w-[16rem] truncate font-mono text-xs" title={input.target ?? ''}>{input.target ?? '–'}</td>
                <td>
                  {#if !input.enabled}
                    <span class="text-muted">uitgeschakeld</span>
                  {:else if input.error}
                    <span class="text-bad" title={input.error}>fout: {input.error}</span>
                  {:else if input.signal}
                    <span class="font-semibold text-ok">signaal</span>
                  {:else}
                    <span class="text-bad">geen signaal</span>
                  {/if}
                </td>
                <td class="r num">{input.analyzer ? bitrate(input.analyzer.bitrate_bps) : '–'}</td>
                <td class="r num" class:text-bad={(input.analyzer?.cc_errors ?? 0) > 0}>{int(input.analyzer?.cc_errors ?? 0)}</td>
                <td class="r num text-muted">{int(input.analyzer?.packets ?? 0)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>

      <div class="card overflow-x-auto" class:opacity-60={live.stale}>
        <div class="border-b border-border px-4 py-2 text-sm font-semibold">Uitgangen</div>
        <table class="tbl">
          <thead>
            <tr>
              <th>Uitgang</th><th>Type</th><th>Adres</th><th>Status</th><th class="r">Bitrate</th>
              <th class="r">Verzonden</th><th class="r">Gemist</th><th class="r">Sessies</th>
            </tr>
          </thead>
          <tbody>
            {#each detail.outputs as o (o.id)}
              <tr class:opacity-50={o.state === 'disabled'}>
                <td class="font-mono">{o.id}</td>
                <td class="font-mono text-xs uppercase">{o.kind}</td>
                <td class="font-mono text-xs">{o.target ?? '–'}</td>
                <td>
                  <span class="font-semibold" style:color={outputColor[o.state]}>{outputText[o.state]}</span>
                  {#if o.reason}<div class="max-w-[22rem] truncate text-xs text-bad" title={o.reason}>{o.reason}</div>{/if}
                </td>
                <td class="r num">{o.state === 'running' && outputRates[o.id] !== undefined ? bitrate(outputRates[o.id]) : '–'}</td>
                <td class="r num text-muted">{bytes(o.bytes)}</td>
                <td class="r num" class:text-bad={o.dropped_chunks > 0}>{int(o.dropped_chunks)}</td>
                <td class="r num">{int(o.sessions)}</td>
              </tr>
            {:else}
              <tr><td colspan="8" class="px-4 py-6 text-center text-muted">Deze stream heeft geen uitgangen.</td></tr>
            {/each}
          </tbody>
        </table>
      </div>

      {#if detail.sessions.length > 0}
        <div class="card overflow-x-auto">
          <div class="border-b border-border px-4 py-2 text-sm font-semibold">Sessies</div>
          <table class="tbl">
            <thead>
              <tr><th>Client</th><th>Uitgang</th><th>Programma</th><th class="r">Duur</th><th class="r">Verzonden</th><th class="r">Gemist</th></tr>
            </thead>
            <tbody>
              {#each detail.sessions as s (s.id)}
                <tr>
                  <td class="font-mono text-xs">{s.remote ?? '–'}</td>
                  <td class="font-mono text-xs">{s.output}</td>
                  <td class="max-w-[20rem] truncate text-xs text-muted" title={s.user_agent ?? ''}>{s.user_agent ?? '–'}</td>
                  <td class="r num">{duration(s.age_s)}</td>
                  <td class="r num">{bytes(s.bytes_sent)}</td>
                  <td class="r num" class:text-bad={s.dropped_chunks > 0}>{int(s.dropped_chunks)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}

      <div class="card" class:opacity-60={live.stale}>
        <div class="flex flex-wrap items-center gap-2 border-b border-border px-4 py-2">
          <span class="mr-2 text-sm font-semibold">Analyse</span>
          <div role="tablist" class="flex flex-wrap gap-1">
            <button
              type="button"
              role="tab"
              aria-selected={tab === 'out'}
              class="btn"
              class:primary={tab === 'out'}
              onclick={() => (tab = 'out')}>Uitgaande stream</button
            >
            {#each detail.inputs.filter((i) => i.analyzer) as input (input.id)}
              <button
                type="button"
                role="tab"
                aria-selected={tab === input.id}
                class="btn"
                class:primary={tab === input.id}
                onclick={() => (tab = input.id)}>Input {input.id}</button
              >
            {/each}
          </div>
        </div>

        {#if analyzer}
          <div class="num flex flex-wrap gap-x-6 gap-y-1 border-b border-border px-4 py-2 text-[13px] text-muted">
            <span>Bitrate <strong class="text-fg">{bitrate(analyzer.bitrate_bps)}</strong></span>
            <span>Pakketten <strong class="text-fg">{int(analyzer.packets)}</strong></span>
            <span>CC-fouten <strong class:text-bad={analyzer.cc_errors > 0} class="text-fg">{int(analyzer.cc_errors)}</strong></span>
            <span>Sync-fouten <strong class:text-bad={analyzer.sync_errors > 0} class="text-fg">{int(analyzer.sync_errors)}</strong></span>
            <span>TEI <strong class:text-bad={analyzer.tei_errors > 0} class="text-fg">{int(analyzer.tei_errors)}</strong></span>
            <span>
              {#if analyzer.onair}<strong class="text-ok">on air</strong>{:else}<strong class="text-bad">niet on air</strong>{/if}
              {#if analyzer.scrambled}<strong class="ml-2 text-warn">scrambled</strong>{/if}
            </span>
          </div>

          <div class="grid gap-0 xl:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
            <div class="overflow-x-auto xl:border-r xl:border-border">
              <table class="tbl">
                <thead>
                  <tr><th>PID</th><th>Inhoud</th><th class="r">Bitrate</th><th class="w-32"></th><th class="r">CC-fouten</th><th>Scr.</th></tr>
                </thead>
                <tbody>
                  {#each analyzer.pids as p (p.pid)}
                    <tr>
                      <td class="font-mono text-xs whitespace-nowrap">{hex(p.pid)} <span class="text-muted">({p.pid})</span></td>
                      <td>
                        <span class="mr-1.5 inline-block size-2 rounded-full" style:background={kindColor[p.kind]} aria-hidden="true"></span>{p.label}
                      </td>
                      <td class="r num">{p.pid === 0x1fff ? '' : bitrate(p.bitrate_bps)}</td>
                      <td>
                        <span class="block h-1.5 overflow-hidden rounded bg-surface-2" aria-hidden="true">
                          <span
                            class="block h-full rounded"
                            style:width="{Math.min(100, (p.bitrate_bps / pidTotal) * 100)}%"
                            style:background={kindColor[p.kind]}
                          ></span>
                        </span>
                      </td>
                      <td class="r num" class:text-bad={p.cc_errors > 0} class:font-bold={p.cc_errors > 0} class:text-muted={p.cc_errors === 0}>{int(p.cc_errors)}</td>
                      <td>{#if p.scrambled}<span class="text-xs font-semibold text-warn">ja</span>{:else}<span class="text-muted">–</span>{/if}</td>
                    </tr>
                  {:else}
                    <tr><td colspan="6" class="px-4 py-6 text-center text-muted">Nog geen pakketten ontvangen.</td></tr>
                  {/each}
                </tbody>
              </table>
            </div>
            <div class="overflow-x-auto px-4 py-3">
              <div class="mb-2 text-xs font-semibold text-muted uppercase">PSI-structuur</div>
              {#if analyzer.psi}
                {@render psiTree(analyzer.psi)}
              {:else}
                <p class="text-muted">Nog geen PAT ontvangen.</p>
              {/if}
            </div>
          </div>
        {/if}
      </div>

      <p class="text-xs text-muted">
        Streamteller: {int(detail.counters.input_packets)} pakketten in · {int(detail.counters.output_packets)} uit ·
        {int(detail.counters.input_lagged_chunks)} chunks gemist · {int(detail.counters.starts)} starts · {int(detail.counters.panics)} panics
        {#if detail.sessions.length > 0}· oudste sessie {dateTime(Math.min(...detail.sessions.map((s) => s.started_at_ms)))}{/if}
      </p>
    {:else if !failure}
      <div class="card px-4 py-8 text-center text-muted">Details laden…</div>
    {/if}
  {/if}
</section>
