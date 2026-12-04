<script lang="ts">
  // One server of the Nodes list: a roomy row with the icon of its relation, its name and relation
  // badge (two badges for a mutual link), its state as shape and word with the reason, its address
  // (copyable) and a muted line of live facts; a neighbor adds load bars. On the right: Open
  // dashboard (when it has dashboard access), Maintenance (neighbors) and a menu with Rotate key,
  // Turn off and Remove. Nothing here writes; the page does, through the review dialog.
  import type { NodeRow } from '../../lib/api-types';
  import { copyText } from '../../lib/clipboard';
  import { canTurnOff, isTurnedOff, RELATION_HINT, RELATION_ICON, RELATION_WORD, type RowModel } from '../../lib/nodes';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import Meter from '../../lib/components/Meter.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';

  let {
    model,
    canAdmin,
    canOperate,
    busy = false,
    shown = false,
    onopen,
    onmaintenance,
    onrotate,
    onturnoff,
    onremove,
  }: {
    model: RowModel;
    canAdmin: boolean;
    canOperate: boolean;
    busy?: boolean;
    /** This dashboard shows that server now. */
    shown?: boolean;
    onopen: (model: RowModel) => void;
    onmaintenance: (model: RowModel, on: boolean) => void;
    onrotate: (row: NodeRow) => void;
    onturnoff: (row: NodeRow, on: boolean) => void;
    onremove: (row: NodeRow) => void;
  } = $props();

  const first = $derived(model.relations[0] ?? 'managed');
  /** A relation is named in a menu item only when the row has two (a mutual link). */
  const named = $derived(model.rows.length > 1);
  const word = (r: NodeRow) => (named ? ` (${RELATION_WORD[r.relation as keyof typeof RELATION_WORD].toLowerCase()})` : '');
  const keyed = $derived(model.rows.filter((r) => r.relation === 'upstream' || r.relation === 'downstream'));
  const hasMenu = $derived(canAdmin && !model.thisServer);

  let menu = $state(false);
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

  let removing = $state<NodeRow | null>(null);
  let removeOpen = $state(false);
</script>

<li class="nrow" class:self={model.thisServer} class:down={model.state.bad} data-node={model.id} data-relations={model.relations.join(' ')}>
  <span class="icon" aria-hidden="true" title={RELATION_HINT[first]}><Icon name={model.thisServer ? 'system' : RELATION_ICON[first]} size={18} /></span>
  <div class="main">
    <div class="l1">
      {#if model.thisServer}
        <strong class="title">{model.title}</strong>
      {:else}
        <a class="title" href="#/nodes/{encodeURIComponent(model.id)}">{model.title}</a>
      {/if}
      {#if model.idLine}<span class="id mono">{model.idLine}</span>{/if}
      {#if model.thisServer}<span class="tag">This server</span>{/if}
      {#each model.relations as r (r)}<span class="tag kind rel" title={RELATION_HINT[r]}>{RELATION_WORD[r]}</span>{/each}
      {#if shown}<span class="tag">Shown now</span>{/if}
    </div>
    {#if model.address}
      <div class="l2">
        <span class="addr mono" title={model.address}>{model.address}</span>
        <button type="button" class="ib copy" aria-label="Copy the address of {model.title}" title="Copy" onclick={() => void copyText(model.address ?? '', 'Address copied.')}><Icon name="copy" size={14} /></button>
      </div>
    {/if}
    {#if model.facts.length > 0}<div class="facts num">{#each model.facts as f (f)}<span>{f}</span>{/each}</div>{/if}
  </div>
  <div class="state">
    {#each model.states as s, i (i)}
      <span class="st" class:bad={s.bad}>
        <StatusMark status={s.mark} label={s.word} />
        {#if model.states.length > 1}<span class="of">{RELATION_WORD[model.relations[i]].toLowerCase()}</span>{/if}
      </span>
    {/each}
    {#each model.states as s, i (i)}{#if s.reason}<span class="why">{s.reason}</span>{/if}{/each}
    {#if model.maintenance}<span class="why">{model.maintenance}</span>{/if}
  </div>
  <div class="bars">
    {#each model.bars as b (b.key)}
      <span class="bar" title={b.note}><span class="bl">{b.label}</span><Meter fraction={b.fraction} text={b.text} label="{b.label} of {model.id}" tone={b.tone} width={64} /></span>
    {/each}
  </div>
  <div class="acts">
    {#if model.dashboard && !shown && !model.thisServer}
      <button type="button" class="btn small" onclick={() => onopen(model)}>Open dashboard</button>
    {/if}
    {#if canOperate && model.canMaintain}
      {#if model.inMaintenance}
        <button type="button" class="btn small" disabled={busy} onclick={() => onmaintenance(model, false)}>End maintenance</button>
      {:else}
        <ConfirmButton
          small
          label="Maintenance"
          confirmText="Put {model.id} in maintenance?"
          detail="Its jobs and the streams that take their input from it move away, a few at a time."
          actionLabel="Start maintenance"
          {busy}
          onconfirm={() => onmaintenance(model, true)}
        />
      {/if}
    {/if}
    {#if hasMenu}
      <div class="menu" bind:this={menuEl}>
        <button type="button" class="ib more" aria-label="More actions for {model.title}" aria-haspopup="menu" aria-expanded={menu} onclick={() => (menu = !menu)}>
          <Icon name="more" size={16} />
        </button>
        {#if menu}
          <div class="pop" role="menu" aria-label="Actions for {model.title}">
            {#each keyed as r (r.relation)}
              <button type="button" role="menuitem" onclick={() => ((menu = false), onrotate(r))}><Icon name="key-round" size={15} /> Rotate key{word(r)}</button>
            {/each}
            {#each model.rows.filter(canTurnOff) as r (r.relation)}
              <button type="button" role="menuitem" onclick={() => ((menu = false), onturnoff(r, isTurnedOff(r)))}>
                <Icon name="power" size={15} /> {isTurnedOff(r) ? 'Turn on' : 'Turn off'}{word(r)}
              </button>
            {/each}
            {#each model.rows as r (r.relation)}
              <button type="button" role="menuitem" class="danger" onclick={() => ((menu = false), (removing = r), (removeOpen = true))}>
                <Icon name="trash" size={15} /> Remove{word(r)}
              </button>
            {/each}
          </div>
        {/if}
      </div>
    {/if}
  </div>
</li>

{#if removing}
  <Modal title="Remove {removing.name ?? removing.id}?" bind:open={removeOpen}>
      <p class="plain">
        {#if removing.relation === 'upstream'}This server stops taking channels from it; inputs that pull from it lose that source.
        {:else if removing.relation === 'downstream'}It can no longer pull channels from this server.
        {:else if removing.relation === 'neighbor'}It leaves the cluster of this server. Nothing is written until you review the change.
        {:else}Its dashboard is no longer offered here.{/if}
        You see the change before it is saved.
      </p>
      {#snippet footer()}
        <button type="button" class="btn ghost" onclick={() => (removeOpen = false)}>Cancel</button>
        <span class="sp"></span>
        <button type="button" class="btn danger solid" data-confirm-action onclick={() => ((removeOpen = false), onremove(removing!))}>Review the removal</button>
      {/snippet}
  </Modal>
{/if}

<style>
  /* The columns belong to the list (a grid); a row takes them over, so the state and the load bars
     start at the same place in every row, whether the row has bars or not. */
  .nrow {
    display: grid;
    grid-template-columns: subgrid;
    grid-column: 1 / -1;
    column-gap: var(--s-3);
    align-items: center;
    min-height: 64px;
    padding: var(--s-3) var(--s-2);
    border-bottom: 1px solid var(--line);
    list-style: none;
  }
  .icon {
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    border-radius: var(--r-control);
    background: var(--frame-bg);
    color: var(--ink-2);
  }
  .nrow.self .icon {
    background: var(--navy);
    color: var(--on-navy);
  }
  .main {
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .l1 {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: 2px var(--s-2);
  }
  .title {
    font-weight: 600;
    color: var(--ink);
    text-decoration: none;
  }
  a.title:hover {
    text-decoration: underline;
  }
  a.title:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
  }
  .id {
    font-size: 12.5px;
    color: var(--ink-3);
  }
  .tag.rel {
    align-self: center;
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
  .copy {
    opacity: 0;
    width: 24px;
    height: 24px;
    flex: none;
  }
  .nrow:hover .copy,
  .copy:focus-visible {
    opacity: 1;
  }
  .facts {
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--s-4);
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .state {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    font-size: var(--t-body);
  }
  .st.bad {
    font-weight: 500;
  }
  .of {
    margin-left: 4px;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .why {
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .bars {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .bar {
    display: grid;
    grid-template-columns: 56px auto;
    align-items: center;
    gap: var(--s-2);
  }
  .bl {
    font-size: var(--t-meta);
    color: var(--ink-3);
    white-space: nowrap;
  }
  .acts {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--s-1);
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
  .ib:hover {
    background: var(--frame-bg);
    color: var(--ink);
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
    min-width: 200px;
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
  @media (max-width: 1100px) {
    .nrow {
      grid-column: auto;
      grid-template-columns: 2.25rem minmax(0, 1fr) auto;
      grid-template-areas:
        'icon main acts'
        '. state state'
        '. bars bars';
      row-gap: var(--s-2);
    }
    .icon {
      grid-area: icon;
    }
    .main {
      grid-area: main;
    }
    .state {
      grid-area: state;
    }
    .bars {
      grid-area: bars;
    }
    .acts {
      grid-area: acts;
    }
    .copy {
      opacity: 1;
    }
  }
</style>
