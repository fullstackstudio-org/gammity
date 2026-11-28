<script lang="ts">
  // What is on air and what follows on one EPG channel. It asks the server once, again when the
  // programme on air ends, and at least every minute, so the block stays right without a socket.
  import type { EpgNowNext } from '../api-types';
  import { api, ApiFailure } from '../api';
  import { firstText, span } from '../epg';

  let { source, channel }: { source: string; channel: string } = $props();

  let data = $state<EpgNowNext | null>(null);
  let problem = $state<string | null>(null);

  $effect(() => {
    const path = `/epg/channels/${encodeURIComponent(channel)}/now?source=${encodeURIComponent(source)}`;
    let alive = true;
    let timer: number | undefined;

    async function load() {
      try {
        const next = await api.get<EpgNowNext>(path);
        if (!alive) return;
        data = next;
        problem = null;
        // Look again when the programme on air ends (or in a minute at the latest).
        const end = next.now ? Date.parse(next.now.stop) : Number.NaN;
        const wait = Number.isNaN(end) ? 60_000 : Math.min(60_000, Math.max(1500, end - Date.now() + 1000));
        timer = window.setTimeout(load, wait);
      } catch (e) {
        if (!alive) return;
        data = null;
        problem =
          e instanceof ApiFailure && e.status === 404
            ? `The guide has no channel ${channel} in source ${source}.`
            : 'The guide could not be read.';
        timer = window.setTimeout(load, 30_000);
      }
    }
    void load();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  });
</script>

<div class="nownext" aria-label="Programme guide">
  {#if problem}
    <span class="t-small">{problem}</span>
  {:else if data}
    <div class="slot">
      <span class="when">Now</span>
      {#if data.now}
        <span class="what">{firstText(data.now.titles)}</span>
        <span class="t-small num">{span(data.now)}</span>
      {:else}
        <span class="t-small">Nothing on air in the guide</span>
      {/if}
    </div>
    <div class="slot">
      <span class="when">Next</span>
      {#if data.next}
        <span class="what">{firstText(data.next.titles)}</span>
        <span class="t-small num">{span(data.next)}</span>
      {:else}
        <span class="t-small">Nothing planned</span>
      {/if}
    </div>
  {:else}
    <span class="t-small">Loading the guide.</span>
  {/if}
</div>

<style>
  .nownext {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 28px;
    margin-top: 8px;
    font-size: 14px;
  }
  .slot {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px 8px;
    min-width: 0;
  }
  .when {
    color: var(--muted);
    font-size: 12px;
    font-weight: 600;
    letter-spacing: 0.04em;
    text-transform: uppercase;
  }
  .what {
    font-weight: 600;
    overflow-wrap: anywhere;
  }
</style>
