<script lang="ts">
  // The Simulcrypt CA systems of `cas[]`: the ECMG channel, the EMMG listener and the streams
  // and multiplex services that scramble with them, pushed live over the WebSocket topic `cas`.
  // Settings change through the config. No key material is ever shown.
  import { onDestroy, onMount } from 'svelte';
  import type { CasSystemInfo, EcmgInfo, ScrambleStateInfo } from '../lib/api-types';
  import { bytes, duration, hex, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { muxHref, streamHref } from '../lib/router.svelte';
  import EcmgMark from '../lib/components/EcmgMark.svelte';
  import Icon from '../lib/components/Icon.svelte';

  onMount(() => live.watchCas());
  onDestroy(() => live.unwatchCas());

  const stateText: Record<ScrambleStateInfo, string> = {
    scrambling: 'Scrambling',
    fail_closed: 'Fail-closed',
    clear: 'In clear',
  };
  const stateTone: Record<ScrambleStateInfo, string> = { scrambling: 'ok', fail_closed: 'bad', clear: 'warn' };

  const ms = (v: number | null | undefined) => (v == null ? '-' : `${v.toFixed(v < 10 ? 1 : 0)} ms`);
  const systems = $derived(live.casSystems);

  function advice(e: EcmgInfo): string | null {
    if (e.state === 'down') return `No connection to ${e.host}:${e.port}. Check that the ECMG runs and is reachable.`;
    return null;
  }
  function since(at: number): string {
    return `${duration(Math.max(0, (live.now + live.clockOffsetMs - at) / 1000))} ago`;
  }
  function failText(c: CasSystemInfo): string {
    return c.fail === 'open' ? 'Open: send in clear without ECMs' : 'Closed: scramble with an unknown key without ECMs';
  }
</script>

<div class="pg" class:stale={live.stale}>
  {#if !live.softcamsLoaded}
    <div class="panel gone muted">Loading the CA systems.</div>
  {:else if systems.length === 0}
    <div class="panel gone">
      <p>No CA systems configured.</p>
      <p class="t-small">Add a CA system to <code>cas[]</code> on the Config page, then use it in <code>scramble.cas</code> of a stream or multiplex service.</p>
    </div>
  {:else}
    {#each systems as c (c.id)}
      {@const e = c.ecmg}
      <section class="panel cam" aria-label="CA system {c.id}">
        <div class="panel-head">
          <span class="title">
            <Icon name="key" size={15} />
            <strong>{c.name ?? c.id}</strong>
            {#if c.name}<span class="mono t-small">{c.id}</span>{/if}
            {#if !c.enabled}<span class="t-small muted">Off</span>{/if}
          </span>
          <EcmgMark state={e.state} />
        </div>
        <div class="body">
          <dl class="facts">
            <div>
              <dt>CAID</dt>
              <dd class="num">{hex(c.caid)} <span class="t-small mono">{c.super_cas_id}</span></dd>
            </div>
            <div>
              <dt>Without ECMs</dt>
              <dd>{failText(c)}</dd>
            </div>
            <div>
              <dt>ECMG</dt>
              <dd><span class="mono">{e.host}:{e.port}</span> <span class="t-small">channel {e.channel_id}, protocol v{e.protocol_version}</span></dd>
            </div>
            <div>
              <dt>Crypto period</dt>
              <dd class="num">{e.cp_s} s <span class="t-small" class:warn={c.cp_extended > 0}>{int(c.cp_extended)} extended</span></dd>
            </div>
            <div>
              <dt>ECM latency</dt>
              <dd class="num"><span class="t-small">last</span> {ms(e.ecm_latency_ms)} <span class="t-small">mean</span> {ms(e.ecm_latency_avg_ms)}</dd>
            </div>
            <div>
              <dt>ECM streams</dt>
              <dd class="num">{int(e.ecm_streams)}</dd>
            </div>
            <div>
              <dt>ECMs</dt>
              <dd class="num">{int(e.ecms)} <span class="t-small">{int(e.provisions)} provisions</span></dd>
            </div>
            <div>
              <dt>Connections</dt>
              <dd class="num">{int(e.connects)} <span class="t-small">connects</span></dd>
            </div>
            <div>
              <dt>Failures</dt>
              <dd class="num" class:warn={e.failures + e.stream_errors > 0}>{int(e.failures)} <span class="t-small">{int(e.stream_errors)} stream errors</span></dd>
            </div>
          </dl>

          {#if advice(e)}<p class="advice bad">{advice(e)}</p>{/if}
          {#if e.last_error}<p class="t-small">Last error: {e.last_error}</p>{/if}

          {#if e.channel}
            {@const ch = e.channel}
            <div class="t-label sect">Channel parameters</div>
            <dl class="facts compact">
              <div><dt>Start delay</dt><dd class="num">{ch.delay_start_ms} ms</dd></div>
              <div><dt>Stop delay</dt><dd class="num">{ch.delay_stop_ms} ms</dd></div>
              <div><dt>ECM repetition</dt><dd class="num">{ch.ecm_rep_period_ms} ms</dd></div>
              <div><dt>Minimum period</dt><dd class="num">{ch.min_cp_ms} ms</dd></div>
              <div><dt>Maximum streams</dt><dd class="num">{ch.max_streams}</dd></div>
              <div><dt>Lead CW</dt><dd class="num">{ch.lead_cw}</dd></div>
              <div><dt>CW per message</dt><dd class="num">{ch.cw_per_msg}</dd></div>
              <div><dt>Maximum compute time</dt><dd class="num">{ch.max_comp_time_ms} ms</dd></div>
              <div><dt>TS packets per ECM</dt><dd class="num">{ch.ts_packets}</dd></div>
            </dl>
          {/if}

          {#if c.emmg}
            {@const m = c.emmg}
            <div class="t-label sect">EMM generator listener</div>
            <p class="line">
              {#if m.listening}
                <span class="ok">Listening</span>
              {:else}
                <span class="bad">Not listening</span>
              {/if}
              <span class="mono">{m.listen}</span> <span class="t-small">{m.protocol}{m.pid != null ? `, EMM PID ${hex(m.pid)}` : ''}</span>
            </p>
            {#if m.error}<p class="advice bad">{m.error}</p>{/if}
            <dl class="facts compact">
              <div><dt>Bit rate cap</dt><dd class="num">{m.max_kbps} kbit/s</dd></div>
              <div><dt>EMM bit rate</dt><dd class="num">{m.kbps.toFixed(1)} kbit/s</dd></div>
              <div><dt>Channels</dt><dd class="num">{int(m.channels)}</dd></div>
              <div><dt>Connections</dt><dd class="num">{int(m.connections)} <span class="t-small">{int(m.refused)} refused</span></dd></div>
              <div><dt>Datagrams</dt><dd class="num">{int(m.datagrams)} <span class="t-small">{int(m.dropped)} dropped</span></dd></div>
              <div><dt>Received</dt><dd class="num">{bytes(m.bytes)}</dd></div>
            </dl>
            {#if m.clients.length > 0}
              <div class="scroll">
                <table class="tbl">
                  <thead>
                    <tr>
                      <th class="r">Client</th><th>Peer</th><th>Connected</th><th class="r">Streams</th>
                      <th class="r">Granted</th><th class="r">Current</th><th class="r">Received</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#each m.clients as cl (cl.client_id)}
                      <tr>
                        <td class="r num">{cl.client_id}</td>
                        <td class="mono">{cl.peer}</td>
                        <td>{since(cl.since_ms)}</td>
                        <td class="r num">{cl.streams}</td>
                        <td class="r num">{cl.granted_kbps} kbit/s</td>
                        <td class="r num">{cl.kbps.toFixed(1)} kbit/s</td>
                        <td class="r num">{bytes(cl.bytes)}</td>
                      </tr>
                    {/each}
                  </tbody>
                </table>
              </div>
            {:else}
              <p class="t-small">No EMM generator is connected.</p>
            {/if}
          {/if}

          <div class="users">
            <div class="t-label">Used by</div>
            {#if c.users.length === 0}
              <p class="t-small">No stream or multiplex service uses this CA system. Name it in <code>scramble.cas</code>.</p>
            {:else}
              <ul>
                {#each c.users as u (`${u.publisher}/${u.service_id ?? ''}`)}
                  <li>
                    {#if u.service_id != null}
                      <a href={muxHref(u.publisher)}>{u.publisher}</a> <span class="t-small">service {u.service_id}</span>
                    {:else}
                      <a href={streamHref(u.publisher)}>{u.publisher}</a>
                    {/if}
                    <strong class={stateTone[u.state]}>{stateText[u.state]}</strong>
                    <span class="t-small num">crypto period {int(u.cp_number)}, ECM PID {hex(u.ecm_pid)}</span>
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
        </div>
      </section>
    {/each}
  {/if}
</div>

<style>
  .gone {
    padding: 24px 16px;
  }
  .title {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  .body {
    padding: 12px 16px 16px;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: 10px 20px;
    margin: 0;
  }
  .facts.compact {
    margin-top: 6px;
  }
  .facts dt {
    font-size: 12px;
    color: var(--muted);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  .sect {
    margin-top: 16px;
  }
  .line {
    margin: 4px 0 0;
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: baseline;
  }
  .advice {
    margin: 12px 0 0;
    font-size: 13px;
  }
  .scroll {
    margin-top: 10px;
    overflow-x: auto;
  }
  .users {
    margin-top: 16px;
  }
  .users ul {
    list-style: none;
    margin: 4px 0 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .users li {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 8px;
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--caution);
  }
  .bad {
    color: var(--alarm);
  }
  .muted {
    color: var(--muted);
  }
</style>
