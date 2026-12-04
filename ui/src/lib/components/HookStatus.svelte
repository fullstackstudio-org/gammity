<script lang="ts">
  // The hook endpoints as the server runs them (Settings, Hooks): whether each one works, what
  // uses it, how many calls it had and the last problem. It follows the saved configuration, not
  // the unsaved form below; "Save & test" in the footer calls each hook once. Nothing here shows
  // an address, a header or a secret: the API leaves them out.
  import { onDestroy, onMount } from 'svelte';
  import type { HookEndpointStatus } from '../api-types';
  import { live } from '../live.svelte';
  import { hooks } from '../hooks.svelte';
  import { SCRIPTS_OFF, droppedReasons, droppedTotal, stateMark, stateWord } from '../hookview';
  import { ago } from '../epg';
  import { duration, int } from '../format';
  import { streamHref } from '../router.svelte';
  import InsecureTag from './InsecureTag.svelte';
  import StatusMark from './StatusMark.svelte';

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

  const KIND: Record<string, string> = {
    input_resolve: 'Gets the address of an input',
    config_validate: 'Checks a change before it is saved',
    epg_fetch: 'Fetches a programme guide',
    output_resolve: 'Gets the address or key of a push output',
    session_events: 'Receives session events (billing, audience)',
    source_discover: 'Lists the channels of a provisioning source',
  };

  /** A script endpoint on a server that has scripts off: it will never run. */
  const wontRun = (e: HookEndpointStatus) => e.transport === 'script' && !hooks.scriptsOn;

  /** The inputs or outputs (`<stream>/<id>`), EPG sources (`epg:<id>`) and provisioning sources (`provisioning:<id>`) that use an endpoint. */
  function uses(e: HookEndpointStatus): { inputs: string[]; outputs: string[]; sources: string[]; provisioning: string[] } {
    const plain = e.bindings.filter((b) => !b.startsWith('epg:') && !b.startsWith('provisioning:'));
    return {
      inputs: e.type === 'output_resolve' ? [] : plain,
      outputs: e.type === 'output_resolve' ? plain : [],
      sources: e.bindings.filter((b) => b.startsWith('epg:')).map((b) => b.slice(4)),
      provisioning: e.bindings.filter((b) => b.startsWith('provisioning:')).map((b) => b.slice(13)),
    };
  }
  const useText = (e: HookEndpointStatus): string => {
    const u = uses(e);
    if (e.type === 'config_validate') return 'Asked before every change is saved';
    if (e.type === 'session_events') return '';
    if (u.inputs.length + u.outputs.length + u.sources.length + u.provisioning.length === 0) {
      return e.type === 'input_resolve' ? 'No input uses it yet' : e.type === 'output_resolve' ? 'No output uses it yet' : e.type === 'source_discover' ? 'No provisioning source uses it yet' : 'No guide source uses it yet';
    }
    return '';
  };
</script>

{#if hooks.failure}
  <p class="t-small" role="alert">The hook status could not be loaded: {hooks.failure}</p>
{:else if hooks.loaded && hooks.endpoints.length > 0}
  <div class="status" role="region" aria-label="Hook status">
    {#each hooks.endpoints as e (e.id)}
      {@const used = uses(e)}
      {@const none = useText(e)}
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
        <div class="t-small kind">{KIND[e.type] ?? e.type}{e.transport === 'script' ? ', by a local script' : ''}</div>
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
            {#if used.provisioning.length > 0}
              <span>Provisioning: <span class="mono">{used.provisioning.join(', ')}</span></span>
            {/if}
            {#if used.sources.length > 0}
              <span>EPG sources: <span class="mono">{used.sources.join(', ')}</span></span>
            {/if}
          {/if}
        </div>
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
</style>
