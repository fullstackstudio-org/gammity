<script lang="ts">
  // The softcams of a `cam` descrambling as what they are: one primary softcam and an ordered
  // list of backups. The primary is a searchable select; the backups are rows you reorder (drag
  // the handle, or the up and down buttons) and remove, with a searchable select that adds one.
  // The value is the one `cams` list: the primary first. The connection state of each softcam
  // comes from the live `cas` topic, so a backup that is down shows before it is needed.
  import { onDestroy, onMount } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import StatusMark, { type MarkState } from '../components/StatusMark.svelte';
  import { live } from '../live.svelte';
  import SearchableSelect, { type Choice } from './SearchableSelect.svelte';

  let {
    items = $bindable(),
    id,
    options = [],
    invalid = false,
    describedby,
    disabled = false,
  }: {
    items: string[] | undefined;
    id: string;
    /** The softcams of the config. */
    options?: Choice[];
    invalid?: boolean;
    describedby?: string;
    disabled?: boolean;
  } = $props();

  onMount(() => live.watchCas());
  onDestroy(() => live.unwatchCas());

  const list = $derived(items ?? []);
  const primary = $derived(list[0]);
  const backups = $derived(list.slice(1));

  const MARK: Record<string, MarkState> = { connected: 'onair', connecting: 'starting', login_failed: 'error', down: 'error', disabled: 'off' };
  const choices = $derived<Choice[]>(
    options.map((o) => {
      const state = live.softcams.find((s) => s.id === o.value)?.state;
      return { ...o, status: state ? MARK[state] : undefined };
    }),
  );
  const detail = (v: string) => options.find((o) => o.value === v)?.detail;
  const markOf = (v: string): MarkState | undefined => choices.find((o) => o.value === v)?.status;
  const spare = $derived(choices.filter((o) => !list.includes(o.value)));

  /** A new primary: when it was a backup the old primary takes its place, else it replaces the primary. */
  function setPrimary(v: string | undefined) {
    if (!v || v === primary) return;
    const at = backups.indexOf(v);
    if (at < 0) {
      items = [v, ...backups];
    } else {
      const rest = [...backups];
      if (primary) rest[at] = primary;
      else rest.splice(at, 1);
      items = [v, ...rest];
    }
  }

  function addBackup(v: string | undefined) {
    if (!v || list.includes(v)) return;
    items = [...list, v];
  }

  function remove(i: number) {
    items = list.filter((_, n) => n !== i + 1);
  }

  /** Moves backup `i` by `by` places (the primary is not moved here: pick another one for it). */
  function move(i: number, by: number) {
    const to = i + by;
    if (to < 0 || to >= backups.length) return;
    const next = [...backups];
    const [one] = next.splice(i, 1);
    next.splice(to, 0, one);
    items = primary ? [primary, ...next] : next;
  }

  /** The select that adds a backup: it empties again after every pick. */
  let adding = $state<string | undefined>(undefined);
  let dragging = $state<number | null>(null);
  let over = $state<number | null>(null);

  function drop(to: number) {
    if (dragging !== null && dragging !== to) move(dragging, to - dragging);
    dragging = null;
    over = null;
  }
</script>

<div class="cams" class:invalid>
  <div class="slot">
    <span class="t-label" id="{id}-primary-label">Primary softcam</span>
    <SearchableSelect
      {id}
      label="Primary softcam"
      options={choices}
      value={primary}
      onchange={setPrimary}
      placeholder="Pick a softcam"
      {invalid}
      {describedby}
      {disabled}
      mono
    />
  </div>

  <div class="slot">
    <span class="t-label" id="{id}-backups-label">Backup softcams</span>
    {#if backups.length === 0}
      <p class="t-meta none">No backup: when the primary softcam fails, this input has no control words. Add one below.</p>
    {:else}
      <ol class="rows" aria-labelledby="{id}-backups-label">
        {#each backups as cam, i (cam)}
          <li
            class="row"
            class:over={over === i && dragging !== i}
            class:dragging={dragging === i}
            draggable={!disabled}
            ondragstart={(e) => {
              dragging = i;
              if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move';
            }}
            ondragover={(e) => {
              if (dragging === null) return;
              e.preventDefault();
              over = i;
            }}
            ondrop={(e) => {
              e.preventDefault();
              drop(i);
            }}
            ondragend={() => {
              dragging = null;
              over = null;
            }}
          >
            <span class="grip" aria-hidden="true" title="Drag to reorder">
              <svg viewBox="0 0 24 24" width="16" height="16" fill="currentColor"><circle cx="9" cy="6" r="1.6" /><circle cx="15" cy="6" r="1.6" /><circle cx="9" cy="12" r="1.6" /><circle cx="15" cy="12" r="1.6" /><circle cx="9" cy="18" r="1.6" /><circle cx="15" cy="18" r="1.6" /></svg>
            </span>
            <span class="rank num" aria-hidden="true">{i + 1}</span>
            <span class="name mono">{cam}</span>
            {#if detail(cam)}<span class="t-meta det">{detail(cam)}</span>{/if}
            {#if markOf(cam)}<StatusMark status={markOf(cam)!} size={9} />{/if}
            <span class="sp"></span>
            <button type="button" class="ib" disabled={disabled || i === 0} aria-label="Move backup {cam} up" onclick={() => move(i, -1)}>
              <Icon name="up" size={16} />
            </button>
            <button type="button" class="ib" disabled={disabled || i === backups.length - 1} aria-label="Move backup {cam} down" onclick={() => move(i, 1)}>
              <Icon name="down" size={16} />
            </button>
            <button type="button" class="ib danger" disabled={disabled} aria-label="Remove backup {cam}" onclick={() => remove(i)}>
              <Icon name="close" size={16} />
            </button>
          </li>
        {/each}
      </ol>
    {/if}
    <div class="add">
      <SearchableSelect
        id="{id}-add"
        label="Add a backup softcam"
        options={spare}
        bind:value={adding}
        onchange={(v) => {
          addBackup(v);
          adding = undefined;
        }}
        placeholder={spare.length === 0 ? 'No other softcam configured' : 'Add a backup softcam'}
        disabled={disabled || spare.length === 0}
        mono
      />
    </div>
  </div>
</div>

<style>
  .cams {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .slot {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .none {
    margin: 0;
    color: var(--ink-3);
  }
  .rows {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    padding: 4px 6px 4px var(--s-2);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    background: var(--paper);
  }
  .row.over {
    border-color: var(--accent);
  }
  .row.dragging {
    opacity: 0.5;
  }
  .grip {
    display: inline-grid;
    place-items: center;
    color: var(--ink-3);
    cursor: grab;
  }
  .rank {
    display: inline-grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border-radius: 4px;
    background: var(--frame-bg);
    color: var(--ink-2);
    font-size: var(--t-meta);
    font-weight: 600;
  }
  .name {
    font-weight: 600;
  }
  .det {
    color: var(--ink-3);
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .sp {
    flex: 1;
  }
  .ib {
    display: inline-grid;
    place-items: center;
    width: 30px;
    height: 30px;
    padding: 0;
    border: 1px solid transparent;
    border-radius: var(--r-control);
    background: transparent;
    color: var(--ink-3);
    cursor: pointer;
    transition: background-color 120ms ease, color 120ms ease;
  }
  .ib:hover:not(:disabled) {
    background: var(--paper);
    border-color: var(--line);
    color: var(--ink);
  }
  .ib.danger:hover:not(:disabled) {
    color: var(--alarm);
  }
  .ib:disabled {
    opacity: 0.35;
    cursor: default;
  }
</style>
