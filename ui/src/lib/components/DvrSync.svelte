<script lang="ts">
  // Catch-up that comes over the gammity link, on the archive panel of a stream: relayed to the
  // upstream on request ("Relay"), or kept as a byte-identical copy ("Copy"), with how far behind
  // the copy is. States of a copy are named for what the operator can do about them.
  import type { DvrSyncInfo } from '../api-types';
  import { bytes, int } from '../format';
  import { lagText } from '../link';

  let { sync, remote = 0 }: { sync: DvrSyncInfo; remote?: number } = $props();

  const STATE: Record<string, { word: string; tone: 'ok' | 'warn' | 'bad' | 'idle'; advice?: string }> = {
    starting: { word: 'Starting', tone: 'idle' },
    syncing: { word: 'Catching up', tone: 'warn' },
    live: { word: 'Up to date', tone: 'ok' },
    paused: { word: 'Paused', tone: 'warn', advice: 'The copy is paused (disk pressure or a transfer limit). It resumes by itself.' },
    not_shared: { word: 'Not shared by the upstream', tone: 'bad', advice: 'The upstream does not let this server copy its archive. Ask its owner to add the archive copy to what this server may read.' },
    provider_incompatible: { word: 'Upstream too old', tone: 'bad', advice: 'The upstream does not offer archive copies. Update it, or use relayed catch-up.' },
    unavailable: { word: 'Upstream unavailable', tone: 'bad', advice: 'The upstream cannot be reached. The copy continues when it is back.' },
    error: { word: 'Error', tone: 'bad' },
  };
  const mode = $derived(sync.mode === 'mirror' ? 'Copy of the upstream archive' : sync.mode === 'proxy' ? 'Relayed to the upstream' : 'Repair from the upstream');
  const state = $derived(sync.mode === 'mirror' ? (STATE[sync.state ?? ''] ?? { word: sync.state ?? '-', tone: 'idle' as const }) : null);
</script>

<section class="sync" aria-label="Catch-up from the link" data-dvr-sync={sync.mode}>
  <h3>Catch-up from the link</h3>
  <dl>
    <div><dt>How</dt><dd>{mode}</dd></div>
    <div><dt>From</dt><dd class="mono">{sync.provider ?? 'no upstream offers it now'}</dd></div>
    {#if state}
      <div><dt>Copy</dt><dd class="tone {state.tone}" data-sync-state={sync.state}>{state.word}</dd></div>
      {#if sync.lag_s !== null && sync.lag_s !== undefined}
        <div><dt>Behind the upstream</dt><dd class="num" data-sync-lag>{lagText(sync.lag_s)}</dd></div>
      {/if}
      {#if sync.bytes_behind}
        <div><dt>Still to copy</dt><dd class="num">{bytes(sync.bytes_behind)}</dd></div>
      {/if}
      {#if (sync.diverged ?? 0) > 0}
        <div><dt>Differing copies</dt><dd class="num bad">{int(sync.diverged ?? 0)} <span class="t-small">kept as they are, never rewritten</span></dd></div>
      {/if}
    {:else if remote > 0}
      <div><dt>Ranges at the upstream</dt><dd class="num">{int(remote)}</dd></div>
    {/if}
  </dl>
  {#if state?.advice}<p class="t-meta">{state.advice}</p>{/if}
  {#if sync.error}<p class="t-meta bad">{sync.error}</p>{/if}
</section>

<style>
  .sync {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    margin-top: var(--s-3);
  }
  h3 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  p {
    margin: 0;
  }
  dl {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: var(--s-2) var(--s-4);
    margin: 0;
  }
  dt {
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  dd {
    margin: 0;
    font-weight: 500;
  }
  .tone.ok {
    color: var(--onair);
  }
  .tone.warn {
    color: var(--warn);
  }
  .tone.bad,
  .bad {
    color: var(--alarm);
  }
</style>
