<script lang="ts">
  // Every address a stream can be watched or received on, one row each: protocol badge (with a
  // check while the output runs), the address and a copy button. Grouped by how it is reached.
  import type { OutputInfo } from '../api-types';
  import { copyText } from '../clipboard';
  import { GROUP_TITLE, type PlayGroup, type PlayUrl } from '../playurls';
  import Icon from './Icon.svelte';

  let { urls, outputs = [] }: { urls: PlayUrl[]; outputs?: OutputInfo[] } = $props();

  const groups = $derived(
    (['web', 'srt', 'rtmp', 'rtsp', 'push'] as PlayGroup[])
      .map((group) => ({ group, rows: urls.filter((u) => u.group === group) }))
      .filter((g) => g.rows.length > 0),
  );

  const stateOf = (u: PlayUrl) => outputs.find((o) => o.id === u.output)?.state;
  const running = (u: PlayUrl) => u.enabled && stateOf(u) === 'running';
  const stateText = (u: PlayUrl) => (!u.enabled ? 'disabled' : (stateOf(u) ?? 'not running'));
</script>

<section class="panel urls" aria-label="Playback addresses">
  <div class="panel-head">Playback addresses</div>
  {#each groups as g (g.group)}
    <h3>{GROUP_TITLE[g.group]}</h3>
    <ul>
      {#each g.rows as u (`${u.output}-${u.protocol}`)}
        <li>
          <span class="badge" class:run={running(u)} title="Output {u.output}: {stateText(u)}">
            {#if running(u)}<Icon name="check" size={13} />{/if}
            {u.protocol}
          </span>
          <code class="url" title={u.url}>{u.url}</code>
          <button type="button" class="copy" aria-label="Copy the {u.protocol} address of output {u.output}" title="Copy" onclick={() => void copyText(u.url, `${u.protocol} address copied.`)}>
            <Icon name="copy" size={15} />
          </button>
        </li>
      {/each}
    </ul>
  {:else}
    <p class="none">This stream has no outputs that listen or send to an address. Add one below.</p>
  {/each}
</section>

<style>
  .urls h3 {
    margin: 0;
    padding: 9px 16px 5px;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--muted);
    background: var(--surface);
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: grid;
    grid-template-columns: 96px minmax(0, 1fr) auto;
    align-items: center;
    gap: 12px;
    padding: 6px 16px;
    border-top: 1px solid var(--line);
  }
  .badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 5px;
    justify-self: start;
    min-width: 72px;
    box-sizing: border-box;
    padding: 2px 9px;
    border: 1px solid var(--line);
    border-radius: 4px;
    background: var(--surface-2);
    color: var(--muted);
    font-size: 12px;
    font-weight: 600;
    white-space: nowrap;
  }
  .badge.run {
    border-color: color-mix(in srgb, var(--onair) 45%, var(--line));
    background: color-mix(in srgb, var(--onair) 9%, var(--surface));
    color: var(--onair);
  }
  .url {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 12.5px;
    color: var(--ink);
  }
  .copy {
    all: unset;
    box-sizing: border-box;
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border-radius: 4px;
    color: var(--muted);
    cursor: pointer;
  }
  .copy:hover {
    background: var(--surface-2);
    color: var(--accent);
  }
  .copy:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .none {
    margin: 0;
    padding: 14px 16px;
    color: var(--muted);
  }
</style>
