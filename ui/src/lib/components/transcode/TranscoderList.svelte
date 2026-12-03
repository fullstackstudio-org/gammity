<script lang="ts">
  // The running transcoders of both models: the transcoder of a stream that is transcoded itself
  // ("Stream", opens that stream's Transcoding tab) and the transcoders with separate rendition
  // streams ("Separate streams"). State, pipeline (hardware and device), decoder and software hops,
  // progress, restarts, the last error, and every rendition with the streams that read it. The
  // status is polled every two seconds (`GET /transcoders`); the rows can be filtered by kind,
  // state and GPU.
  import { auth } from '../../auth.svelte';
  import { errorText } from '../../api';
  import { live } from '../../live.svelte';
  import { streamHref, transcoderHref } from '../../router.svelte';
  import {
    NO_FILTER,
    deviceChoices,
    filterRows,
    filtersSet,
    modelLabel,
    modelOf,
    rowName,
    type ListFilter,
  } from '../../transcode/overview';
  import { toasts } from '../../toast.svelte';
  import { transcodeLive } from '../../transcode/live.svelte';
  import { consumersOf, fpsText, idleHint, pipelineText, speedText, STATE_META, type TcStatus, type TranscoderState } from '../../transcode/types';
  import ConfirmButton from '../ConfirmButton.svelte';
  import EmptyState from '../EmptyState.svelte';
  import Icon from '../Icon.svelte';
  import StateBadge from './StateBadge.svelte';

  /** Entries of the draft that are not stored yet (they have no status). */
  let {
    unsaved = [],
    onconvert,
    oncreate,
    gpus = [],
  }: {
    unsaved?: { id: string; source?: string }[];
    /** Offers "Convert to stream transcoding" on a row of the separate model. */
    onconvert?: (id: string) => void;
    /** Opens "New transcoded stream"; the empty state offers it as its action. */
    oncreate?: () => void;
    /** The ids of the GPUs this node has (the GPU filter offers them even when nothing runs on them). */
    gpus?: string[];
  } = $props();

  type Row = { id: string; kind?: 'standalone' | 'inline'; stream?: string | null; device?: string | null; split_device?: string | null; source: string; status?: TcStatus; state: TranscoderState | 'unsaved' };

  const rows = $derived.by((): Row[] => {
    const out: Row[] = transcodeLive.list.map((t) => ({ id: t.id, kind: t.kind, stream: t.stream, device: t.device, split_device: t.split_device, source: t.source, status: t, state: t.state }));
    for (const u of unsaved) if (!out.some((r) => r.id === u.id)) out.push({ id: u.id, source: u.source ?? '', state: 'unsaved' });
    return out;
  });

  let filter = $state<ListFilter>({ ...NO_FILTER });
  const shown = $derived(filterRows(rows, filter));
  const devices = $derived(deviceChoices(rows, gpus));
  const states = $derived([...new Set(rows.map((r) => r.state))]);
  const stateText = (k: string) => (k === 'unsaved' ? 'Not saved yet' : (STATE_META[k as TranscoderState]?.label ?? k));
  const kindOptions = [
    { key: 'all', label: 'All' },
    { key: 'stream', label: 'In the stream itself' },
    { key: 'separate', label: 'Separate streams' },
  ] as const;

  let busy = $state<string | null>(null);
  async function restart(id: string) {
    busy = id;
    try {
      await transcodeLive.restart(id);
      toasts.show('ok', `Transcoded stream ${id} restarting.`);
    } catch (e) {
      toasts.show('bad', `Transcoded stream ${id} not restarted: ${errorText(e)}`);
    } finally {
      busy = null;
    }
  }

  /** The last error: the reason of a state that went wrong, else the last ffmpeg line of a failing one. */
  function lastError(t: TcStatus | undefined): string | null {
    if (!t) return null;
    if (t.state === 'failed' || t.state === 'backoff' || t.state === 'unavailable') {
      return t.reason ?? t.log.at(-1)?.text ?? null;
    }
    return t.stats.failures > 0 ? (t.reason ?? t.log.at(-1)?.text ?? null) : null;
  }
</script>

{#if rows.length > 1}
  <div class="filters" role="group" aria-label="Filter the transcoded streams">
    <div class="seg" role="group" aria-label="Kind">
      {#each kindOptions as k (k.key)}
        <button type="button" aria-pressed={filter.kind === k.key} onclick={() => (filter = { ...filter, kind: k.key })}>{k.label}</button>
      {/each}
    </div>
    <label class="flt">
      <span class="t-label">State</span>
      <select class="field" bind:value={filter.state}>
        <option value="">Any state</option>
        {#each states as k (k)}<option value={k}>{stateText(k)}</option>{/each}
      </select>
    </label>
    <label class="flt">
      <span class="t-label">GPU</span>
      <select class="field" bind:value={filter.gpu}>
        <option value="">Any GPU</option>
        <option value="none">No GPU (software)</option>
        {#each devices as d (d)}<option value={d}>{d}</option>{/each}
      </select>
    </label>
    {#if filtersSet(filter) > 0}
      <button type="button" class="btn small" onclick={() => (filter = { ...NO_FILTER })}>Clear filters</button>
    {/if}
  </div>
{/if}
{#if rows.length > 0}
<div class="panel scroll">
  <table class="tbl" aria-label="Transcoded streams">
    <thead>
      <tr>
        <th>Transcoded stream</th>
        <th>Kind</th>
        <th>State</th>
        <th>Pipeline</th>
        <th>Decoder</th>
        <th class="r">FPS</th>
        <th class="r">Speed</th>
        <th class="r">Restarts</th>
        <th>Renditions</th>
        <th>Last error</th>
        <th><span class="sr-only">Actions</span></th>
      </tr>
    </thead>
    <tbody>
      {#each shown as r (r.id)}
        {@const t = r.status}
        {@const err = lastError(t)}
        {@const inline = r.kind === 'inline' && !!r.stream}
        <tr data-id={r.id} data-kind={modelOf(r)}>
          <td>
            {#if inline}
              <a class="id mono" href={streamHref(rowName(r), 'transcoding')}>{rowName(r)}</a>
              <div class="t-small">the stream itself</div>
            {:else}
              <a class="id mono" href={transcoderHref(r.id)}>{r.id}</a>
              <div class="t-small">reads {#if r.source}<a href={streamHref(r.source)}>{r.source}</a>{:else}-{/if}</div>
            {/if}
          </td>
          <td><span class="tag kind" data-model={modelOf(r)}>{modelLabel(modelOf(r))}</span></td>
          <td>
            <StateBadge state={r.state} />
            {#if t && idleHint(t.state)}<div class="t-small hint">{idleHint(t.state)}</div>{/if}
          </td>
          <td>
            {#if t && (t.state === 'running' || t.hw)}
              <span class="mono">{pipelineText(t)}</span>
            {:else}<span class="muted">-</span>{/if}
          </td>
          <td>
            {#if t?.decoder}
              <span class="mono">{t.decoder}</span>
              {#if t.sw_hops.length > 0}
                <div class="t-small hops" title="Frames go through system memory here: {t.sw_hops.join(', ')}">
                  {t.sw_hops.length} software {t.sw_hops.length === 1 ? 'hop' : 'hops'}
                </div>
              {/if}
            {:else}<span class="muted">-</span>{/if}
          </td>
          <td class="r num">{fpsText(t?.progress?.fps)}</td>
          <td class="r num" class:slow={(t?.progress?.speed ?? 1) < 0.97 && t?.state === 'running'}>{speedText(t?.progress?.speed)}</td>
          <td class="r num" class:warn={(t?.restarts ?? 0) > 0}>{t?.restarts ?? '-'}</td>
          <td>
            {#if t && t.renditions.length > 0}
              <ul class="rends">
                {#each t.renditions as rd (rd.id)}
                  {@const users = inline ? [] : consumersOf(live.configRaw, t.id, rd.id)}
                  <li>
                    <span class="tag kind">{rd.id}</span>
                    <span class="t-small">{rd.subscribers} {rd.subscribers === 1 ? 'reader' : 'readers'}</span>
                    {#each users as u (u)}<a class="t-small" href={streamHref(u)}>{u}</a>{/each}
                  </li>
                {/each}
              </ul>
            {:else}<span class="muted">-</span>{/if}
          </td>
          <td class="errcell">
            {#if err}<span class="err" title={err}>{err}</span>{:else}<span class="muted">-</span>{/if}
          </td>
          <td>
           <div class="acts">
            {#if t && auth.canOperate}
              <ConfirmButton label="Restart" confirmText="Restart {r.id}?" busy={busy === r.id} small onconfirm={() => restart(r.id)}>
                {#snippet icon()}<Icon name="restart" size={14} />{/snippet}
              </ConfirmButton>
            {/if}
            {#if !inline && onconvert && r.state !== 'unsaved'}
              <button type="button" class="btn small" onclick={() => onconvert(r.id)}>Convert to stream transcoding</button>
            {/if}
            <a class="btn small" href={inline ? streamHref(rowName(r), 'transcoding') : transcoderHref(r.id)}>Open</a>
           </div>
          </td>
        </tr>
      {/each}
      {#if shown.length === 0}
        <tr><td colspan="11" class="none">No transcoded stream matches the filters.</td></tr>
      {/if}
    </tbody>
  </table>
</div>
{:else if !transcodeLive.loaded}
  <p class="quiet" aria-busy="true">Loading the transcoded streams.</p>
{:else if transcodeLive.unavailable}
  <EmptyState title="This server runs no transcoding." />
{:else}
  <EmptyState
    art="transcoded"
    title="No transcoded streams yet."
    text="Pick a source stream and get new streams from it in other sizes or codecs, encoded once with ffmpeg. To change a stream itself, use its Transcoding tab."
  >
    {#if oncreate}
      <button type="button" class="btn primary" onclick={oncreate}><Icon name="plus" size={15} /> New transcoded stream</button>
    {/if}
  </EmptyState>
{/if}
{#if transcodeLive.error}<p class="t-small loaderr">The status could not be read: {transcodeLive.error}</p>{/if}

<style>
  .filters {
    display: flex;
    align-items: flex-end;
    flex-wrap: wrap;
    gap: var(--s-3) var(--s-4);
    margin-bottom: var(--s-3);
  }
  .flt {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .none {
    text-align: center;
    color: var(--muted);
    padding: var(--s-4);
  }
  .scroll {
    overflow-x: auto;
  }
  .id {
    font-weight: 600;
  }
  .muted {
    color: var(--muted);
  }
  .hint {
    max-width: 34ch;
    margin-top: 2px;
  }
  .hops {
    color: var(--caution);
  }
  .warn,
  .slow {
    color: var(--caution);
    font-weight: 600;
  }
  .rends {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .rends li {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }
  .errcell {
    max-width: 260px;
  }
  .err {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    color: var(--alarm);
    font-size: var(--t-meta);
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: 6px;
    min-width: 170px;
  }
  .quiet {
    margin: 0;
    padding: var(--s-6) var(--s-4);
    text-align: center;
    color: var(--ink-2);
  }
  .loaderr {
    color: var(--alarm);
  }
</style>
