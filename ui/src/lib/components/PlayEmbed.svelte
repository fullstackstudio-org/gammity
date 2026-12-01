<script lang="ts">
  // Under the preview of a stream: tabs for the ways to watch it in a player (HLS, DASH, HTTP-TS),
  // each with the address and, where a web player can use it, the embed code with a copy button.
  import { copyText } from '../clipboard';
  import { embedCode, type PlayUrl } from '../playurls';
  import Icon from './Icon.svelte';

  let { urls }: { urls: PlayUrl[] } = $props();

  const ORDER = ['HLS', 'Player', 'DASH', 'HTTP-TS'];
  const players = $derived(
    urls
      .filter((u) => u.group === 'web' && u.protocol !== 'JPEG' && u.enabled)
      .sort((a, b) => ORDER.indexOf(a.protocol) - ORDER.indexOf(b.protocol)),
  );
  let picked = $state<string | null>(null);
  const current = $derived(players.find((u) => u.protocol === picked) ?? players[0]);
  const code = $derived(current ? embedCode(current.protocol, current.url) : null);
</script>

{#if current}
  <div class="embed">
    <div class="tabs" role="tablist" aria-label="Player">
      {#each players as u (u.protocol)}
        <button
          type="button"
          role="tab"
          aria-selected={u.protocol === current.protocol}
          class:active={u.protocol === current.protocol}
          onclick={() => (picked = u.protocol)}>{u.protocol}</button
        >
      {/each}
    </div>
    <div class="row">
      <label class="lbl" for="embed-url">Address</label>
      <input id="embed-url" class="field mono" readonly value={current.url} onfocus={(e) => e.currentTarget.select()} />
      <button type="button" class="btn" aria-label="Copy the address" onclick={() => void copyText(current.url, 'Address copied.')}>
        <Icon name="copy" size={15} />
      </button>
    </div>
    {#if code}
      <div class="row">
        <label class="lbl" for="embed-code">Embed code</label>
        <textarea id="embed-code" class="field mono" readonly rows={current.protocol === 'DASH' ? 4 : 2} value={code} onfocus={(e) => e.currentTarget.select()}></textarea>
        <button type="button" class="btn" aria-label="Copy the embed code" onclick={() => void copyText(code, 'Embed code copied.')}>
          <Icon name="copy" size={15} />
        </button>
      </div>
      <p class="note">
        {current.protocol === 'HLS'
          ? 'Plays natively in Safari; other browsers need an HLS player library such as hls.js.'
          : current.protocol === 'Player'
            ? 'A light player page that needs nothing from other sites. Another site can only frame it when its origin is in Settings > Network > Cross-origin and proxies (embed origins). Add ?token=… for a stream that needs one, and ?tracks=a2 or ?from=-300 to choose tracks or start in the archive.'
            : 'Uses the dash.js player, loaded from its own site.'}
      </p>
    {:else}
      <p class="note">Open this address in a media player such as VLC or ffplay.</p>
    {/if}
  </div>
{/if}

<style>
  .embed {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .tabs {
    display: flex;
    gap: 2px;
    border-bottom: 1px solid var(--line);
  }
  .tabs button {
    all: unset;
    box-sizing: border-box;
    position: relative;
    padding: 6px 12px 8px;
    color: var(--muted);
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
  }
  .tabs button:hover {
    color: var(--ink);
  }
  .tabs button.active {
    color: var(--accent);
  }
  .tabs button.active::after {
    content: '';
    position: absolute;
    left: 6px;
    right: 6px;
    bottom: 0;
    height: 2px;
    background: var(--accent);
  }
  .tabs button:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
  }
  .row {
    display: grid;
    grid-template-columns: 78px minmax(0, 1fr) auto;
    align-items: start;
    gap: 8px;
  }
  .lbl {
    padding-top: 6px;
    color: var(--muted);
    font-size: 12.5px;
  }
  .field {
    min-width: 0;
    resize: none;
    font-size: 12px;
  }
  .note {
    margin: 0;
    color: var(--muted);
    font-size: 12.5px;
  }
</style>
