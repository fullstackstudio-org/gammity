<script lang="ts">
  // The running transcoders: state, pipeline (hardware and device), decoder and software hops,
  // progress, restarts, the last error, and every rendition with the streams that read it. The
  // status is polled every two seconds (`GET /transcoders`).
  import { auth } from '../../auth.svelte';
  import { errorText } from '../../api';
  import { live } from '../../live.svelte';
  import { streamHref, transcoderHref } from '../../router.svelte';
  import { toasts } from '../../toast.svelte';
  import { transcodeLive } from '../../transcode/live.svelte';
  import { consumersOf, fpsText, idleHint, pipelineText, speedText, type TcStatus, type TranscoderState } from '../../transcode/types';
  import ConfirmButton from '../ConfirmButton.svelte';
  import EmptyState from '../EmptyState.svelte';
  import Icon from '../Icon.svelte';
  import StateBadge from './StateBadge.svelte';

  /** Entries of the draft that are not stored yet (they have no status). */
  let { unsaved = [] }: { unsaved?: { id: string; source?: string }[] } = $props();

  type Row = { id: string; source: string; status?: TcStatus; state: TranscoderState | 'unsaved' };

  const rows = $derived.by((): Row[] => {
    const out: Row[] = transcodeLive.list.map((t) => ({ id: t.id, source: t.source, status: t, state: t.state }));
    for (const u of unsaved) if (!out.some((r) => r.id === u.id)) out.push({ id: u.id, source: u.source ?? '', state: 'unsaved' });
    return out;
  });

  let busy = $state<string | null>(null);
  async function restart(id: string) {
    busy = id;
    try {
      await transcodeLive.restart(id);
      toasts.show('ok', `Transcoder ${id} restarting.`);
    } catch (e) {
      toasts.show('bad', `Transcoder ${id} not restarted: ${errorText(e)}`);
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

{#if rows.length > 0}
<div class="panel scroll">
  <table class="tbl" aria-label="Transcoders">
    <thead>
      <tr>
        <th>Transcoder</th>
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
      {#each rows as r (r.id)}
        {@const t = r.status}
        {@const err = lastError(t)}
        <tr data-id={r.id}>
          <td>
            <a class="id mono" href={transcoderHref(r.id)}>{r.id}</a>
            <div class="t-small">reads {#if r.source}<a href={streamHref(r.source)}>{r.source}</a>{:else}-{/if}</div>
          </td>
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
                  {@const users = consumersOf(live.configRaw, t.id, rd.id)}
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
          <td class="acts">
            {#if t && auth.canOperate}
              <ConfirmButton label="Restart" confirmText="Restart {r.id}?" busy={busy === r.id} small onconfirm={() => restart(r.id)}>
                {#snippet icon()}<Icon name="restart" size={14} />{/snippet}
              </ConfirmButton>
            {/if}
            <a class="btn small" href={transcoderHref(r.id)}>Open</a>
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>
{:else if !transcodeLive.loaded}
  <p class="quiet" aria-busy="true">Loading the transcoders.</p>
{:else if transcodeLive.unavailable}
  <EmptyState title="This server runs no transcoders." />
{:else}
  <EmptyState title="No transcoders." text="A transcoder decodes a stream once and encodes a ladder of renditions with ffmpeg. Create a ladder to make one with its renditions, or add a transcoder." />
{/if}
{#if transcodeLive.error}<p class="t-small loaderr">The status could not be read: {transcodeLive.error}</p>{/if}

<style>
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
    max-width: 22ch;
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
    white-space: nowrap;
  }
  .acts :global(*) {
    vertical-align: middle;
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
