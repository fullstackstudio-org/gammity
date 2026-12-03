<script lang="ts">
  // One on/off setting as a designed row (docs/dashboard.md, "Form sections"): the switch on the
  // left, the label next to it (weight 500, ink) and a short help line under the label. The whole
  // row is clickable, keyboard focus draws a ring around the row, a disabled row is muted. Long
  // help is cut to its first sentence; the rest sits behind a small "More" toggle. When the switch
  // turns on a nested group of settings (Placement, DVR, Stable mode), pass them as `children`:
  // they show under the row while it is on, indented behind a 2px line, so it is clear they
  // belong to it.
  import type { Snippet } from 'svelte';

  let {
    checked,
    label,
    help,
    disabled = false,
    note,
    id,
    describedby,
    onchange,
    children,
    aside,
    invalid = false,
    nest = true,
  }: {
    checked: boolean;
    label: string;
    /** The help line; only its first sentence shows, the rest behind "More". */
    help?: string;
    disabled?: boolean;
    /** Small text right of the label ("Default: off"). */
    note?: string;
    /** Id of the switch button (labels and "Go to field" point at it). */
    id?: string;
    describedby?: string;
    onchange: (next: boolean) => void;
    /** Settings that belong to this toggle; shown while it is on. */
    children?: Snippet;
    /** Extra content in the help area (a link, a status). */
    aside?: Snippet;
    invalid?: boolean;
    /** Draw the group under the switch; false when `children` has nothing in it (no empty rail). */
    nest?: boolean;
  } = $props();

  const uid = $props.id();
  const swId = $derived(id ?? `${uid}-sw`);

  /** The first sentence of the help and what follows it. */
  const split = $derived.by(() => {
    const t = (help ?? '').trim();
    const m = /^(.+?[.!?])(?:\s+(.+))?$/s.exec(t);
    const first = m ? m[1] : t;
    const rest = m ? (m[2] ?? '') : '';
    // A first sentence that runs on is cut at a word; the whole of it comes back with "More".
    if (first.length > 120) {
      const cut = first.slice(0, 110).replace(/\s+\S*$/, '').replace(/[,:;]$/, '');
      return { first: `${cut}…`, rest: `${first.slice(cut.length).trim()}${rest ? ' ' + rest : ''}` };
    }
    return { first, rest };
  });
  let more = $state(false);
  const shown = $derived(more && split.rest ? `${split.first.endsWith('…') ? split.first.slice(0, -1) : split.first} ${split.rest}` : split.first);

  function flip() {
    if (!disabled) onchange(!checked);
  }
  function rowClick(e: MouseEvent) {
    // Links and the "More" button inside the help keep their own action.
    if ((e.target as HTMLElement).closest('a, .tg-more, button:not(.switch), input, select, textarea')) return;
    flip();
  }
</script>

<div class="tg-wrap">
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="tg" class:off={disabled} class:bad={invalid} onclick={rowClick}>
    <span class="tg-sw"><button
      type="button"
      role="switch"
      class="switch"
      id={swId}
      aria-checked={checked}
      aria-labelledby="{uid}-l"
      aria-describedby={[describedby, help ? `${uid}-h` : undefined].filter(Boolean).join(' ') || undefined}
      {disabled}
    ></button></span>
    <div class="tg-text">
      <div class="tg-line">
        <span class="tg-label" id="{uid}-l">{label}</span>
        {#if note}<span class="tg-note" data-default>{note}</span>{/if}
      </div>
      {#if split.first || aside}
        <p class="tg-help" id="{uid}-h">
          {shown}
          {#if split.rest}
            <button type="button" class="tg-more" aria-expanded={more} onclick={() => (more = !more)}>{more ? 'Less' : 'More'}</button>
          {/if}
          {#if aside}{@render aside()}{/if}
        </p>
      {/if}
    </div>
  </div>
  {#if children && checked && nest}
    <div class="tg-nest">{@render children()}</div>
  {/if}
</div>

<style>
  .tg-wrap {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    min-width: 0;
  }
  .tg {
    display: flex;
    align-items: flex-start;
    gap: var(--s-3);
    min-height: 44px;
    padding: 10px var(--s-3) 10px 0;
    box-sizing: border-box;
    border-radius: var(--r-control);
    cursor: pointer;
    min-width: 0;
  }
  .tg.off {
    cursor: not-allowed;
  }
  .tg:has(.switch:focus-visible) {
    outline: 2px solid var(--navy);
    outline-offset: 0;
  }
  .tg .switch:focus-visible {
    outline: none;
  }
  /* The switch and the first line of the label share one 24px line box, so their centres meet. */
  .tg-sw {
    display: flex;
    align-items: center;
    height: 24px;
    flex: none;
  }
  .tg-text {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .tg-line {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    column-gap: var(--s-3);
  }
  .tg-label {
    font-size: var(--t-body);
    line-height: 24px;
    font-weight: 500;
    color: var(--ink);
  }
  .tg.off .tg-label {
    color: var(--ink-3);
  }
  .tg-note {
    font-size: var(--t-meta);
    color: var(--ink-3);
    white-space: nowrap;
  }
  .tg-help {
    margin: 0;
    max-width: 62ch;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-2);
  }
  .tg.off .tg-help {
    color: var(--ink-3);
  }
  .tg.bad .tg-label {
    color: var(--alarm);
  }
  .tg-more {
    border: 0;
    background: none;
    padding: 0;
    margin-left: 2px;
    font: inherit;
    font-weight: 500;
    color: var(--navy);
    cursor: pointer;
  }
  .tg-more:hover {
    text-decoration: underline;
  }
  /* Settings that belong to the toggle: indented behind a 2px line. */
  .tg-nest {
    margin-left: 17px;
    padding: var(--s-1) 0 var(--s-1) var(--s-5);
    border-left: 2px solid var(--line);
    min-width: 0;
  }
</style>
