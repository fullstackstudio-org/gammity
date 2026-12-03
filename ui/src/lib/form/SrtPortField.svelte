<script lang="ts">
  // The port of an SRT output in listener mode: the shared SRT port of the server (one port for
  // every SRT output, callers pick the stream with their stream id; docs/srt-shared-port.md) or a
  // port of its own. On the shared port it shows the address a caller opens, with a copy button.
  import { getContext } from 'svelte';
  import CopyField from '../components/CopyField.svelte';
  import { live } from '../live.svelte';
  import { sharedCallerUrl, sharedSrtPort, srtRouteName } from '../srtshared';
  import { FORM, type FormContext } from './context.svelte';

  type Obj = Record<string, unknown>;

  let {
    output = $bindable(),
    path,
    id,
    disabled = false,
  }: {
    /** The SRT output (its `shared`, `port` and `streamid` are read and set here). */
    output: Obj;
    path: string;
    /** The element id the form focuses when it takes the person to this setting. */
    id: string;
    disabled?: boolean;
  } = $props();

  const ctx = getContext<FormContext>(FORM);
  const shared = $derived(output?.shared === true);
  const port = $derived(sharedSrtPort(ctx.draftConfig?.() ?? live.configRaw));
  const streamId = $derived(ctx.selfId?.() ?? 'stream');
  const name = $derived(srtRouteName(streamId, output));
  const url = $derived(sharedCallerUrl(typeof window === 'undefined' ? 'server' : window.location.hostname, port, name));
  /** The own port the output had, so switching back and forth keeps it. */
  let ownPort = $state<number | undefined>(undefined);
  const messages = $derived([...ctx.at(`${path}.port`), ...ctx.at(`${path}.shared`)]);

  $effect(() => {
    ctx.ids.set(`${path}.port`, id);
    ctx.ids.set(`${path}.shared`, id);
  });

  function choose(useShared: boolean) {
    if (useShared === shared) return;
    if (useShared) {
      if (typeof output.port === 'number' && output.port > 0) ownPort = output.port;
      delete output.port;
      output.shared = true;
    } else {
      delete output.shared;
      if (ownPort !== undefined) output.port = ownPort;
    }
  }

  function setPort(text: string) {
    const n = Number.parseInt(text, 10);
    if (Number.isFinite(n) && n > 0) output.port = n;
    else delete output.port;
  }
</script>

<div class="f wide sp">
  <span class="t-label">Port</span>
  <div class="seg" role="group" {id} aria-label="Port">
    <button type="button" aria-pressed={shared} {disabled} onclick={() => choose(true)}>Shared ({port})</button>
    <button type="button" aria-pressed={!shared} {disabled} onclick={() => choose(false)}>Own port</button>
  </div>
  {#if shared}
    <p class="t-meta">Shared port {port} · stream id {name}. Callers open:</p>
    <CopyField value={url} label="Caller address" what="Caller address copied." />
  {:else}
    <input
      class="field num own"
      type="number"
      min="1"
      max="65535"
      placeholder="9101"
      aria-label="Own port"
      value={typeof output?.port === 'number' && output.port > 0 ? output.port : ''}
      {disabled}
      oninput={(e) => setPort(e.currentTarget.value)}
    />
  {/if}
  {#each messages as m (m)}<p class="err">{m}</p>{/each}
</div>

<style>
  .sp {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .seg {
    align-self: flex-start;
  }
  .own {
    max-width: 160px;
  }
  .err {
    margin: 0;
    color: var(--alarm);
    font-size: var(--t-meta);
    line-height: 18px;
  }
</style>
