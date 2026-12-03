<script lang="ts">
  // The rows of the Transcoded streams list, in the row design of the Streams list: the name with
  // its kind and state, the source, the pipeline (encoder on its device, decoder), the performance
  // (frame rate, speed with a sparkline, restarts), the renditions and, only when there is one,
  // the last error. Restart and the menu sit on the right as icons. The summary strip and the
  // toolbar are the page's; the status is polled every two seconds (`GET /transcoders`).
  import { auth } from '../../auth.svelte';
  import { errorText } from '../../api';
  import { duration } from '../../format';
  import { live } from '../../live.svelte';
  import { streamHref, transcoderHref } from '../../router.svelte';
  import { modelLabel, modelOf, rowName, type TcRow } from '../../transcode/overview';
  import { toasts } from '../../toast.svelte';
  import { transcodeLive } from '../../transcode/live.svelte';
  import { fpsText, idleHint, pipelineText, speedText, STATE_META, type TcStatus } from '../../transcode/types';
  import EmptyState from '../EmptyState.svelte';
  import Icon from '../Icon.svelte';
  import Sparkline from '../Sparkline.svelte';

  let {
    rows,
    total,
    onconvert,
    oncreate,
  }: {
    /** The rows to show (filters and search applied). */
    rows: TcRow[];
    /** How many rows there are before filtering; 0 shows the empty state. */
    total: number;
    /** Offers "Convert to stream transcoding" on a row of the separate model. */
    onconvert?: (id: string) => void;
    /** Opens "New transcoded stream"; the empty state offers it as its action. */
    oncreate?: () => void;
  } = $props();

  const CHIPS = 4;

  let busy = $state<string | null>(null);
  let menuFor = $state<string | null>(null);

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

  const toneOf = (state: string) => (state === 'unsaved' ? 'muted' : STATE_META[state as keyof typeof STATE_META].tone);
  const wordOf = (state: string) => (state === 'unsaved' ? 'Not saved yet' : STATE_META[state as keyof typeof STATE_META].label);
  const since = (t: TcStatus | undefined) => (t && t.state === 'running' && t.since_ms ? `for ${duration((live.now - t.since_ms) / 1000)}` : '');

  function away(e: PointerEvent) {
    if (menuFor !== null && !(e.target as Element).closest('.menuwrap')) menuFor = null;
  }

  /** The whole row opens the transcoded stream, like a stream row; links, buttons and menus keep their own click. */
  function rowClick(e: MouseEvent, href: string) {
    if ((e.target as HTMLElement).closest('a, button, input, select, [role="menu"]')) return;
    if (window.getSelection()?.toString()) return;
    location.href = href;
  }
</script>

<svelte:window onpointerdown={away} />

{#if total > 0}
  <div class="list">
    <table class="rl" aria-label="Transcoded streams">
      <thead>
        <tr>
          <th style="width: 24%">Transcoded stream</th>
          <th style="width: 17%">Source</th>
          <th style="width: 19%">Pipeline</th>
          <th style="width: 17%">Performance</th>
          <th>Renditions</th>
          <th class="rl-act"><span class="sr-only">Actions</span></th>
        </tr>
      </thead>
      <tbody>
        {#each rows as r (r.id)}
          {@const t = r.status}
          {@const err = lastError(t)}
          {@const inline = r.kind === 'inline' && !!r.stream}
          {@const href = inline ? streamHref(rowName(r), 'transcoding') : transcoderHref(r.id)}
          {@const hint = t ? idleHint(t.state) : null}
          {@const readers = (t?.renditions ?? []).reduce((n, x) => n + x.subscribers, 0)}
          <tr class="rl-click" data-id={r.id} data-kind={modelOf(r)} onclick={(e) => rowClick(e, href)}>
            <td class="rl-name-cell">
              <div class="rl-stack">
                <a class="rl-name mono" {href} title={r.id}>{rowName(r)}</a>
                <span class="rl-meta" data-model={modelOf(r)}>{modelLabel(modelOf(r))}</span>
                <span class="rl-state k-{toneOf(r.state)}" data-state={r.state}>
                  <svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true">
                    {#if toneOf(r.state) === 'ok'}
                      <circle cx="5" cy="5" r="4.5" fill="currentColor" />
                    {:else if toneOf(r.state) === 'warn'}
                      <circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.8" />
                    {:else if toneOf(r.state) === 'bad'}
                      <rect x="0.75" y="0.75" width="8.5" height="8.5" fill="currentColor" />
                    {:else}
                      <circle cx="5" cy="5" r="3.2" fill="none" stroke="currentColor" stroke-width="1.4" />
                    {/if}
                  </svg>
                  <strong>{wordOf(r.state)}</strong>
                  {#if since(t)}<span class="rl-since num">{since(t)}</span>{/if}
                </span>
                {#if err}<span class="rl-why" title={err}>{err}</span>{:else if hint}<span class="rl-meta" title={hint}>{hint}</span>{/if}
              </div>
            </td>
            <td>
              <div class="rl-stack">
                <span class="rl-kv"><span class="k">Reads</span>
                  {#if inline}<a href={streamHref(rowName(r))}>{rowName(r)}</a>{:else if r.source}<a href={streamHref(r.source)}>{r.source}</a>{:else}<span class="rl-muted">-</span>{/if}
                </span>
                {#if t}<span class="rl-kv num"><span class="k">Readers</span> {readers}</span>{/if}
              </div>
            </td>
            <td>
              <div class="rl-stack">
                {#if t && (t.state === 'running' || t.hw)}
                  <span class="rl-kv"><span class="k">Encoder</span> <span class="mono">{pipelineText(t)}</span></span>
                {:else}<span class="rl-kv rl-muted">No pipeline yet</span>{/if}
                {#if t?.decoder}
                  <span class="rl-kv"><span class="k">Decoder</span> <span class="mono">{t.decoder}</span></span>
                  {#if t.sw_hops.length > 0}
                    <span class="rl-kv" title="Frames go through system memory here: {t.sw_hops.join(', ')}"><span class="warn">{t.sw_hops.length} software {t.sw_hops.length === 1 ? 'hop' : 'hops'}</span></span>
                  {/if}
                {/if}
              </div>
            </td>
            <td>
              <div class="rl-stack">
                <span class="rl-kv num"><span class="k">FPS</span> {fpsText(t?.progress?.fps)}</span>
                <span class="rl-kv num">
                  <span class="k">Speed</span>
                  <span class:warn={(t?.progress?.speed ?? 1) < 0.97 && t?.state === 'running'}>{speedText(t?.progress?.speed)}</span>
                  {#if (transcodeLive.speeds[r.id]?.length ?? 0) > 1}
                    <span class="rl-spark"><Sparkline values={transcodeLive.speeds[r.id]} width={64} height={14} color="var(--navy)" label="Speed, last minute" /></span>
                  {/if}
                </span>
                <span class="rl-kv num"><span class="k">Restarts</span> <span class:warn={(t?.restarts ?? 0) > 0}>{t?.restarts ?? '-'}</span></span>
              </div>
            </td>
            <td>
              {#if t && t.renditions.length > 0}
                <div class="rl-chips">
                  {#each t.renditions.slice(0, CHIPS) as rd (rd.id)}
                    <span class="tag kind" title="{rd.encoder ?? 'no encoder yet'}, {rd.subscribers} {rd.subscribers === 1 ? 'reader' : 'readers'}">{rd.id}</span>
                  {/each}
                  {#if t.renditions.length > CHIPS}<span class="rl-meta" title={t.renditions.slice(CHIPS).map((x) => x.id).join(', ')}>+{t.renditions.length - CHIPS}</span>{/if}
                </div>
              {:else}<span class="rl-muted">-</span>{/if}
            </td>
            <td class="rl-act">
              <div class="rl-acts">
                {#if t && auth.canOperate}
                  <button type="button" class="rl-ibtn" title="Restart {rowName(r)}" aria-label="Restart {rowName(r)}" disabled={busy === r.id} onclick={() => void restart(r.id)}>
                    <Icon name="restart" size={17} />
                  </button>
                {/if}
                <a class="rl-ibtn" {href} title="Open {rowName(r)}" aria-label="Open {rowName(r)}"><Icon name="external" size={17} /></a>
                {#if !inline && onconvert && r.state !== 'unsaved'}
                  <span class="menuwrap">
                    <button type="button" class="rl-ibtn" aria-label="More for {r.id}" aria-expanded={menuFor === r.id} onclick={() => (menuFor = menuFor === r.id ? null : r.id)}>
                      <Icon name="more" size={17} />
                    </button>
                    {#if menuFor === r.id}
                      <div class="float menu" role="menu">
                        <button type="button" role="menuitem" onclick={() => { menuFor = null; onconvert(r.id); }}>Convert to stream transcoding</button>
                      </div>
                    {/if}
                  </span>
                {/if}
              </div>
            </td>
          </tr>
        {/each}
        {#if rows.length === 0}
          <tr class="none"><td colspan="6">No transcoded stream matches.</td></tr>
        {/if}
      </tbody>
    </table>
  </div>
{:else if !transcodeLive.loaded}
  <p class="quiet" aria-busy="true">Loading the transcoded streams.</p>
{:else if transcodeLive.unavailable}
  <EmptyState art="transcoded" title="This server runs no transcoding." />
{:else}
  <EmptyState
    art="transcoded"
    title="No transcoded streams yet."
    text="Pick a source stream and get new streams from it in other sizes or codecs, encoded once with ffmpeg."
  >
    {#if oncreate}
      <button type="button" class="btn primary" onclick={oncreate}><Icon name="plus" size={15} /> New transcoded stream</button>
    {/if}
  </EmptyState>
{/if}
{#if transcodeLive.error}<p class="t-small loaderr">The status could not be read: {transcodeLive.error}</p>{/if}

<style>
  .list {
    overflow-x: auto;
  }
  .none td {
    text-align: center;
    color: var(--ink-3);
    padding: var(--s-5);
  }
  .menuwrap {
    position: relative;
    display: inline-block;
  }
  .menu {
    position: absolute;
    z-index: 20;
    padding: 4px 0;
    right: 0;
    top: calc(100% + 4px);
  }
  .menu button {
    all: unset;
    display: block;
    padding: 6px 12px;
    cursor: pointer;
    white-space: nowrap;
    font-size: var(--t-body);
  }
  .menu button:hover {
    background: var(--navy-tint);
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
  tr.rl-click {
    cursor: pointer;
  }
</style>
