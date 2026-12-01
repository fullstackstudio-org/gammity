<script lang="ts">
  // The DVR archive of a stream in the Overview: the state of the recorder, how far back it
  // reaches, size and dropped segments, and the way on to the Archive tab (timeline, player, clip
  // export, catch-up addresses, trimming). The settings themselves are the form below it.
  import { api, errorText } from '../api';
  import type { StreamDvrInfo } from '../api-types';
  import { bytes, dateTime, duration, int } from '../format';
  import { DVR_STATES } from '../dvrstate';
  import { streamHref } from '../router.svelte';
  import Icon from './Icon.svelte';
  import DvrSync from './DvrSync.svelte';

  let { stream, name }: { stream: string; name: string } = $props();

  let info = $state<StreamDvrInfo | null>(null);
  let failure = $state<string | null>(null);

  const path = $derived(`/streams/${encodeURIComponent(stream)}/dvr`);

  async function load() {
    try {
      info = await api.get<StreamDvrInfo>(path);
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  $effect(() => {
    void path;
    info = null;
    void load();
    const timer = setInterval(() => void load(), 3000);
    return () => clearInterval(timer);
  });

  const view = $derived(info ? DVR_STATES[info.state] : null);
</script>

<section class="panel dvr" aria-label="DVR archive of {name}">
  <div class="panel-head">
    <span class="title"><Icon name="logs" size={15} /> Archive</span>
    {#if view}<span class="state {view.tone}" data-dvr-state={info?.state}>{view.label}</span>{/if}
  </div>
  <div class="body">
    {#if failure && !info}
      <p class="advice">The archive is not available: {failure}</p>
    {:else if !info}
      <p class="muted" aria-busy="true">Loading the archive.</p>
    {:else}
      {#if view?.advice}<p class="advice">{view.advice}</p>{/if}
      {#if info.last_error && (info.state === 'error' || info.state === 'disk_full')}
        <p class="advice bad">Last error: {info.last_error}</p>
      {/if}
      <dl class="facts">
        <div>
          <dt>Archive from</dt>
          <dd class="num">{info.from_ms ? dateTime(info.from_ms) : 'Nothing recorded yet'}</dd>
        </div>
        <div>
          <dt>Until</dt>
          <dd class="num">{info.to_ms ? dateTime(info.to_ms) : '-'}</dd>
        </div>
        <div>
          <dt>Recorded</dt>
          <dd class="num">{duration(info.seconds)}</dd>
        </div>
        <div>
          <dt>Size on disk</dt>
          <dd class="num">{bytes(info.bytes)} <span class="t-small">in {int(info.extents)} {info.extents === 1 ? 'file' : 'files'}</span></dd>
        </div>
        <div>
          <dt>Dropped segments</dt>
          <dd class="num" class:warn={info.dropped_segments > 0}>
            {int(info.dropped_segments)}
            <span class="t-small">{info.queue_depth > 0 ? `${info.queue_depth} waiting to be written` : 'lost since start'}</span>
          </dd>
        </div>
        <div>
          <dt>Keeps</dt>
          <dd>
            {#if info.retention_h || info.max_size_gb}
              {#if info.retention_h}{duration(info.retention_h * 3600)}{/if}{#if info.retention_h && info.max_size_gb},
              {/if}{#if info.max_size_gb}at most {int(info.max_size_gb)} GB{/if}
            {:else}
              <span class="muted">Only the disk limits apply</span>
            {/if}
          </dd>
        </div>
      </dl>

      {#if info.sync}<DvrSync sync={info.sync} remote={info.remote_ranges?.length ?? 0} />{/if}

      {#if info.ranges.length > 0}
        <p class="t-meta">
          {info.ranges.length === 1 ? 'One recorded range' : `${info.ranges.length} recorded ranges`}.
          <a href={streamHref(stream, 'archive')} data-testid="open-archive">Open the archive</a> to play a moment, export a clip or copy catch-up addresses.
        </p>
      {/if}
    {/if}
  </div>
</section>

<style>
  .dvr {
    margin-bottom: 12px;
  }
  .title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .state {
    font-weight: 600;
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
  .idle {
    color: var(--muted);
  }
  .body {
    padding: 12px 16px 16px;
  }
  .advice {
    margin: 0 0 12px;
    font-size: 13px;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
    gap: 10px 20px;
    margin: 0 0 12px;
  }
  .facts dt {
    font-size: 12px;
    color: var(--muted);
  }
  .facts dd {
    margin: 2px 0 0;
  }
</style>
