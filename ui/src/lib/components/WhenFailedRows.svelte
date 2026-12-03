<script lang="ts">
  // Option rows for ONE question ("When every input has failed"): a radio per answer, a plain title
  // and one help line. The row that is picked can open a detail below its title (a media chooser,
  // a stream chooser), drawn by the `detail` snippet; the detail is a sibling of the radio button
  // so its own buttons are not nested inside another button.
  import type { Snippet } from 'svelte';

  export interface WhenFailedOption {
    v: string;
    title: string;
    help?: string;
    /** The small marker next to the title ("Default"). */
    tag?: string;
  }

  let {
    options,
    selected,
    onpick,
    label,
    disabled = false,
    dataSetting,
    detail,
  }: {
    options: WhenFailedOption[];
    selected: string;
    onpick: (v: string) => void;
    /** The accessible name of the group. */
    label: string;
    disabled?: boolean;
    dataSetting?: string;
    /** Drawn inside the picked row, under its title. */
    detail?: Snippet<[string]>;
  } = $props();
</script>

<div class="opts" role="radiogroup" aria-label={label} data-setting={dataSetting}>
  {#each options as m (m.v)}
    <div class="opt" class:sel={selected === m.v} data-option={m.v}>
      <button type="button" class="ohead" role="radio" aria-checked={selected === m.v} {disabled} onclick={() => onpick(m.v)}>
        <span class="dot" aria-hidden="true"></span>
        <span class="otext">
          <span class="otitle">{m.title}{#if m.tag}<span class="tag" data-default>{m.tag}</span>{/if}</span>
          {#if m.help}<span class="help">{m.help}</span>{/if}
        </span>
      </button>
      {#if selected === m.v && detail}
        <div class="odetail">{@render detail(m.v)}</div>
      {/if}
    </div>
  {/each}
</div>

<style>
  .opts {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .opt {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
  }
  .opt.sel {
    border-color: var(--navy);
  }
  .ohead {
    all: unset;
    box-sizing: border-box;
    display: flex;
    align-items: flex-start;
    gap: var(--s-3);
    padding: var(--s-3);
    cursor: pointer;
  }
  .ohead:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
    border-radius: var(--r-control);
  }
  .ohead:disabled {
    cursor: default;
    opacity: 0.7;
  }
  .dot {
    flex: none;
    width: 16px;
    height: 16px;
    margin-top: 2px;
    box-sizing: border-box;
    border: 1.5px solid var(--ink-3);
    border-radius: 50%;
  }
  .sel .dot {
    border: 5px solid var(--navy);
  }
  .otext {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .otitle {
    font-weight: 500;
    color: var(--ink);
  }
  .tag {
    margin-left: 8px;
    font-weight: 400;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .help {
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .odetail {
    padding: 0 var(--s-3) var(--s-3) calc(var(--s-3) + 16px + var(--s-3));
  }
</style>
