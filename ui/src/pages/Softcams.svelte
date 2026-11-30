<script lang="ts">
  // The softcams of `softcam[]`: connection, card, ECM response times and which inputs use
  // them, pushed live over the WebSocket topic `cas`. Settings change through the config.
  import { onDestroy, onMount } from 'svelte';
  import type { SoftcamInfo, SoftcamState } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { hex, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { streamHref } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';

  onMount(() => live.watchCas());
  onDestroy(() => live.unwatchCas());

  const stateMeta: Record<SoftcamState, { label: string; tone: string }> = {
    connected: { label: 'Connected', tone: 'ok' },
    connecting: { label: 'Connecting', tone: 'warn' },
    login_failed: { label: 'Login refused', tone: 'bad' },
    down: { label: 'Down', tone: 'bad' },
    disabled: { label: 'Off', tone: 'muted' },
  };

  let busy = $state<string | null>(null);

  async function reconnect(c: SoftcamInfo) {
    busy = c.id;
    try {
      await api.post(`/softcams/${encodeURIComponent(c.id)}/reconnect`);
      toasts.show('ok', `Softcam ${c.id} reconnecting.`);
    } catch (e) {
      toasts.show('bad', `Softcam ${c.id} not reconnected: ${errorText(e)}`);
    } finally {
      busy = null;
    }
  }

  function advice(c: SoftcamInfo): string | null {
    if (c.state === 'login_failed') return 'The server refused the login. Check the user, password and DES key in the config.';
    if (c.state === 'down') return `No connection to ${c.host}:${c.port}. Check that the server runs and is reachable.`;
    return null;
  }

  const ms = (v: number | null | undefined) => (v == null ? '-' : `${v} ms`);
  const softcams = $derived(live.softcams);
</script>

<p class="intro t-small">Card servers that deliver control words to inputs with softcam descrambling.</p>

<div class="pg" class:stale={live.stale}>
  {#if !live.softcamsLoaded}
    <div class="panel gone muted">Loading the softcams.</div>
  {:else if softcams.length === 0}
    <div class="panel gone">
      <p>No softcams configured.</p>
      <p class="t-small"><a href="#/settings/cas">Add a softcam in Settings</a>, then pick it in the descrambling of an input.</p>
    </div>
  {:else}
    {#each softcams as c (c.id)}
      {@const st = stateMeta[c.state]}
      <section class="panel cam" aria-label="Softcam {c.id}">
        <div class="panel-head">
          <span class="title">
            <Icon name="key" size={15} />
            <strong>{c.name ?? c.id}</strong>
            {#if c.name}<span class="mono t-small">{c.id}</span>{/if}
          </span>
          <span class="state {st.tone}" data-state={c.state}>{st.label}</span>
        </div>
        <div class="body">
          <div class="cols">
            <dl class="facts">
              <div>
                <dt>Server</dt>
                <dd><span class="mono">{c.host}:{c.port}</span> <span class="t-small">{c.kind}{c.split_cam ? ', one connection per input' : ''}</span></dd>
              </div>
              <div>
                <dt>Connections</dt>
                <dd class="num">{c.connections} <span class="t-small">{int(c.connects)} logins</span></dd>
              </div>
              <div>
                <dt>Card</dt>
                <dd class="num">
                  {c.caid != null ? `CAID ${hex(c.caid)}` : '-'}
                  {#if c.providers.length > 0}
                    <span class="t-small">providers {c.providers.map((p) => p.toString(16).toUpperCase().padStart(6, '0')).join(', ')}</span>
                  {/if}
                </dd>
              </div>
              <div>
                <dt>ECM answers</dt>
                <dd class="num">{int(c.ecm.ok)} <span class="t-small">of {int(c.ecm.requests)} requests</span></dd>
              </div>
              <div>
                <dt>ECM failures</dt>
                <dd class="num" class:warn={c.ecm.timeouts + c.ecm.empty > 0}>{int(c.ecm.timeouts)} <span class="t-small">timeouts, {int(c.ecm.empty)} empty</span></dd>
              </div>
              <div>
                <dt>ECMs not sent</dt>
                <dd class="num" class:warn={c.ecm.capped > 0}>
                  {int(c.ecm.deduped + c.ecm.suppressed)}
                  <span class="t-small">{int(c.ecm.deduped)} repeats, {int(c.ecm.suppressed)} waiting; {int(c.ecm.capped)} held by the cap</span>
                </dd>
              </div>
              <div>
                <dt>EMM sent</dt>
                <dd class="num">{int(c.emm_sent)}</dd>
              </div>
            </dl>
            <div class="timing">
              <div class="t-label">ECM response time, last minute</div>
              <div class="nums num">
                <span><span class="t-small">last</span> {ms(c.ecm.last_ms)}</span>
                <span><span class="t-small">mean</span> {ms(c.ecm.avg_ms)}</span>
                <span><span class="t-small">p95</span> {ms(c.ecm.p95_ms)}</span>
              </div>
              {#if c.ecm_ms_history.some((v) => v > 0)}
                <Sparkline values={c.ecm_ms_history} width={220} height={36} label="ECM response time of the last minute" />
              {:else}
                <div class="t-small muted spark-empty">No answers in the last minute.</div>
              {/if}
            </div>
          </div>

          {#if advice(c)}<p class="advice bad">{advice(c)}</p>{/if}
          {#if c.last_error && c.state !== 'connected'}<p class="t-small">Last error: {c.last_error}</p>{/if}

          <div class="users">
            <div class="t-label">Used by</div>
            {#if c.users.length === 0}
              <p class="t-small">No input uses this softcam. Name it in <code>descramble.cams</code> of an input.</p>
            {:else}
              <ul>
                {#each c.users as u (`${u.stream}/${u.input}`)}
                  <li>
                    <a href={streamHref(u.stream, 'inputs')}>{u.stream}</a>
                    <span class="t-small">input {u.input}, choice {u.rank + 1}</span>
                    {#if u.active}<span class="badge">In charge</span>{/if}
                    {#if u.failed_over}<span class="warn t-small">Failed over to a later softcam</span>{/if}
                  </li>
                {/each}
              </ul>
            {/if}
          </div>

          {#if auth.canOperate && c.enabled}
            <div class="actions">
              <button type="button" class="btn small" disabled={busy === c.id} onclick={() => reconnect(c)}>
                <Icon name="restart" size={14} /> Reconnect
              </button>
            </div>
          {/if}
        </div>
      </section>
    {/each}
  {/if}
</div>

<style>
  .intro {
    margin: 0 0 12px;
  }
  .gone {
    padding: 24px 16px;
  }
  .title {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  .state {
    font-weight: 600;
  }
  .body {
    padding: 12px 16px 16px;
  }
  .cols {
    display: flex;
    flex-wrap: wrap;
    gap: 16px 32px;
  }
  .facts {
    flex: 1 1 420px;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: 10px 20px;
    margin: 0;
  }
  .facts dt {
    font-size: 12px;
    color: var(--muted);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  .timing {
    flex: 0 0 240px;
  }
  .nums {
    display: flex;
    gap: 12px;
    margin: 4px 0 6px;
  }
  .spark-empty {
    height: 36px;
    display: flex;
    align-items: center;
  }
  .advice {
    margin: 12px 0 0;
    font-size: 13px;
  }
  .users {
    margin-top: 14px;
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
  .actions {
    margin-top: 14px;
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
