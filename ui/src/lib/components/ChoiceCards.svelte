<script lang="ts" module>
  import type { Component } from 'svelte';
  /** One choice of a wizard step: a title, one line, and optionally an illustration. */
  export interface Card {
    value: string;
    title: string;
    text?: string;
    /** URL of the illustration (src/assets/illustrations); decorative, so it has no alt text. */
    art?: string;
    /** A drawn illustration (lib/illustrations) instead of an image file; decorative as well. */
    drawing?: Component<{ width?: number }>;
    /** Shown greyed out, with the reason as its text. */
    disabled?: boolean;
  }
</script>

<script lang="ts">
  // Large choices for the first step of a guided flow ("What do you want to add?"): a grid of
  // cards, each an illustration, a title and one line. One of them is chosen (a radio group: the
  // arrow keys move between them); `onpick` fires on a click, so a wizard can go on at once.
  let {
    cards,
    value = $bindable(),
    label,
    onpick,
  }: {
    cards: Card[];
    value?: string;
    /** Accessible name of the group. */
    label: string;
    onpick?: (value: string) => void;
  } = $props();

  function pick(c: Card) {
    if (c.disabled) return;
    value = c.value;
    onpick?.(c.value);
  }

  function key(e: KeyboardEvent, i: number) {
    const dir = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1 : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -1 : 0;
    if (!dir) return;
    e.preventDefault();
    const list = (e.currentTarget as HTMLElement).parentElement?.querySelectorAll<HTMLButtonElement>('button:not(:disabled)');
    if (!list || list.length === 0) return;
    const at = [...list].indexOf(e.currentTarget as HTMLButtonElement);
    const next = list[(at + dir + list.length) % list.length];
    next.focus();
    void i;
  }
</script>

<div class="cards" role="radiogroup" aria-label={label}>
  {#each cards as c, i (c.value)}
    <button
      type="button"
      role="radio"
      class="card"
      aria-checked={value === c.value}
      tabindex={value === c.value || (value === undefined && i === 0) ? 0 : -1}
      disabled={c.disabled}
      onclick={() => pick(c)}
      onkeydown={(e) => key(e, i)}
    >
      {#if c.art}<img src={c.art} alt="" width="96" height="96" loading="lazy" />{:else if c.drawing}<span class="draw"><c.drawing width={128} /></span>{/if}
      <span class="t">{c.title}</span>
      {#if c.text}<span class="d">{c.text}</span>{/if}
    </button>
  {/each}
</div>

<style>
  .cards {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 168px), 1fr));
    gap: var(--s-3);
  }
  .card {
    all: unset;
    box-sizing: border-box;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--s-1);
    padding: var(--s-4) var(--s-3) var(--s-4);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
    text-align: center;
    cursor: pointer;
    transition: border-color 120ms ease, background-color 120ms ease;
  }
  .card:hover:not(:disabled) {
    border-color: var(--navy-edge);
    background: var(--sunk);
  }
  .card[aria-checked='true'] {
    border-color: var(--navy);
    box-shadow: inset 0 0 0 1px var(--navy);
    background: var(--navy-tint);
  }
  .card:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
  }
  .card:disabled {
    opacity: 0.5;
    cursor: default;
  }
  img {
    width: 96px;
    height: 96px;
    margin-bottom: var(--s-1);
    mix-blend-mode: multiply;
  }
  .draw {
    display: block;
    margin-bottom: var(--s-1);
  }
  .t {
    font-weight: 600;
    color: var(--ink);
  }
  .d {
    font-size: var(--t-meta);
    line-height: 17px;
    color: var(--ink-3);
  }
  @media (max-width: 480px) {
    .cards {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
    img {
      width: 72px;
      height: 72px;
    }
  }
</style>
