<script lang="ts">
  // The hook endpoints as the server runs them (Settings, Hooks): whether each one works, what
  // uses it, how many calls it had and the last problem. It follows the saved configuration, not
  // the unsaved form below; "Save & test" in the footer calls each hook once. Nothing here shows
  // an address, a header or a secret: the API leaves them out.
  import { onDestroy, onMount } from 'svelte';
  import type { HookEndpointStatus } from '../api-types';
  import { live } from '../live.svelte';
  import { hooks } from '../hooks.svelte';
  import { HOOK_KIND, SCRIPTS_OFF, askedWhy, droppedReasons, droppedTotal, hookUses, selectWords, stateMark, stateWord, unusedText } from '../hookview';
  import { ago } from '../epg';
  import { duration, int } from '../format';
  import { api, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { outcomeOf } from '../settingstest';
  import { settingsHref } from '../nav';
  import { streamHref } from '../router.svelte';
  import InsecureTag from './InsecureTag.svelte';
  import StatusMark from './StatusMark.svelte';
  import TestResult, { type TestOutcome } from './TestResult.svelte';

  let timer: ReturnType<typeof setInterval> | undefined;
  let now = $state(Date.now());

  onMount(() => {
    void hooks.load();
    timer = setInterval(() => {
      now = Date.now();
      void hooks.load();
    }, 5000);
  });
  onDestroy(() => clearInterval(timer));
  // A saved change shows its hooks at once.
  $effect(() => {
    void live.configChange.seq;
    void hooks.load();
  });

  /** A script endpoint on a server that has scripts off: it will never run. */
  const wontRun = (e: HookEndpointStatus) => e.transport === 'script' && !hooks.scriptsOn;

  /** The hook points that have a Test button here: the ones of round 3. The others are tested with "Save & test". */
  const TESTABLE = new Set(['input_select', 'scte35_decide', 'play_redirect', 'stream_metadata', 'alert_enrich', 'record_done', 'config_changed']);
  /** The streams that ask an endpoint, when a test can be aimed at one of them. */
  const askers = (e: HookEndpointStatus): string[] => (e.type === 'input_select' ? hookUses(e).select : e.type === 'scte35_decide' ? hookUses(e).scte35 : []);

  let chosen = $state<Record<string, string>>({});
  let testing = $state<string | null>(null);
  let outcomes = $state<Record<string, TestOutcome>>({});

  /** One call to the endpoint as it is saved, aimed at the chosen stream; nothing is changed or counted. */
  async function test(e: HookEndpointStatus) {
    const entry = ((live.configRaw as { hooks?: { endpoints?: Record<string, unknown>[] } } | null)?.hooks?.endpoints ?? []).find((x) => x.id === e.id);
    if (!entry) {
      outcomes[e.id] = { ok: false, title: `Hook ${e.id}: save it first, then test it.` };
      return;
    }
    testing = e.id;
    try {
      const stream = chosen[e.id];
      const reply = await api.post<unknown>('/hooks/test', { id: e.id, endpoint: entry, ...(stream ? { stream } : {}) });
      outcomes[e.id] = outcomeOf(`Hook ${e.id}`, reply);
    } catch (err) {
      outcomes[e.id] = { ok: false, title: `Hook ${e.id}: test failed. ${errorText(err)}` };
    } finally {
      testing = null;
    }
  }
</script>

{#if hooks.failure}
  <p class="t-small" role="alert">The hook status could not be loaded: {hooks.failure}</p>
{:else if hooks.loaded && hooks.endpoints.length > 0}
  <div class="status" role="region" aria-label="Hook status">
    {#each hooks.endpoints as e (e.id)}
      {@const used = hookUses(e)}
      {@const none = unusedText(e)}
      {@const asking = askers(e)}
      <div class="row" data-hook={e.id}>
        <div class="top">
          <strong class="mono">{e.id}</strong>
          {#if e.transport === 'script'}<InsecureTag />{/if}
          <span class="sp"></span>
          {#if wontRun(e)}
            <StatusMark status="error" label="Cannot start" />
          {:else}
            <StatusMark status={stateMark(e)} label={stateWord(e)} />
          {/if}
        </div>
        <div class="t-small kind">{HOOK_KIND[e.type] ?? e.type}{e.transport === 'script' ? ', by a local script' : ''}</div>
        {#if wontRun(e)}
          <div class="t-small bad">{SCRIPTS_OFF}</div>
        {:else if e.state === 'broken' && e.error}
          <div class="t-small bad">{e.error}</div>
        {/if}
        <div class="t-small used">
          {#if none}
            {none}
          {:else}
            {#if used.inputs.length > 0}
              <span>Inputs:
                {#each used.inputs as b, i (b)}{@const stream = b.split('/')[0]}<a class="mono" href={streamHref(stream)}>{b}</a>{i < used.inputs.length - 1 ? ', ' : ''}{/each}</span>
            {/if}
            {#if used.outputs.length > 0}
              <span>Outputs:
                {#each used.outputs as b, i (b)}{@const stream = b.split('/')[0]}<a class="mono" href={streamHref(stream, 'outputs')}>{b}</a>{i < used.outputs.length - 1 ? ', ' : ''}{/each}</span>
            {/if}
            {#if used.select.length > 0}
              <span>Chooses the input of:
                {#each used.select as stream, i (stream)}<a class="mono" href={streamHref(stream, 'inputs')}>{stream}</a>{i < used.select.length - 1 ? ', ' : ''}{/each}</span>
            {/if}
            {#if used.scte35.length > 0}
              <span>Ad breaks of:
                {#each used.scte35 as stream, i (stream)}<a class="mono" href={streamHref(stream, 'processing')}>{stream}</a>{i < used.scte35.length - 1 ? ', ' : ''}{/each}</span>
            {/if}
            {#if used.balancer}
              <span><a href="#/nodes/balancer">The balancer</a> asks it where to send viewers</span>
            {/if}
            {#if used.exporters.length > 0}
              <span>Alert exporters: <a class="mono" href={settingsHref('alerts')}>{used.exporters.join(', ')}</a></span>
            {/if}
            {#if used.provisioning.length > 0}
              <span>Provisioning: <span class="mono">{used.provisioning.join(', ')}</span></span>
            {/if}
            {#if used.sources.length > 0}
              <span>EPG sources: <span class="mono">{used.sources.join(', ')}</span></span>
            {/if}
          {/if}
        </div>
        {#each e.select ?? [] as sel (sel.stream)}
          <div class="t-small facts select" data-select={sel.stream}>
            <span><a class="mono" href={streamHref(sel.stream, 'inputs')}>{sel.stream}</a>: {selectWords(sel, now)}</span>
            <span><span class="num">{int(sel.asked)}</span> {sel.asked === 1 ? 'question' : 'questions'}{#if sel.last_asked}, last {ago(sel.last_asked, now)}{#if askedWhy(sel.last_reason)}, {askedWhy(sel.last_reason)}{/if}{/if}</span>
            {#if sel.failed > 0}<span class="bad"><span class="num">{int(sel.failed)}</span> without a usable answer</span>{/if}
            {#if sel.error}<span class="bad">{sel.error}</span>{/if}
          </div>
        {/each}
        {#if e.queue}
          {@const q = e.queue}
          {@const lost = droppedTotal(q)}
          <div class="t-small facts" data-queue>
            <span><span class="num">{int(q.queued)}</span> {q.queued === 1 ? 'event' : 'events'} waiting{#if q.queued > 0 && q.oldest_s != null}, oldest {duration(q.oldest_s)}{/if}</span>
            <span><span class="num">{int(q.delivered)}</span> delivered</span>
            <span class:bad={lost > 0} data-dropped title={droppedReasons(q).join(', ')}><span class="num">{int(lost)}</span> dropped{#if lost > 0}: {droppedReasons(q).join(', ')}{/if}</span>
          </div>
          {#if q.degraded}<div class="t-small bad">{q.degraded}</div>{/if}
        {/if}
        {#if e.calls > 0}
          <div class="t-small facts">
            <span><span class="num">{int(e.calls)}</span> {e.calls === 1 ? 'call' : 'calls'}</span>
            {#if e.errors + e.timeouts > 0}<span><span class="num">{int(e.errors + e.timeouts)}</span> failed</span>{/if}
            {#if e.last_call}<span>last {ago(e.last_call.at, now)}, <span class="num">{int(e.last_call.duration_ms)}</span> ms</span>{/if}
          </div>
        {/if}
        {#if e.last_error && e.state !== 'ok' && e.state !== 'idle' && e.last_error.message !== e.error && !wontRun(e)}
          <div class="t-small bad">{e.last_error.message}</div>
        {/if}
        {#if TESTABLE.has(e.type) && auth.canAdmin && e.enabled && !wontRun(e)}
          <div class="test">
            {#if asking.length > 1}
              <label class="t-small" for="hook-test-{e.id}">Stream</label>
              <select id="hook-test-{e.id}" class="field" bind:value={chosen[e.id]} aria-label="Stream to test {e.id} with">
                <option value="">First one</option>
                {#each asking as stream (stream)}<option value={stream}>{stream}</option>{/each}
              </select>
            {/if}
            <button type="button" class="btn" disabled={testing === e.id} onclick={() => void test(e)}>{testing === e.id ? 'Testing' : 'Test'}</button>
          </div>
          {#if outcomes[e.id] || testing === e.id}
            <div class="result" data-test-result={e.id}><TestResult result={outcomes[e.id]} running={testing === e.id} /></div>
          {/if}
        {/if}
      </div>
    {/each}
  </div>
{/if}

<style>
  .status {
    display: flex;
    flex-direction: column;
    margin-bottom: var(--s-5);
  }
  .row {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: var(--s-3) 0;
    border-top: 1px solid var(--line);
  }
  .row:first-child {
    border-top: 0;
    padding-top: 0;
  }
  .top {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    min-width: 0;
  }
  .sp {
    flex: 1;
  }
  .kind,
  .used,
  .facts {
    color: var(--ink-2);
  }
  .facts {
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--s-3);
  }
  .used a {
    color: inherit;
  }
  .used span + span::before {
    content: ' · ';
  }
  .bad {
    color: var(--alarm);
    overflow-wrap: anywhere;
  }
  .select a {
    color: inherit;
  }
  .test {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    margin-top: var(--s-1);
  }
  .test .field {
    width: auto;
    min-width: 140px;
  }
  .result {
    margin-top: var(--s-1);
  }
</style>
