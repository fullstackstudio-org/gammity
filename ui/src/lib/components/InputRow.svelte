<script lang="ts">
  // One input of a stream in the Inputs list: a quiet row on a grid, like the rows of the Outputs
  // tab. Columns: priority (with the reorder arrows on hover), status dot and word, type and role
  // with the address under it (cut at the end, whole on hover, copy button on hover or focus), then
  // bit rate, time in this state and CC errors, and on the right "Switch to", the menu and the
  // chevron. The input on air is marked by its dot and word and a thin ink mark at the left edge.
  // The whole row opens the drawer. Under 960px the three facts wrap under the address.
  import type { InputInfo } from '../api-types';
  import { snrText } from '../adapters';
  import { copyText } from '../clipboard';
  import { bitrate, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { media } from '../media.svelte';
  import { describeItem, inputState, typeWord } from '../streamkeys';
  import { resolveReason, resolveWord } from '../hookview';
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
    external = null,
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
    /** What a hook asks of this input right now ("Preferred by hook x, 4 min left"). */
    external?: string | null;
    onopen: () => void;
    onmove: (by: -1 | 1) => void;
    onswitch: () => void;
    ontoggle: (on: boolean) => void;
    onremove: () => void;
  } = $props();

  const id = $derived(String(item.id));
  const look = $derived(li ? inputState(li) : { mark: 'off' as const, word: item.enabled === false ? 'Off' : 'Not saved yet', line: 'standby' as const });
  const address = $derived(describeItem(item, media.items));
  /** A `stream` input: the stream it takes, shown by name and linked (the id is what is copied). */
  const takes = $derived(item.type === 'stream' && typeof item.stream === 'string' && item.stream !== '' ? item.stream : null);
  const takesName = $derived(takes ? (live.rows[takes]?.name ?? takes) : '');
  const ar = $derived(li?.adapter ? live.adapterRows[li.adapter] : undefined);
  const enabled = $derived(item.enabled !== false);
  /** The state in one short word: "Standby" for both standby kinds, "Failed: reason" for a failed one. */
  const stateWord = $derived(
    look.word.startsWith('Standby') ? 'Standby' : look.word.startsWith('Unavailable') ? look.word.replace('Unavailable', 'Failed') : look.word === 'Error' && li?.error ? `Failed: ${li.error}` : look.word,
  );
  const showFacts = $derived(!!li && enabled);
  /** The hook this input takes its address from, with what became of the last ask. */
  const hook = $derived((item.resolve as { hook?: string } | null | undefined)?.hook || li?.resolve?.hook || '');
  const asked = $derived(li?.resolve);
  const hookBad = $derived(asked?.state === 'failed' || asked?.state === 'stale');
  const ccBad = $derived((li?.analyzer?.cc_errors ?? 0) > 0);
  /** A click on the row itself (not on a button inside it) opens the drawer. */
  function rowClick(e: MouseEvent) {
    if ((e.target as HTMLElement).closest('button, a, input, .pop')) return;
    onopen();
  }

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

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
<li class="irow" class:active={li?.active} class:off={!enabled} class:failed={look.line === 'failed' && enabled} onclick={rowClick}>
  <span class="order">
    <span class="n num" aria-hidden="true">{index + 1}</span>
    {#if editable && count > 1}
      <span class="arrows">
        <button type="button" class="ib" disabled={index === 0} aria-label="Move input {id} up" onclick={() => onmove(-1)}><Icon name="up" size={12} /></button>
        <button type="button" class="ib" disabled={index === count - 1} aria-label="Move input {id} down" onclick={() => onmove(1)}><Icon name="down" size={12} /></button>
      </span>
    {/if}
  </span>
  <span class="state" data-mark={look.mark} title={stateWord}><StatusMark status={look.mark} label={stateWord} /></span>
  <div class="main">
    <div class="l1">
      <button type="button" class="title" onclick={onopen} aria-label="Edit input {id}">
        {typeWord(String(item.type))} <span class="role">· {role}</span>
      </button>
      {#if problems > 0}<span class="probs" role="status">{problems} {problems === 1 ? 'problem' : 'problems'}</span>{/if}
    </div>
    <div class="l2">
      {#if takes}
        <a class="addr mono link" href="#/streams/{encodeURIComponent(takes)}" title="Open stream {takes}">{takesName}</a>
      {:else}
        <span class="addr mono" title={address}>{address}</span>
      {/if}
      <button type="button" class="ib copy" aria-label="Copy the address of input {id}" title="Copy" onclick={() => void copyText(address, 'Address copied.')}><Icon name="copy" size={14} /></button>
    </div>
    {#if enabled && (external || hook || (showFacts && (li?.adapter || li?.error || li?.stable || li?.fetch)))}
      <div class="note num">
        {#if external}<span class="ext" data-external>{external}</span>{/if}
        {#if hook}
          <span class="hookline" class:bad={hookBad} title={asked?.host ? `Address in use: ${asked.host}` : undefined}>
            Address from hook <span class="mono">{hook}</span>{#if asked}: {resolveWord(asked.state)}{#if asked.state === 'failed' && asked.error}. {resolveReason(hook, asked.error)}{/if}{/if}
          </span>
        {/if}
        {#if li?.adapter}<span>Adapter {li.adapter}{ar?.status.signal ? `, SNR ${snrText(ar.status.signal)}` : ''}</span>{/if}
        {#if li?.error}<span class="bad" title={li.error}>{li.error}</span>{/if}
        {#if li?.stable || li?.fetch}<StableLine stable={li.stable} fetch={li.fetch} inline />{/if}
      </div>
    {/if}
  </div>
  <div class="stats num">
    <span class="rate">{#if showFacts && li?.analyzer}{bitrate(li.analyzer.bitrate_bps)}{/if}</span>
    <span class="since">{#if showFacts && li?.health_since_s != null && li.health !== 'stopped'}for {duration(li.health_since_s)}{/if}</span>
    <span class="cc" class:bad={ccBad}>{#if showFacts && li?.analyzer && li.running}{int(li.analyzer.cc_errors ?? 0)} CC errors{/if}</span>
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
  <Modal title="Remove input {index + 1}?" bind:open={confirming}>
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
    display: grid;
    /* Fixed columns for the figures and the actions: every row lines up, with or without Switch to. */
    grid-template-columns: 3.25rem 9.5rem minmax(0, 1fr) auto 12.5rem;
    grid-template-areas: 'n state main stats acts';
    column-gap: var(--s-3);
    align-items: center;
    min-height: 60px;
    padding: var(--s-2) var(--s-2);
    border-bottom: 1px solid var(--line);
    cursor: pointer;
    transition: background-color 120ms ease;
  }
  .irow:hover {
    background: var(--sunk);
  }
  /* The input on air: a thin ink mark at the edge, nothing else. */
  .irow.active {
    box-shadow: inset 2px 0 0 var(--ink);
  }
  .irow.off .main {
    opacity: 0.6;
  }
  .order {
    grid-area: n;
    display: flex;
    align-items: center;
    gap: 2px;
    color: var(--ink-3);
    font-size: var(--t-meta);
  }
  .n {
    min-width: 1.1rem;
    text-align: right;
  }
  .arrows {
    display: flex;
    flex-direction: column;
    opacity: 0;
    transition: opacity 120ms ease;
  }
  .irow:hover .arrows,
  .arrows:focus-within {
    opacity: 1;
  }
  .irow .arrows .ib {
    width: 18px;
    height: 14px;
  }
  .state {
    grid-area: state;
    min-width: 0;
    font-size: var(--t-body);
    line-height: 18px;
  }
  .main {
    grid-area: main;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .l1 {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: 0 var(--s-3);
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
    font-size: 12.5px;
    color: var(--ink-2);
  }
  .addr.link {
    text-decoration: underline;
    text-decoration-color: var(--line);
    text-underline-offset: 3px;
  }
  .addr.link:hover {
    color: var(--ink);
    text-decoration-color: currentColor;
  }
  .irow .copy {
    opacity: 0;
    width: 24px;
    height: 24px;
    flex: none;
  }
  .irow:hover .copy,
  .irow .copy:focus-visible {
    opacity: 1;
  }
  .note {
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--s-4);
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .bad {
    color: var(--alarm);
  }
  .stats {
    grid-area: stats;
    display: grid;
    grid-template-columns: 6rem 6.5rem 6.5rem;
    column-gap: var(--s-3);
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .rate {
    color: var(--ink-2);
    text-align: right;
  }
  .cc.bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .acts {
    grid-area: acts;
    display: flex;
    align-items: center;
    gap: var(--s-1);
    justify-content: flex-end;
    min-width: 0;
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
  @media (max-width: 960px) {
    .irow {
      grid-template-columns: 3.25rem minmax(0, 1fr) auto;
      grid-template-areas:
        'n state acts'
        '. main main'
        '. stats stats';
      row-gap: var(--s-1);
      padding: var(--s-2);
    }
    .stats {
      display: flex;
      flex-wrap: wrap;
      gap: 0 var(--s-4);
    }
    .stats > span:empty {
      display: none;
    }
    .rate {
      text-align: left;
    }
    .irow .copy,
    .arrows {
      opacity: 1;
    }
  }
</style>
