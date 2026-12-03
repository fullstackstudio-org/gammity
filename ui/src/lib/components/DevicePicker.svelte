<script lang="ts">
  // The tuner of an adapter as one quiet row: the model in bold, what it can receive as small
  // chips, where it sits ("adapter 14 · frontend 0") and who has it. "Change" opens the list of the
  // tuners on this machine as rows, each with its state; picking one closes the list.
  import type { AdapterDevice } from '../api-types';
  import { deviceModel, systemChips } from '../adaptersignal';
  import { deviceState } from '../devicepick';
  import Icon from './Icon.svelte';

  let {
    devices,
    picked,
    self,
    disabled = false,
    reading = false,
    onpick,
    onreload,
  }: {
    devices: AdapterDevice[];
    /** The tuner the adapter names now, when it is among the devices. */
    picked: AdapterDevice | undefined;
    /** The id of this adapter, so its own tuner reads "This adapter". */
    self: string;
    disabled?: boolean;
    reading?: boolean;
    onpick: (d: AdapterDevice) => void;
    onreload: () => void;
  } = $props();

  let open = $state(false);

  const stateText = (d: AdapterDevice): string => {
    switch (deviceState(d, self)) {
      case 'denied':
        return 'Not accessible';
      case 'used':
        return `In use by ${d.used_by}`;
      case 'process':
        return `In use by ${(d.held_by ?? []).join(', ')}`;
      case 'mine':
        return 'This adapter';
      default:
        return 'Free';
    }
  };
  const tone = (d: AdapterDevice) => {
    const s = deviceState(d, self);
    return s === 'mine' || s === 'free' ? 'ok' : s === 'denied' ? 'bad' : 'warn';
  };
  const where = (d: AdapterDevice) => `adapter ${d.adapter} · frontend ${d.frontend}`;

  function choose(d: AdapterDevice) {
    open = false;
    onpick(d);
  }
</script>

{#snippet line(d: AdapterDevice)}
  <span class="model">{deviceModel(d.name)}</span>
  <span class="chips" aria-label="Receives">{#each systemChips(d.systems) as c (c)}<span class="chip">{c}</span>{/each}</span>
  <span class="where num">{where(d)}</span>
  <span class="st {tone(d)}">{stateText(d)}</span>
{/snippet}

<div class="dp" data-testid="device-picker">
  <div class="cur">
    {#if picked}
      <div class="line">{@render line(picked)}</div>
    {:else}
      <div class="line"><span class="where">{devices.length === 0 ? 'No tuner found on this machine' : 'No tuner picked yet'}</span></div>
    {/if}
    <button type="button" class="btn small" {disabled} aria-expanded={open} onclick={() => { open = !open; if (open) onreload(); }}>
      {picked ? 'Change' : 'Choose'}
    </button>
  </div>

  {#if open}
    <ul class="list" aria-label="Tuners on this machine" aria-busy={reading}>
      {#each devices as d (`${d.adapter}/${d.frontend}`)}
        <li>
          <button type="button" class="row" class:on={d === picked} disabled={!d.accessible} onclick={() => choose(d)}>
            <span class="line">{@render line(d)}</span>
            {#if d === picked}<Icon name="check" size={15} />{/if}
          </button>
        </li>
      {:else}
        <li class="none">{reading ? 'Looking for tuners.' : 'No tuners found. Check that the card is connected and its driver is loaded.'}</li>
      {/each}
    </ul>
  {/if}
</div>

<style>
  .dp {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    max-width: 640px;
  }
  .cur {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-4);
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-1) var(--s-3);
    min-width: 0;
  }
  .model {
    font-weight: 600;
  }
  .chips {
    display: inline-flex;
    gap: 4px;
  }
  .chip {
    padding: 0 6px;
    border-radius: var(--r-control);
    background: var(--sunk);
    color: var(--ink-2);
    font-size: var(--t-small);
    line-height: 18px;
  }
  .where {
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .st {
    font-size: var(--t-meta);
    font-weight: 500;
  }
  .st.ok {
    color: var(--onair);
  }
  .st.warn {
    color: var(--warn);
  }
  .st.bad {
    color: var(--alarm);
  }
  .list {
    margin: 0;
    padding: 0;
    list-style: none;
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    background: var(--paper);
  }
  .list li + li {
    border-top: 1px solid var(--line);
  }
  .row {
    all: unset;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    width: 100%;
    padding: var(--s-3);
    cursor: pointer;
  }
  .row:hover:not(:disabled) {
    background: var(--frame-bg);
  }
  .row:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .row:disabled {
    cursor: default;
    opacity: 0.6;
  }
  .row.on {
    background: var(--navy-tint);
  }
  .none {
    padding: var(--s-3);
    color: var(--ink-2);
  }
</style>
