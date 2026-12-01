<script lang="ts">
  // The softcams of `softcam[]`, live: one line per softcam with its state, ECM answers and the
  // inputs that use it; a row opens to the connection, the card and the response times. Pushed
  // over the WebSocket topic `cas`. It sits above the settings of the softcams in Settings >
  // DVB & CAS, so the state is next to the thing that fixes it.
  import { onDestroy, onMount } from 'svelte';
  import type { SoftcamInfo, SoftcamState } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { hex, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { streamHref } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';
  import StatusMark, { type MarkState } from '../lib/components/StatusMark.svelte';

  onMount(() => live.watchCas());
  onDestroy(() => live.unwatchCas());

  const stateMeta: Record<SoftcamState, { label: string; mark: MarkState }> = {
    connected: { label: 'Connected', mark: 'onair' },
    connecting: { label: 'Connecting', mark: 'starting' },
    login_failed: { label: 'Login refused', mark: 'error' },
    down: { label: 'Down', mark: 'error' },
    disabled: { label: 'Off', mark: 'off' },
  };

  let busy = $state<string | null>(null);
  /** The softcam whose details are open. */
  let open = $state<string | null>(null);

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
    if (c.state === 'login_failed') return 'The server refused the login. Check the user, password and DES key below.';
    if (c.state === 'down') return `No connection to ${c.host}:${c.port}. Check that the server runs and is reachable.`;
    return null;
  }

  /** Scrolls to the softcam list of the form below and opens a new entry. */
  function addSoftcam() {
    const group = document.querySelector('section[aria-label="Softcams"]');
    group?.scrollIntoView({ behavior: 'smooth', block: 'start' });
    const add = [...(group?.querySelectorAll('button') ?? [])].find((b) => /^add/i.test(b.textContent?.trim() ?? ''));
    add?.click();
  }

  const ms = (v: number | null | undefined) => (v == null ? '-' : `${v} ms`);
  const softcams = $derived(live.softcams);
</script>

<div class="pg" class:stale={live.stale}>
  {#if !live.softcamsLoaded}
    <div class="muted">Loading the softcams.</div>
  {:else if softcams.length === 0}
    <EmptyState art="softcams" title="No softcams yet." text="A softcam is a card server that delivers control words. Add one below, then pick it in the descrambling of an input.">
      <button type="button" class="btn primary" onclick={addSoftcam}>Add softcam</button>
    </EmptyState>
  {:else}
    <h3>Softcams</h3>
    <div class="scroll">
    <table class="tbl narrow" aria-label="Softcams, live">
      <thead>
        <tr>
          <th>Softcam</th>
          <th>Server</th>
          <th>State</th>
          <th class="r">ECM answers</th>
          <th class="r">Used by</th>
          <th><span class="sr-only">Actions</span></th>
        </tr>
      </thead>
      <tbody>
        {#each softcams as c (c.id)}
          {@const st = stateMeta[c.state]}
          <tr class="line" data-softcam={c.id}>
            <td>
              <span class="name">{c.name ?? c.id}</span>
              {#if c.name}<span class="t-small id">{c.id}</span>{/if}
            </td>
            <td><span class="mono">{c.host}:{c.port}</span></td>
            <td data-state={c.state}>
              <StatusMark status={st.mark} word={false} />
              {st.label}
              {#if c.state === 'connected' && c.ecm.avg_ms != null}<span class="t-small">{ms(c.ecm.avg_ms)}</span>{/if}
            </td>
            <td class="r num">
              {int(c.ecm.ok)} <span class="t-small">of {int(c.ecm.requests)}</span>
              {#if c.ecm.timeouts + c.ecm.empty > 0}<span class="warn t-small">{int(c.ecm.timeouts + c.ecm.empty)} failed</span>{/if}
            </td>
            <td class="r num">{c.users.length} <span class="t-small">{c.users.length === 1 ? 'input' : 'inputs'}</span></td>
            <td class="act">
              {#if auth.canOperate && c.enabled}
                <button type="button" class="btn small" disabled={busy === c.id} onclick={() => reconnect(c)}>
                  <Icon name="restart" size={14} /> Reconnect
                </button>
              {/if}
              <button
                type="button"
                class="btn small ghost"
                aria-expanded={open === c.id}
                aria-controls="cam-{c.id}"
                onclick={() => (open = open === c.id ? null : c.id)}
              >
                Details
                <span class="chev" class:up={open === c.id}><Icon name="chevron-down" size={14} /></span>
              </button>
            </td>
          </tr>
          {#if advice(c)}
            <tr class="note"><td colspan="6"><span class="bad">{advice(c)}</span>{#if c.last_error} <span class="t-small">Last error: {c.last_error}</span>{/if}</td></tr>
          {/if}
          {#if open === c.id}
            <tr class="detail" id="cam-{c.id}">
              <td colspan="6">
                <div class="cols">
                  <dl class="facts">
                    <div>
                      <dt>Connections</dt>
                      <dd class="num">{c.connections} <span class="t-small">{int(c.connects)} logins{c.split_cam ? ', one connection per input' : ''}</span></dd>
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
                <div class="users">
                  <div class="t-label">Used by</div>
                  {#if c.users.length === 0}
                    <p class="t-small">No input uses this softcam yet. Pick it in the descrambling of an input.</p>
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
              </td>
            </tr>
          {/if}
        {/each}
      </tbody>
    </table>
    </div>
  {/if}
</div>

<style>
  h3 {
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .scroll {
    overflow-x: auto;
  }
  .name {
    font-weight: 500;
  }
  .id {
    margin-left: var(--s-2);
  }
  .act {
    text-align: right;
    white-space: nowrap;
  }
  .act .btn + .btn {
    margin-left: var(--s-1);
  }
  .chev {
    display: inline-grid;
    transition: transform 160ms var(--ease-out);
  }
  .chev.up {
    transform: rotate(180deg);
  }
  .note td {
    padding-top: 0;
    border-bottom: 1px solid var(--line);
    font-size: var(--t-meta);
  }
  .note td span + span {
    margin-left: var(--s-2);
  }
  /* A problem sits under its row, joined to it: the row's own rule moves below the note. */
  .line:has(+ .note) td {
    border-bottom: 0;
  }
  .detail td {
    background: var(--sunk);
    padding: var(--s-4);
  }
  .tbl tbody .detail:hover td {
    background: var(--sunk);
  }
  .cols {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-4) var(--s-6);
  }
  .facts {
    flex: 1 1 420px;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: 10px 20px;
    margin: 0;
  }
  .facts dt {
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  .timing {
    flex: 0 0 240px;
  }
  .nums {
    display: flex;
    gap: var(--s-3);
    margin: var(--s-1) 0 6px;
  }
  .spark-empty {
    height: 36px;
    display: flex;
    align-items: center;
  }
  .users {
    margin-top: var(--s-4);
  }
  .users ul {
    list-style: none;
    margin: var(--s-1) 0 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
  }
  .users li {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--s-2);
  }
  .note td {
    overflow-wrap: anywhere;
  }
  /* On a phone the table keeps the name, the state and the actions; the rest is in Details. */
  @media (max-width: 640px) {
    th:nth-child(2),
    td:nth-child(2):not([colspan]),
    th:nth-child(4),
    td:nth-child(4),
    th:nth-child(5),
    td:nth-child(5) {
      display: none;
    }
    .act {
      white-space: normal;
    }
  }
  .warn {
    color: var(--warn);
  }
  .bad {
    color: var(--alarm);
  }
  .muted {
    color: var(--ink-2);
  }
</style>
