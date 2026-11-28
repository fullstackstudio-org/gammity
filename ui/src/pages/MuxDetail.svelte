<script lang="ts">
  // One multiplex in detail. The first load comes from `GET /multiplexes/{id}/status`; after that
  // everything is live: the topic `multiplex:<id>` brings the numbers every second and the PSI/SI
  // tree of the outgoing stream when it changes.
  import type { MuxServiceState, MuxStatus } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, bytes, capital, clock, hex, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { deleteMux, muxSwitchReason, restartMux, setMuxEnabled } from '../lib/muxactions';
  import { muxEditHref, newMuxHref, streamHref } from '../lib/router.svelte';
  import { kindLabel } from '../lib/streamcfg';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import MuxFill from '../lib/components/MuxFill.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import ScramblePanel from '../lib/components/ScramblePanel.svelte';
  import PsiTreeView from '../lib/components/PsiTreeView.svelte';
  import SessionsTable from '../lib/components/SessionsTable.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import Switch from '../lib/components/Switch.svelte';

  let { id }: { id: string } = $props();

  /** The first load over REST; replaced by the live detail as soon as it arrives. */
  let loaded = $state<MuxStatus | null>(null);
  const detail = $derived(live.muxDetails[id] ?? loaded);
  let failure = $state<string | null>(null);
  let missing = $state(false);
  let restarting = $state(false);
  let removing = $state(false);
  /** Output bit rates derived from the byte counters of two consecutive details. */
  let outputRates = $state<Record<string, number>>({});

  const row = $derived(live.muxRows[id] ?? detail?.summary ?? null);
  const tree = $derived(live.muxPsi[id]);

  $effect(() => {
    const muxId = id;
    let alive = true;
    loaded = null;
    failure = null;
    missing = false;
    live.watchMux(muxId);
    api
      .get<MuxStatus>(`/multiplexes/${encodeURIComponent(muxId)}/status`)
      .then((status) => {
        if (!alive) return;
        loaded = status;
        live.seedMuxDetail(muxId, status);
      })
      .catch((e: unknown) => {
        if (!alive) return;
        if (e instanceof ApiFailure && e.status === 404) missing = true;
        else failure = errorText(e);
      });
    return () => {
      alive = false;
      live.unwatchMux(muxId);
    };
  });

  // Output bit rates from the byte counters of two consecutive details.
  let previous: { at: number; bytes: Record<string, number> } | null = null;
  $effect(() => {
    const d = live.muxDetails[id];
    if (!d) return;
    const at = Date.now();
    const counters: Record<string, number> = {};
    const rates: Record<string, number> = {};
    for (const o of d.outputs) {
      counters[o.id] = o.bytes;
      const before = previous?.bytes[o.id];
      if (previous && before !== undefined && at > previous.at && o.bytes >= before) {
        rates[o.id] = ((o.bytes - before) * 8 * 1000) / (at - previous.at);
      }
    }
    previous = { at, bytes: counters };
    outputRates = rates;
  });

  const stateText: Record<MuxServiceState, string> = {
    running: 'On air',
    waiting: 'Waiting for its stream',
    pid_conflict: 'PID conflict',
    overflow: 'Dropping packets',
  };

  const outputText = {
    running: 'Online',
    failed: 'Error',
    starting: 'Waiting',
    idle: 'Idle, no viewers',
    stopped: 'Stopped',
    unavailable: 'Not available',
    unsupported_codec: 'Unsupported codec',
    disabled: 'Off',
  } as const;

  /** `0x0100-0x010F`, or a dash while the service has no block. */
  function pidRange(base: number | null | undefined, end: number | null | undefined): string {
    if (base == null || end == null) return '-';
    return `${hex(base)}-${hex(end)}`;
  }

  const payloadTotal = $derived(Math.max(detail?.services.reduce((n, s) => n + s.bitrate_bps, 0) ?? 0, 1));
  const cfg = $derived(live.muxConfig[id]);
  const lcnMode = $derived(cfg?.nit?.lcn ?? 'eacem');

  async function restart() {
    restarting = true;
    await restartMux(id);
    restarting = false;
  }

  async function remove() {
    if (!row) return;
    removing = true;
    const done = await deleteMux(id, row.name);
    removing = false;
    if (done) window.location.hash = '#/multiplexes';
  }

  const configText = $derived(cfg ? JSON.stringify(cfg, null, 2) : '');
  let showConfig = $state(false);
</script>

{#snippet crumb()}
  <a href="#/multiplexes" class="back"><Icon name="back" size={14} /> All multiplexes</a>
{/snippet}

{#snippet lead()}
  {#if row}
    <h1 class="title display">{row.name}</h1>
    <div class="idline">
      <span class="mono">{row.id}</span>
      {#each row.tags as t (t)}<span class="tag">{t}</span>{/each}
      {#if row.description}<span class="t-small">{row.description}</span>{/if}
    </div>
    {#if auth.canOperate}
      <div class="edits" role="group" aria-label="Edit this multiplex">
        <span class="onoff">
          <Switch
            checked={row.enabled}
            label="Turn this multiplex {row.enabled ? 'off' : 'on'}"
            disabledReason={muxSwitchReason()}
            onchange={(next) => void setMuxEnabled(id, row.name, next)}
          />
          <span class="t-label">{row.enabled ? 'On' : 'Off'}</span>
        </span>
        {#if !auth.canAdmin}
          <!-- Operators can only turn multiplexes on and off, and restart them. -->
        {:else if live.canEditConfig}
          <a class="btn" href={muxEditHref(id)}><Icon name="edit" size={15} /> Edit</a>
          <a class="btn" href={newMuxHref(id)}><Icon name="copy" size={15} /> Duplicate</a>
          <ConfirmButton
            label="Delete"
            confirmText="Delete this multiplex from the config?"
            danger
            busy={removing}
            onconfirm={remove}
          >
            {#snippet icon()}<Icon name="trash" size={15} />{/snippet}
          </ConfirmButton>
        {:else}
          <span class="t-small" role="note">The configuration is read-only on this server, so this multiplex cannot be edited here.</span>
        {/if}
      </div>
    {/if}
  {:else}
    <h1 class="title display">{id}</h1>
  {/if}
{/snippet}

<PageHeader {crumb} lead={missing ? undefined : lead} title={missing ? id : undefined} />

<div class="pg" class:stale={live.stale}>
  {#if missing}
    <div class="panel gone">
      <strong>The multiplex <span class="mono">{id}</span> does not exist.</strong>
      <span class="muted">It may have been removed from the config. Go back to the list to pick another one.</span>
    </div>
  {:else if !row && !detail}
    <div class="panel gone muted">{failure ?? 'Loading multiplex.'}</div>
  {:else if row}
    {#if failure}
      <div class="panel warnbox">Could not load the details: {failure}. Check that gammity is still running.</div>
    {/if}
    {#if detail && detail.warnings.length > 0}
      <div class="panel warnbox">
        <strong>Check the config:</strong>
        <ul>
          {#each detail.warnings as w (w)}<li>{w}</li>{/each}
        </ul>
      </div>
    {/if}

    <div class="panel health">
      <div class="h-top">
        <div class="h-status">
          <span class="st"><StatusMark status={row.status} size={13} /></span>
          <span class="t-small num">TSID {row.tsid}, ONID {row.onid}{row.network_id != null ? `, network ${row.network_id}` : ''}{row.network_name ? ` (${row.network_name})` : ''}</span>
        </div>
        {#if auth.canOperate}
          <ConfirmButton
            label="Restart multiplexer"
            confirmText="Restart the multiplexer?"
            busy={restarting}
            disabled={!row.enabled}
            title={row.enabled ? 'Restart the mux task; outputs, viewers and continuity counters stay' : 'The multiplex is off'}
            onconfirm={restart}
          >
            {#snippet icon()}<Icon name="restart" size={15} />{/snippet}
          </ConfirmButton>
        {/if}
      </div>
      {#if row.issue}<p class="issue">{capital(row.issue)}</p>{/if}

      <div class="h-rate">
        <div class="t-label">Bit rate, constant</div>
        <div class="big num">
          {row.status === 'off' ? '-' : bitrate(row.bitrate_bps)}
          <span class="of">of {bitrate(row.target_bitrate_bps)}</span>
        </div>
        <MuxFill
          payload={row.payload_bps}
          si={row.si_bps}
          eit={row.eit_bps}
          nulls={row.null_bps}
          target={row.target_bitrate_bps}
          legend
          height={14}
        />
      </div>

      <dl class="facts">
        <div>
          <dt>Services</dt>
          <dd class="num">{int(row.services_running)} of {int(row.services_total)} <span class="t-small">on air{row.services_waiting > 0 ? `, ${row.services_waiting} waiting` : ''}{row.services_problem > 0 ? `, ${row.services_problem} with a problem` : ''}</span></dd>
        </div>
        <div>
          <dt>CC errors</dt>
          <dd class="num" class:bad={row.cc_errors > 0}>{int(row.cc_errors)} <span class="t-small">in the outgoing stream</span></dd>
        </div>
        <div>
          <dt>Viewers</dt>
          <dd class="num">{int(row.sessions)} <span class="t-small">{row.outputs_running} of {row.outputs_total} outputs running</span></dd>
        </div>
        <div>
          <dt>Multiplexer</dt>
          <dd class="num" class:warn={(detail?.counters.restarts ?? 0) > 0}>
            {detail ? int(detail.counters.restarts) : '-'} <span class="t-small">restarts, {detail ? int(detail.counters.slot_skips) : '-'} skipped slots</span>
          </dd>
        </div>
      </dl>
    </div>

    <div class="panel scroll">
      <div class="panel-head">
        <span>Services</span>
        <span class="t-small sub">Channel numbers follow the {lcnMode === 'none' ? 'NIT (none sent)' : lcnMode.replace('_', ' ').toUpperCase()} rules.</span>
      </div>
      <table class="tbl">
        <thead>
          <tr>
            <th class="r">LCN</th>
            <th>Service</th>
            <th class="r">Service ID</th>
            <th>Source stream</th>
            <th>State</th>
            <th>PIDs</th>
            <th class="r">Bit rate</th>
            <th class="r" title="Time the last PCR packet waited in the multiplexer">Queue</th>
            <th class="r" title="Packets that missed their due time">Late</th>
            <th class="r" title="Packets dropped: too late or the queue was full">Dropped</th>
            <th class="r" title="Times the clock of the service was re-anchored">Resyncs</th>
            <th class="r" title="Packets lost on the stream bus">Lagged</th>
          </tr>
        </thead>
        <tbody>
          {#each detail?.services ?? [] as s (s.service_id)}
            <tr class:dim={row.status === 'off'}>
              <td class="r num">{s.lcn ?? '-'}{#if s.lcn != null && !s.visible}<span class="t-small" title="Not shown in the channel list"> hidden</span>{/if}</td>
              <td>
                <strong>{s.name}</strong>
                {#if s.scramble}
                  <span class="scrambled" title="This service is scrambled with Simulcrypt"><Icon name="lock" size={12} /> Scrambled</span>
                {/if}
                {#if s.eit !== 'auto'}<span class="t-small"> EIT {s.eit}</span>{/if}
              </td>
              <td class="r num">{s.service_id}</td>
              <td>
                <a href={streamHref(s.stream)}>{s.stream_name}</a>
                {#if s.stream_name !== s.stream}<span class="mono t-small"> {s.stream}</span>{/if}
                {#if s.pnr != null}<span class="t-small num"> program {s.pnr}</span>{/if}
                {#if s.stream_status === undefined || s.stream_status === null}
                  <div class="bad t-small">This stream is not in the config.</div>
                {:else if s.stream_status !== 'onair'}
                  <div class="t-small"><StatusMark status={s.stream_status} size={8} /></div>
                {/if}
              </td>
              <td>
                <span class:ok={s.state === 'running'} class:bad={s.state === 'pid_conflict' || s.state === 'overflow'} class:muted={s.state === 'waiting'}>{stateText[s.state]}</span>
                {#if s.pid_block_exhausted > 0}
                  <div class="bad t-small num" title="Elementary streams left out because the PID block was full">{int(s.pid_block_exhausted)} streams left out</div>
                {/if}
              </td>
              <td class="mono pids">{pidRange(s.pid_base, s.pid_end)}</td>
              <td class="r num">
                {s.state === 'running' || s.bitrate_bps > 0 ? bitrate(s.bitrate_bps) : '-'}
                {#if s.bitrate_bps > 0}<div class="t-small">{Math.round((s.bitrate_bps / payloadTotal) * 100)}% of payload</div>{/if}
              </td>
              <td class="r num" title="Clock offset {s.clock_offset_ppm.toFixed(1)} ppm">{s.queue_time_ms.toFixed(0)} ms</td>
              <td class="r num" class:warn={s.late_packets > 0}>{int(s.late_packets)}</td>
              <td class="r num" class:bad={s.overflow_dropped > 0}>{int(s.overflow_dropped)}</td>
              <td class="r num" class:warn={s.clock_resync > 0}>{int(s.clock_resync)}</td>
              <td class="r num" class:bad={s.input_lagged > 0}>{int(s.input_lagged)}</td>
            </tr>
          {:else}
            <tr><td colspan="12" class="empty">{detail ? 'This multiplex has no services. Add one in the editor.' : 'Loading services.'}</td></tr>
          {/each}
        </tbody>
      </table>
    </div>

    {#each (detail?.services ?? []).filter((s) => s.scramble) as s (s.service_id)}
      {#if s.scramble}<ScramblePanel s={s.scramble} title="Service {s.service_id} scrambling" />{/if}
    {/each}

    <div class="two">
      <div class="panel scroll">
        <div class="panel-head">Tables in the outgoing stream</div>
        {#if detail}
          <table class="tbl">
            <thead><tr><th>Table</th><th class="r">Version</th><th>Content</th></tr></thead>
            <tbody>
              <tr>
                <td><strong>PAT</strong></td>
                <td class="r num">{detail.si.pat_version ?? '-'}</td>
                <td class="num">{detail.si.pat_programs > 0 ? `${int(detail.si.pat_programs)} ${detail.si.pat_programs === 1 ? 'program' : 'programs'}` : 'Not seen yet'}</td>
              </tr>
              <tr>
                <td><strong>SDT</strong></td>
                <td class="r num">{detail.si.sdt_version ?? '-'}</td>
                <td class="num">{detail.si.sdt_services > 0 ? `${int(detail.si.sdt_services)} services` : 'Not seen yet'}</td>
              </tr>
              <tr>
                <td><strong>NIT</strong></td>
                <td class="r num">{detail.si.nit_version ?? '-'}</td>
                <td class="num">
                  {#if detail.si.nit_version != null}
                    {int(detail.si.nit_transport_streams)} {detail.si.nit_transport_streams === 1 ? 'transport stream' : 'transport streams'}
                  {:else if cfg?.nit?.mode === 'off'}
                    Turned off
                  {:else}
                    Not seen yet
                  {/if}
                </td>
              </tr>
              <tr>
                <td><strong>EIT</strong></td>
                <td class="r num">-</td>
                <td class="num">{detail.si.eit_services > 0 ? `Present and following for ${int(detail.si.eit_services)} ${detail.si.eit_services === 1 ? 'service' : 'services'}` : 'No events yet'}</td>
              </tr>
              <tr>
                <td><strong>TDT, TOT</strong></td>
                <td class="r num">-</td>
                <td class="num">
                  {#if detail.si.time_ms != null}{clock(detail.si.time_ms)}{detail.si.tot ? ', with local time offset' : ''}{:else}Not seen yet{/if}
                </td>
              </tr>
            </tbody>
          </table>
          <p class="t-small foot num">
            Tables {int(detail.counters.si_packets)} packets, EIT {int(detail.counters.eit_packets)} packets,
            {int(detail.counters.eit_deferred)} EIT sections delayed, {int(detail.counters.eit_dropped)} dropped.
          </p>
        {:else}
          <div class="empty">Loading the tables.</div>
        {/if}
      </div>

      <div class="panel scroll">
        <div class="panel-head">Outputs</div>
        <table class="tbl">
          <thead>
            <tr><th>Output</th><th>Type</th><th>Address</th><th>Status</th><th class="r">Bit rate</th><th class="r">Sent</th><th class="r">Missed</th><th class="r">Viewers</th></tr>
          </thead>
          <tbody>
            {#each detail?.outputs ?? [] as o (o.id)}
              <tr class:dim={o.state === 'disabled'}>
                <td><strong>{o.id}</strong></td>
                <td><span class="tag kind">{kindLabel(o.kind)}</span></td>
                <td class="addr mono">{o.target ?? '-'}</td>
                <td>
                  <span class:ok={o.state === 'running'} class:bad={o.state === 'failed'} class:muted={o.state !== 'running' && o.state !== 'failed'}>{outputText[o.state]}</span>
                  {#if o.reason}<div class="bad small" title={o.reason}>{o.reason}</div>{/if}
                </td>
                <td class="r num">{o.state === 'running' && outputRates[o.id] !== undefined ? bitrate(outputRates[o.id]) : '-'}</td>
                <td class="r num muted">{bytes(o.bytes)}</td>
                <td class="r num" class:bad={o.dropped_chunks > 0}>{int(o.dropped_chunks)}</td>
                <td class="r num">{int(o.sessions)}</td>
              </tr>
            {:else}
              <tr><td colspan="8" class="empty">{detail ? 'This multiplex has no outputs. Add one in the editor.' : 'Loading outputs.'}</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
    </div>

    <div class="panel">
      <div class="panel-head">Sessions</div>
      <SessionsTable streamId={id} />
    </div>

    <div class="panel">
      <div class="panel-head">
        <span>PSI/SI tree of the outgoing stream</span>
      </div>
      <div class="treebox">
        {#if tree}
          <PsiTreeView {tree} time_ms={detail?.si.time_ms} />
        {:else if tree === null}
          <p class="muted">The tree was cleared: the multiplex stopped.</p>
        {:else}
          <p class="muted">No tables received yet.</p>
        {/if}
      </div>
    </div>

    <div class="panel">
      <div class="panel-head">
        <span>Multiplex config, secrets hidden</span>
        <button type="button" class="btn small copy" aria-expanded={showConfig} onclick={() => (showConfig = !showConfig)}>
          {showConfig ? 'Hide' : 'Show'}
        </button>
        {#if showConfig && cfg}
          <button type="button" class="btn small" onclick={() => void navigator.clipboard?.writeText(configText)}>
            <Icon name="copy" size={14} /> Copy
          </button>
        {/if}
      </div>
      {#if showConfig}
        {#if cfg}
          <pre class="json">{configText}</pre>
        {:else}
          <div class="empty">The config of this multiplex is not loaded yet.</div>
        {/if}
      {/if}
    </div>
  {/if}
</div>

<style>
  .scrambled {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    margin-left: 6px;
    font-size: 12px;
    font-weight: 600;
    color: var(--onair);
    white-space: nowrap;
  }
  .back {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--muted);
    text-decoration: none;
  }
  .back:hover {
    color: var(--accent);
  }
  .title {
    font-size: 30px;
    font-weight: 600;
    line-height: 1.15;
  }
  .idline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 8px;
    margin-top: 3px;
    color: var(--muted);
  }
  .edits {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 10px;
    margin-top: 12px;
  }
  .onoff {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    margin-right: 6px;
  }
  .gone {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 18px 20px;
  }
  .muted {
    color: var(--muted);
  }
  .warnbox {
    padding: 11px 16px;
    border-color: color-mix(in srgb, var(--caution) 45%, var(--line));
    background: color-mix(in srgb, var(--caution) 8%, var(--surface));
  }
  .warnbox ul {
    margin: 4px 0 0 18px;
    padding: 0;
  }
  .health {
    display: flex;
    flex-direction: column;
    gap: 14px;
    padding: 14px 18px 16px;
  }
  .h-top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 10px 12px;
  }
  .h-status {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px 12px;
  }
  .st {
    font-size: 20px;
    font-weight: 600;
  }
  .issue {
    margin: 0;
    color: var(--alarm);
    font-weight: 500;
  }
  .h-rate .big {
    margin: 2px 0 10px;
    font-size: 30px;
    font-weight: 600;
    line-height: 1.2;
  }
  .h-rate .of {
    margin-left: 6px;
    color: var(--muted);
    font-size: 16px;
    font-weight: 500;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 10px 24px;
    margin: 0;
    padding-top: 12px;
    border-top: 1px solid var(--line);
  }
  .facts dt {
    color: var(--muted);
    font-size: 13px;
    font-weight: 500;
  }
  .facts dd {
    margin: 1px 0 0;
    font-size: 17px;
    font-weight: 600;
  }
  .facts dd .t-small {
    font-weight: 400;
  }
  .scroll {
    overflow-x: auto;
  }
  .sub {
    margin-left: auto;
    font-weight: 400;
  }
  .dim {
    opacity: 0.55;
  }
  .ok {
    color: var(--onair);
    font-weight: 500;
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .warn {
    color: var(--caution);
    font-weight: 600;
  }
  .pids {
    white-space: nowrap;
    font-size: 13px;
  }
  .addr {
    max-width: 18rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .small {
    font-size: 12.5px;
    max-width: 24rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .empty {
    padding: 28px 16px !important;
    text-align: center;
    color: var(--muted);
  }
  .foot {
    margin: 0;
    padding: 10px 16px;
  }
  .two {
    display: grid;
    grid-template-columns: minmax(0, 5fr) minmax(0, 6fr);
    gap: 16px;
    align-items: start;
  }
  .treebox {
    padding: 12px 16px;
    overflow-x: auto;
  }
  .json {
    margin: 0;
    max-height: 64vh;
    overflow: auto;
    padding: 14px 16px;
    font-family: var(--font-mono);
    font-size: 12.5px;
    line-height: 1.55;
  }
  .copy {
    margin-left: auto;
  }
  @media (max-width: 1100px) {
    .two {
      grid-template-columns: minmax(0, 1fr);
    }
    .facts {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }
</style>
