<script lang="ts">
  // The programmes of the guide that the archive holds, for the shown part of the timeline: one row
  // per programme with its time, how much of it is recorded, and the downloads (TS as recorded, or
  // MP4). The files come from the play listener (`programme` padding of the stream included), so
  // the access rules of the stream decide who may download.
  import type { DvrProgramme } from '../api-types';
  import { clockShort, dateTime, duration } from '../format';
  import Icon from './Icon.svelte';

  let {
    stream,
    base,
    programmes,
    paddingS = 0,
    paddingAfterS = 0,
    activeKey = null,
    onplay,
  }: {
    stream: string;
    /** Scheme, host and port of the play listener. */
    base: string;
    /** The programmes of the shown window, as `GET /streams/{id}/dvr/programmes` lists them. */
    programmes: DvrProgramme[];
    paddingS?: number;
    paddingAfterS?: number;
    /** The programme that plays (its start, as text). */
    activeKey?: string | null;
    onplay?: (p: DvrProgramme) => void;
  } = $props();

  /** Newest first, only what has something recorded. */
  const rows = $derived(programmes.filter((p) => p.recorded !== 'none').sort((a, b) => b.start - a.start));
  const hidden = $derived(programmes.length - rows.length);

  const day = new Intl.DateTimeFormat('en-GB', { weekday: 'short', day: 'numeric', month: 'short' });
  const missing = (p: DvrProgramme) => (p.gaps ?? []).reduce((s, g) => s + (g.to - g.from), 0);
  const fileName = (p: DvrProgramme, ext: string) => {
    const title = (p.title ?? 'programme').replace(/[^\p{L}\p{N}]+/gu, '-').replace(/^-|-$/g, '') || 'programme';
    return `${stream}-${p.start}-${title}.${ext}`;
  };
  const padText = $derived(
    paddingS === 0 && paddingAfterS === 0
      ? 'Downloads hold the programme as the guide times it.'
      : `Downloads start ${duration(paddingS)} early and run ${duration(paddingAfterS)} on.`,
  );
</script>

<section class="progs" aria-label="Programmes" data-testid="archive-programmes">
  <div class="head">
    <h3>Programmes</h3>
    <span class="t-small muted">{padText}</span>
  </div>
  {#if rows.length === 0}
    <p class="t-meta" data-testid="programmes-empty">No recorded programme in the shown part of the timeline.</p>
  {:else}
    <ul class="list">
      {#each rows as p (p.start)}
        {@const gap = missing(p)}
        <li class:active={activeKey === `${p.start}`} data-programme={p.start}>
          <span class="when num">
            <span class="t-small muted">{day.format(new Date(p.start * 1000))}</span>
            {clockShort(p.start * 1000)}–{clockShort(p.stop * 1000)}
          </span>
          <span class="what">
            <span class="title">{p.title ?? 'Untitled'}</span>
            {#if p.recorded === 'partial'}
              <span class="t-small warn" title="Missing {gap > 0 ? duration(gap) : 'a part'} between {dateTime(p.start * 1000)} and {dateTime(p.stop * 1000)}">
                partly recorded{#if gap > 0}, {duration(gap)} missing{/if}
              </span>
            {/if}
          </span>
          <span class="acts">
            {#if onplay && p.url}
              <button type="button" class="btn small" onclick={() => onplay?.(p)} aria-label="Play {p.title ?? 'programme'}"><Icon name="play" size={13} /> Play</button>
            {/if}
            {#if p.clip_url}
              <a class="btn small" href={base + p.clip_url} download={fileName(p, 'ts')} data-download="ts" aria-label="Download {p.title ?? 'programme'} as MPEG-TS">TS</a>
            {/if}
            {#if p.mp4_url}
              <a class="btn small" href={base + p.mp4_url} download={fileName(p, 'mp4')} data-download="mp4" aria-label="Download {p.title ?? 'programme'} as MP4">MP4</a>
            {/if}
          </span>
        </li>
      {/each}
    </ul>
    {#if hidden > 0}
      <p class="t-small muted">{hidden} {hidden === 1 ? 'programme' : 'programmes'} in this part of the guide {hidden === 1 ? 'is' : 'are'} not recorded.</p>
    {/if}
  {/if}
</section>

<style>
  .progs {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--s-2) var(--s-3);
  }
  h3 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  p {
    margin: 0;
  }
  .list {
    list-style: none;
    margin: 0;
    padding: 0;
    max-height: 360px;
    overflow-y: auto;
    border-top: 1px solid var(--line);
  }
  .list li {
    display: grid;
    grid-template-columns: 150px minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--s-3);
    padding: var(--s-2) 0;
    border-bottom: 1px solid var(--line);
  }
  .list li.active .title {
    font-weight: 600;
  }
  .when {
    display: flex;
    gap: var(--s-2);
    align-items: baseline;
    white-space: nowrap;
  }
  .what {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .acts {
    display: flex;
    gap: var(--s-1);
  }
  .muted {
    color: var(--ink-3);
  }
  .warn {
    color: var(--warn);
  }
  @media (max-width: 640px) {
    .list li {
      grid-template-columns: minmax(0, 1fr) auto;
    }
    .when {
      grid-column: 1 / -1;
    }
  }
</style>
