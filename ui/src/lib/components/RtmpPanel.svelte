<script lang="ts">
  // An RTMP listener input: where a publisher (OBS, an encoder) sends to, and the publisher that
  // is connected. The server URL and stream key are ready to copy; the key is only shown on
  // request, and only when the form holds it: a stored key reaches the browser as "***".
  import type { RtmpOverview, RtmpPublisherEntry } from '../api-types';
  import { api, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { copyText } from '../epg';
  import { dateTime, int } from '../format';
  import { toasts } from '../toast.svelte';
  import Icon from './Icon.svelte';

  let {
    stream,
    input,
    overview,
    onchange,
  }: {
    stream: string;
    input: Record<string, unknown>;
    overview: RtmpOverview | null;
    onchange?: () => void;
  } = $props();

  const SENTINEL = '***';
  let reveal = $state(false);
  let disconnecting = $state(false);

  const id = $derived(String(input.id ?? ''));
  const name = $derived(typeof input.name === 'string' && input.name !== '' ? input.name : stream);
  const key = $derived(typeof input.key === 'string' ? input.key : '');
  const keyKnown = $derived(key !== '' && key !== SENTINEL && !key.startsWith('${env:'));
  const listener = $derived(overview?.listeners.find((l) => l.bound) ?? overview?.listeners[0] ?? null);
  const serverUrl = $derived.by(() => {
    if (!overview?.running || !listener) return null;
    const port = Number(listener.bind.slice(listener.bind.lastIndexOf(':') + 1));
    const scheme = listener.tls ? 'rtmps' : 'rtmp';
    const standard = listener.tls ? 443 : 1935;
    const host = window.location.hostname.includes(':') ? `[${window.location.hostname}]` : window.location.hostname;
    return `${scheme}://${host}${port === standard ? '' : `:${port}`}/${overview.app ?? 'live'}`;
  });
  const streamKey = $derived(keyKnown ? `${name}?key=${encodeURIComponent(key)}` : name);
  const registered = $derived(overview?.names.find((n) => n.stream === stream && n.input === id) ?? null);
  const publisher: RtmpPublisherEntry | null = $derived(
    overview?.publishers.find((p) => p.stream === stream && p.input === id) ?? null,
  );
  async function copy(text: string, what: string) {
    if (await copyText(text)) toasts.show('ok', `${what} copied.`);
    else toasts.show('bad', `The browser did not allow copying the ${what.toLowerCase()}.`);
  }

  async function disconnect() {
    if (!publisher) return;
    disconnecting = true;
    try {
      await api.delete(`/rtmp/publishers/${publisher.id}`);
      toasts.show('ok', `Publisher of input ${id} disconnected; it may reconnect.`);
      onchange?.();
    } catch (e) {
      toasts.show('bad', errorText(e));
    } finally {
      disconnecting = false;
    }
  }

  const codecs = $derived(
    publisher ? [publisher.video_codec, publisher.audio_codec].filter((c): c is string => !!c).map((c) => c.toUpperCase().replace('H26', 'H.26')).join(' + ') : '',
  );
</script>

<section class="panel rtmp" aria-label="RTMP publishing to input {id}">
  <div class="panel-head">
    <span class="title"><Icon name="unlock" size={15} /> RTMP publishing to input {id}</span>
    <span class="state">
      {#if publisher}<span class="ok">Publishing</span>{:else if registered}Waiting for a publisher{:else}Input not running{/if}
    </span>
  </div>
  <div class="body">
    {#if !serverUrl}
      <p class="advice">The RTMP server is not running. Add a listener under Settings, RTMP server.</p>
    {:else}
      <dl class="facts">
        <div class="wide">
          <dt>Server</dt>
          <dd>
            <code>{serverUrl}</code>
            <button class="ghost" type="button" title="Copy the server URL" onclick={() => copy(serverUrl, 'Server URL')}><Icon name="copy" size={14} /></button>
          </dd>
        </div>
        <div class="wide">
          <dt>Stream key</dt>
          <dd>
            {#if keyKnown}
              <code>{reveal ? streamKey : `${name}?key=${'•'.repeat(8)}`}</code>
              <button class="ghost" type="button" onclick={() => (reveal = !reveal)}>{reveal ? 'Hide' : 'Show'}</button>
              <button class="ghost" type="button" title="Copy the stream key" onclick={() => copy(streamKey, 'Stream key')}><Icon name="copy" size={14} /></button>
            {:else if key === SENTINEL}
              <code>{name}?key=…</code>
              <span class="t-small">The stored key is not shown; enter a new key in the input to copy it.</span>
            {:else if key.startsWith('${env:')}
              <code>{name}?key=…</code>
              <span class="t-small">The key comes from {key}.</span>
            {:else}
              <code>{name}</code>
              <span class="t-small">No key: the publish policy decides.</span>
            {/if}
          </dd>
        </div>
      </dl>
      {#if serverUrl.startsWith('rtmp:')}
        <p class="t-small hint">Plain RTMP sends the stream key in clear text; use an RTMPS listener over untrusted networks.</p>
      {/if}
    {/if}
    {#if publisher}
      <dl class="facts">
        <div>
          <dt>Publisher</dt>
          <dd>{publisher.remote}{#if publisher.tls}<span class="t-small"> RTMPS</span>{/if}{#if publisher.user}<span class="t-small"> as {publisher.user}</span>{/if}</dd>
        </div>
        <div>
          <dt>Since</dt>
          <dd class="num">{dateTime(publisher.started_ms)}</dd>
        </div>
        <div>
          <dt>Codecs</dt>
          <dd>{codecs || 'Waiting for the sequence headers'}</dd>
        </div>
        <div>
          <dt>Received</dt>
          <dd class="num">{int(publisher.bytes)} <span class="t-small">bytes of media</span></dd>
        </div>
        <div>
          <dt>Frames</dt>
          <dd class="num">
            {int(publisher.video_frames)} <span class="t-small">video, {int(publisher.audio_frames)} audio, {int(publisher.keyframes)} keyframes</span>
          </dd>
        </div>
        <div>
          <dt>Dropped</dt>
          <dd class="num" class:warn={publisher.dropped_frames > 0}>
            {int(publisher.dropped_frames)} <span class="t-small">faster than real time, {int(publisher.discontinuities)} discontinuities</span>
          </dd>
        </div>
      </dl>
      {#if auth.canOperate}
        <div class="actions">
          <button type="button" class="ghost" disabled={disconnecting} onclick={disconnect}>Disconnect publisher</button>
        </div>
      {/if}
    {/if}
  </div>
</section>

<style>
  .rtmp {
    margin-top: 12px;
  }
  .title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .state {
    color: var(--muted);
    font-weight: 500;
  }
  .body {
    padding: 12px 16px 16px;
  }
  .advice {
    margin: 0;
    font-size: 13px;
  }
  .hint {
    margin: 8px 0 0;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: 10px 20px;
    margin: 0 0 12px;
  }
  .facts .wide {
    grid-column: 1 / -1;
  }
  .facts dt {
    font-size: 12px;
    color: var(--muted);
  }
  .facts dd {
    margin: 2px 0 0;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  code {
    overflow-wrap: anywhere;
  }
  .actions {
    display: flex;
    justify-content: flex-end;
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--caution);
  }
</style>
