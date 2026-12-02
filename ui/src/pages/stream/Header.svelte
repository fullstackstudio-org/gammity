<script lang="ts">
  // The part of the header every tab shares: the state of the stream in one pill ("On air for
  // 2 h 14 min", "Off air: no signal"), three facts in one line, and the actions: Restart, Preview
  // (a dialog with the picture and the play addresses) and a menu (Duplicate, Turn off, Rename ID,
  // Delete).
  import { auth } from '../../lib/auth.svelte';
  import { bitrate, duration, int } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import { muxHref, newStreamHref, streamHref } from '../../lib/router.svelte';
  import { depthWords, firstVideo, qualityClass } from '../../lib/mediainfo';
  import { setStreamEnabled, switchReason } from '../../lib/streamactions';
  import CaBadge from '../../lib/components/CaBadge.svelte';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import NowNext from '../../lib/components/NowNext.svelte';
  import PlayEmbed from '../../lib/components/PlayEmbed.svelte';
  import PlayUrls from '../../lib/components/PlayUrls.svelte';
  import PreviewFrame from '../../lib/components/PreviewFrame.svelte';
  import QualityBadge from '../../lib/components/QualityBadge.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import type { StreamState } from './state.svelte';

  let { st, ondelete }: { st: StreamState; ondelete: () => void } = $props();
  const row = $derived(st.row);

  const tints = { onair: 'var(--onair-tint)', error: 'var(--alarm-tint)', starting: 'var(--wait-tint)', idle: 'var(--wait-tint)', off: 'var(--off-tint)' } as const;
  /** The state in the words of the operator; "Off air" is what the old "Error" meant for a stream. */
  const word = $derived.by(() => {
    if (!row) return '';
    switch (row.status) {
      case 'onair':
        return row.online_since_ms ? `On air for ${duration((live.now - row.online_since_ms) / 1000)}` : 'On air';
      case 'error':
        return row.issue ? `Off air: ${row.issue}` : 'Off air';
      case 'starting':
        return 'Waiting for signal';
      case 'idle':
        return 'Idle, starts when someone watches';
      default:
        return 'Turned off';
    }
  });

  /** SD, HD, FHD or UHD from the picture the stream sends; known once the Overview has read the media info. */
  const picture = $derived.by(() => {
    const v = firstVideo(st.media.data?.output.tracks ?? []);
    const cls = qualityClass(v?.width, v?.height);
    return cls && v ? { cls, size: v.width && v.height ? `${v.width}x${v.height}` : '' } : null;
  });
  /** How far back the archive reaches, while it holds anything. */
  const depth = $derived(row?.dvr?.from_ms ? depthWords((live.now - row.dvr.from_ms) / 1000) : null);

  const canEdit = $derived(auth.canAdmin && live.canEditConfig);
  let menuOpen = $state(false);
  let previewOpen = $state(false);
  let wrap = $state<HTMLDivElement>();
  function away(e: PointerEvent) {
    if (menuOpen && wrap && !wrap.contains(e.target as Node)) menuOpen = false;
  }
  function esc(e: KeyboardEvent) {
    if (menuOpen && e.key === 'Escape') {
      e.stopPropagation();
      menuOpen = false;
    }
  }
</script>

<svelte:window onpointerdown={away} />

{#if row}
  <div class="idline">
    <span class="mono">{row.id}</span>
    {#each row.tags as t (t)}<span class="tag">{t}</span>{/each}
    <CaBadge ca={row.ca} />
    <QualityBadge quality={row.quality} />
  </div>

  <div class="statusline">
    <span class="pill" style:background={tints[row.status]} role="status">
      <StatusMark status={row.status} word={false} />
      <span>{word}</span>
    </span>
    {#if picture}
      <span class="class" title="The picture the stream sends: {picture.size}" data-picture-class={picture.cls}>{picture.cls}</span>
    {/if}
    <span class="facts num">
      <span title="Bit rate of the stream that is sent">{row.status === 'off' ? '-' : bitrate(row.bitrate_bps)} out</span>
      <span title="Bit rate of the input on air">{row.status === 'off' ? '-' : bitrate(row.input_bitrate_bps)} in</span>
      {#if depth}<a class="depth" href={streamHref(st.id, 'archive')} title="How far back the archive reaches">DVR {depth}</a>{/if}
      <span>{int(row.sessions)} {row.sessions === 1 ? 'viewer' : 'viewers'}</span>
      <span class:bad={row.cc_errors_1m > 0}>CC {int(row.cc_errors_1m)}/min</span>
    </span>
    <span class="sp"></span>
    <div class="actions">
      {#if auth.canOperate}
        <ConfirmButton
          label="Restart"
          confirmText="Restart this stream?"
          busy={st.restarting}
          disabled={!row.enabled}
          title={row.enabled ? 'Restart the stream task and its inputs' : 'The stream is off'}
          onconfirm={() => void st.restart()}
        >
          {#snippet icon()}<Icon name="restart" size={15} />{/snippet}
        </ConfirmButton>
      {/if}
      <button type="button" class="btn" onclick={() => (previewOpen = true)}><Icon name="play" size={15} /> Preview</button>
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="more" bind:this={wrap} onkeydown={esc}>
        <button type="button" class="btn icon" aria-label="More actions" aria-haspopup="menu" aria-expanded={menuOpen} onclick={() => (menuOpen = !menuOpen)}>
          <Icon name="more" size={16} />
        </button>
        {#if menuOpen}
          <div class="menu float" role="menu">
            {#if canEdit}<a role="menuitem" href={newStreamHref(st.id)} onclick={() => (menuOpen = false)}><Icon name="copy" size={15} /> Duplicate</a>{/if}
            {#if auth.canOperate}
              <button
                type="button"
                role="menuitem"
                disabled={switchReason() !== undefined}
                title={switchReason()}
                onclick={() => {
                  menuOpen = false;
                  void setStreamEnabled(st.id, row.name, !row.enabled);
                }}
              >
                {row.enabled ? 'Turn off' : 'Turn on'}
              </button>
            {/if}
            {#if canEdit}
              <button
                type="button"
                role="menuitem"
                onclick={() => {
                  menuOpen = false;
                  st.renameRequest = true;
                  if (!window.location.hash.endsWith(encodeURIComponent(st.id))) window.location.hash = `#/streams/${encodeURIComponent(st.id)}`;
                }}
              >
                Rename ID
              </button>
              <button
                type="button"
                role="menuitem"
                class="danger"
                onclick={() => {
                  menuOpen = false;
                  ondelete();
                }}
              >
                <Icon name="trash" size={15} /> Delete
              </button>
            {/if}
          </div>
        {/if}
      </div>
    </div>
  </div>

  {#if st.used.length > 0}
    <div class="usedin t-meta">
      Used in {st.used.length === 1 ? 'multiplex' : 'multiplexes'}
      {#each st.used as u, i (`${u.id}-${u.serviceId}`)}
        <a href={muxHref(u.id)}>{u.name}</a> <span class="num">(service {u.serviceId})</span>{i < st.used.length - 1 ? ', ' : ''}
      {/each}
    </div>
  {/if}
  {#if st.guide}<NowNext source={st.guide.source} channel={st.guide.channel} />{/if}

  <Modal title="Preview of {row.name}" bind:open={previewOpen} wide>
    <div class="pv">
      <PreviewFrame {row} large />
      <PlayEmbed urls={st.urls} />
      <details>
        <summary>All addresses</summary>
        <PlayUrls urls={st.urls} outputs={st.detail?.outputs ?? []} />
      </details>
    </div>
    {#snippet footer()}
      <span class="sp"></span>
      <button type="button" class="btn" onclick={() => (previewOpen = false)}>Close</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .idline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-1) var(--s-2);
    color: var(--ink-2);
  }
  .statusline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-4);
    margin-top: var(--s-2);
  }
  .pill {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    padding: 4px 12px 4px 10px;
    border-radius: var(--r-pill);
    font-weight: 500;
  }
  .facts {
    display: inline-flex;
    gap: var(--s-4);
    color: var(--ink-2);
  }
  .class {
    padding: 1px 8px;
    border: 1px solid var(--navy-edge);
    border-radius: var(--r-control);
    background: var(--navy-tint);
    color: var(--navy);
    font-size: var(--t-meta);
    font-weight: 600;
    letter-spacing: 0.02em;
  }
  .depth {
    color: inherit;
  }
  .facts {
    flex-wrap: wrap;
  }
  .facts .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .sp {
    flex: 1;
  }
  .actions {
    display: flex;
    align-items: center;
    gap: var(--s-2);
  }
  .more {
    position: relative;
  }
  .menu {
    position: absolute;
    right: 0;
    top: calc(100% + 4px);
    z-index: 30;
    display: flex;
    flex-direction: column;
    min-width: 170px;
    padding: var(--s-1);
  }
  .menu a,
  .menu button {
    all: unset;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    gap: var(--s-2);
    padding: 7px var(--s-3);
    border-radius: 4px;
    cursor: pointer;
    color: var(--ink);
  }
  .menu a:hover,
  .menu button:hover:not(:disabled) {
    background: var(--frame-bg);
  }
  .menu a:focus-visible,
  .menu button:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .menu button:disabled {
    color: var(--ink-3);
    cursor: default;
  }
  .menu .danger {
    color: var(--alarm);
  }
  .usedin {
    margin-top: var(--s-2);
  }
  .pv {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  summary {
    cursor: pointer;
    font-weight: 500;
  }
</style>
