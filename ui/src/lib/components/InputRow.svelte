<script lang="ts">
  // One input of a stream in the Inputs list, on three lines: an icon of its kind, then its type and
  // role ("Primary", "Backup 1", "Fallback") with its state as one badge; its address in mono (cut
  // in the middle, the whole of it on hover, with a copy button); and its live facts in a muted
  // line (bit rate, how long in this state, CC errors, the last reason, the adapter and SNR of a
  // DVB input). The order is quiet on the left; "Switch to", Edit and a menu with Turn off/on and
  // Remove are on the right. The input on air has a tinted background, nothing else.
  import type { InputInfo } from '../api-types';
  import { snrText } from '../adapters';
  import { copyText } from '../clipboard';
  import { bitrate, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { describeItem, inputState, typeWord } from '../streamkeys';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import StableLine from './StableLine.svelte';
  import StatusMark from './StatusMark.svelte';

  type Obj = Record<string, unknown>;

  let {
    item,
    index,
    count,
    li,
    role,
    editable,
    canSwitch,
    busy = false,
    problems = 0,
    onopen,
    onmove,
    onswitch,
    ontoggle,
    onremove,
  }: {
    item: Obj;
    index: number;
    count: number;
    li: InputInfo | undefined;
    /** "Primary", "Backup 1", "Fallback". */
    role: string;
    editable: boolean;
    /** The person may switch inputs by hand (operator or admin). */
    canSwitch: boolean;
    busy?: boolean;
    problems?: number;
    onopen: () => void;
    onmove: (by: -1 | 1) => void;
    onswitch: () => void;
    ontoggle: (on: boolean) => void;
    onremove: () => void;
  } = $props();

  const id = $derived(String(item.id));
  const look = $derived(li ? inputState(li) : { mark: 'off' as const, word: item.enabled === false ? 'Off' : 'Not saved yet', line: 'standby' as const });
  const address = $derived(describeItem(item));
  /** Long addresses keep their start and their end: the middle is what differs least. */
  const shortAddress = $derived(address.length > 64 ? `${address.slice(0, 34)}…${address.slice(-26)}` : address);
  const ICON: Record<string, string> = {
    http: 'src-http',
    hls: 'src-http',
    udp: 'src-udp',
    srt: 'src-srt',
    rtsp: 'src-rtsp',
    rtmp: 'src-rtsp',
    dvb: 'adapter',
    file: 'src-file',
    image: 'src-image',
    gammity: 'src-gammity',
    capture: 'src-capture',
    transcode: 'transcoder',
  };
  const ar = $derived(li?.adapter ? live.adapterRows[li.adapter] : undefined);
  const enabled = $derived(item.enabled !== false);

  let menu = $state(false);
  let confirming = $state(false);
  let menuEl = $state<HTMLDivElement>();
  $effect(() => {
    if (!menu) return;
    const close = (e: Event) => {
      if (menuEl && !menuEl.contains(e.target as Node)) menu = false;
    };
    const esc = (e: KeyboardEvent) => {
      if (e.key === 'Escape') menu = false;
    };
    window.addEventListener('pointerdown', close);
    window.addEventListener('keydown', esc);
    return () => {
      window.removeEventListener('pointerdown', close);
      window.removeEventListener('keydown', esc);
    };
  });
</script>

<li class="irow" class:active={li?.active} class:off={!enabled} class:failed={look.line === 'failed' && enabled}>
  <span class="order">
    <span class="n num" aria-hidden="true">{index + 1}</span>
    {#if editable && count > 1}
      <span class="arrows">
        <button type="button" class="ib" disabled={index === 0} aria-label="Move input {id} up" onclick={() => onmove(-1)}><Icon name="up" size={14} /></button>
        <button type="button" class="ib" disabled={index === count - 1} aria-label="Move input {id} down" onclick={() => onmove(1)}><Icon name="down" size={14} /></button>
      </span>
    {/if}
  </span>
  <span class="ico" aria-hidden="true"><Icon name={ICON[String(item.type)] ?? 'streams'} size={22} /></span>
  <div class="body">
    <div class="l1">
      <button type="button" class="title" onclick={onopen} aria-label="Edit input {id}">
        {typeWord(String(item.type))} <span class="role">{role}</span> <span class="idt mono">{id}</span>
      </button>
      <span class="badge" data-mark={look.mark}><StatusMark status={look.mark} word={false} /> {look.word}</span>
      {#if problems > 0}<span class="probs" role="status">{problems} {problems === 1 ? 'problem' : 'problems'}</span>{/if}
    </div>
    <div class="l2">
      <span class="addr mono" title={address}>{shortAddress}</span>
      <button type="button" class="ib copy" aria-label="Copy the address of input {id}" title="Copy" onclick={() => void copyText(address, 'Address copied.')}><Icon name="copy" size={14} /></button>
    </div>
    <div class="l3 num">
      {#if li && enabled}
        {#if li.analyzer}<span>{bitrate(li.analyzer.bitrate_bps)}</span>{/if}
        {#if li.health_since_s != null && li.health !== 'stopped'}<span>for {duration(li.health_since_s)}</span>{/if}
        {#if li.analyzer && li.running}<span class:bad={(li.analyzer.cc_errors ?? 0) > 0}>{int(li.analyzer.cc_errors ?? 0)} CC errors</span>{/if}
        {#if li.adapter}<span>Adapter {li.adapter}{ar?.status.signal ? `, SNR ${snrText(ar.status.signal)}` : ''}</span>{/if}
        {#if li.error}<span class="bad" title={li.error}>{li.error}</span>{/if}
        {#if li.stable || li.fetch}<StableLine stable={li.stable} fetch={li.fetch} inline />{/if}
      {:else if !enabled}
        <span>Turned off: never started or switched to.</span>
      {:else}
        <span>Live facts show once the stream is saved.</span>
      {/if}
    </div>
  </div>
  <div class="acts">
    {#if li && li.enabled && !li.active && canSwitch}
      <button type="button" class="btn small" disabled={busy} onclick={onswitch} aria-label="Switch to input {id}">Switch to</button>
    {/if}
    {#if editable}
      <div class="menu" bind:this={menuEl}>
        <button type="button" class="ib more" aria-label="More actions for input {id}" aria-haspopup="menu" aria-expanded={menu} onclick={() => (menu = !menu)}>
          <Icon name="more" size={16} />
        </button>
        {#if menu}
          <div class="pop" role="menu" aria-label="Actions for input {id}">
            <button type="button" role="menuitem" onclick={() => ((menu = false), onopen())}><Icon name="edit" size={15} /> Edit</button>
            <button type="button" role="menuitem" onclick={() => ((menu = false), ontoggle(!enabled))}><Icon name="power" size={15} /> {enabled ? 'Turn off' : 'Turn on'}</button>
            <button type="button" role="menuitem" class="danger" aria-label="Remove input {id}" onclick={() => ((menu = false), (confirming = true))}><Icon name="trash" size={15} /> Remove</button>
          </div>
        {/if}
      </div>
    {/if}
    <button type="button" class="ib open" aria-hidden="true" tabindex="-1" onclick={onopen}><Icon name="chevron" size={16} /></button>
  </div>
  <Modal title="Remove input {id}?" bind:open={confirming}>
    <p class="plain">{role === 'Primary' ? 'The next input becomes the primary one.' : 'It leaves the failover order.'} Nothing is written until you save.</p>
    {#snippet footer()}
      <button type="button" class="btn ghost" onclick={() => (confirming = false)}>Cancel</button>
      <span class="sp"></span>
      <button type="button" class="btn danger solid" data-confirm-action onclick={() => ((confirming = false), onremove())}>Remove input</button>
    {/snippet}
  </Modal>
</li>

<style>
  .irow {
    display: flex;
    align-items: flex-start;
    gap: var(--s-4);
    padding: var(--s-4) var(--s-3);
    border-bottom: 1px solid var(--line);
    transition: background-color 120ms ease;
  }
  .irow:hover {
    background: var(--sunk);
  }
  .irow.active {
    background: var(--navy-tint);
  }
  .order {
    display: flex;
    align-items: center;
    gap: var(--s-1);
    width: 56px;
    flex: none;
    padding-top: 9px;
    color: var(--ink-3);
  }
  .arrows {
    display: flex;
    opacity: 0.55;
  }
  .irow:hover .arrows,
  .arrows:focus-within {
    opacity: 1;
  }
  .ico {
    display: grid;
    place-items: center;
    flex: none;
    width: 40px;
    height: 40px;
    border-radius: var(--r-panel);
    background: var(--frame-bg);
    color: var(--navy);
  }
  .active .ico {
    background: var(--paper);
  }
  .off .ico {
    color: var(--ink-3);
  }
  .body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .l1 {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-1) var(--s-3);
  }
  .title {
    all: unset;
    cursor: pointer;
    font-weight: 600;
    color: var(--ink);
  }
  .title:hover {
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .title:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
    border-radius: 3px;
  }
  .role {
    font-weight: 500;
    color: var(--ink-2);
  }
  .idt {
    font-weight: 400;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .badge {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 1px 10px 1px 8px;
    border-radius: var(--r-pill);
    background: var(--off-tint);
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--ink-2);
  }
  .badge[data-mark='onair'] {
    background: var(--onair-tint);
    color: var(--onair);
  }
  .badge[data-mark='error'] {
    background: var(--alarm-tint);
    color: var(--alarm);
  }
  .badge[data-mark='starting'],
  .badge[data-mark='idle'] {
    background: var(--wait-tint);
    color: var(--wait);
  }
  .probs {
    font-size: var(--t-meta);
    font-weight: 600;
    color: var(--alarm);
  }
  .l2 {
    display: flex;
    align-items: center;
    gap: var(--s-1);
    min-width: 0;
  }
  .addr {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 13px;
    color: var(--ink);
  }
  .l3 {
    display: flex;
    flex-wrap: wrap;
    gap: 2px var(--s-4);
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .l3 .bad {
    color: var(--alarm);
  }
  .acts {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    flex: none;
    padding-top: 4px;
  }
  .ib {
    all: unset;
    cursor: pointer;
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border-radius: var(--r-control);
    color: var(--ink-3);
  }
  .arrows .ib {
    width: 20px;
  }
  .ib:hover:not(:disabled) {
    background: var(--frame-bg);
    color: var(--ink);
  }
  .ib:disabled {
    opacity: 0.3;
    cursor: default;
  }
  .ib:focus-visible {
    outline: 2px solid var(--navy);
  }
  .copy {
    width: 24px;
    height: 24px;
  }
  .menu {
    position: relative;
  }
  .pop {
    position: absolute;
    right: 0;
    top: calc(100% + 4px);
    z-index: 30;
    min-width: 180px;
    padding: 4px;
    display: flex;
    flex-direction: column;
    background: var(--paper);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    box-shadow: var(--shadow-float);
  }
  .pop > button {
    all: unset;
    cursor: pointer;
    display: flex;
    align-items: center;
    gap: var(--s-2);
    padding: 7px 10px;
    border-radius: var(--r-control);
    font-size: var(--t-body);
  }
  .pop > button:hover,
  .pop > button:focus-visible {
    background: var(--frame-bg);
  }
  .pop > button.danger {
    color: var(--alarm);
  }
  .plain {
    margin: 0;
  }
  .sp {
    flex: 1;
  }
  @media (max-width: 640px) {
    .irow {
      flex-wrap: wrap;
      gap: var(--s-2) var(--s-3);
      padding: var(--s-3) var(--s-2);
    }
    .order {
      width: auto;
    }
    .acts {
      width: 100%;
      justify-content: flex-end;
    }
  }
</style>
