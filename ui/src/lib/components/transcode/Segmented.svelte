<script lang="ts">
  // A short choice of two or three exclusive options drawn as one joined control ("Transcode" or
  // "Copy from source"). It is a radio group: one tab stop, the arrow keys move the choice.
  let {
    label,
    value,
    options,
    onchange,
    disabled = false,
    hint,
  }: {
    label: string;
    value: string;
    options: { value: string; label: string }[];
    onchange: (value: string) => void;
    disabled?: boolean;
    hint?: string;
  } = $props();

  const uid = $props.id();

  function key(e: KeyboardEvent, i: number) {
    const step = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1 : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -1 : 0;
    if (step === 0 || disabled) return;
    e.preventDefault();
    const next = options[(i + step + options.length) % options.length];
    onchange(next.value);
    // The new radio becomes the tab stop after the update; move the focus with it.
    queueMicrotask(() => document.getElementById(`${uid}-${next.value}`)?.focus());
  }
</script>

<div class="f">
  <span class="lab" id="{uid}-l">{label}</span>
  <div class="seg" role="radiogroup" aria-labelledby="{uid}-l">
    {#each options as o, i (o.value)}
      <button
        type="button"
        role="radio"
        id="{uid}-{o.value}"
        aria-checked={value === o.value}
        tabindex={value === o.value ? 0 : -1}
        class:on={value === o.value}
        {disabled}
        onclick={() => onchange(o.value)}
        onkeydown={(e) => key(e, i)}>{o.label}</button
      >
    {/each}
  </div>
  {#if hint}<p class="hint">{hint}</p>{/if}
</div>

<style>
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .lab {
    font-size: 13px;
    font-weight: 500;
    color: var(--muted);
  }
  .seg {
    display: inline-flex;
    width: fit-content;
    max-width: 100%;
    flex-wrap: wrap;
    border: 1px solid var(--line-strong, var(--line));
    border-radius: var(--r-control, 6px);
    overflow: hidden;
    background: var(--surface);
  }
  button {
    appearance: none;
    border: 0;
    border-right: 1px solid var(--line);
    background: transparent;
    padding: 6px 14px;
    font: inherit;
    font-size: 13.5px;
    color: var(--ink-2);
    cursor: pointer;
  }
  button:last-child {
    border-right: 0;
  }
  button:hover:not(:disabled):not(.on) {
    background: var(--surface-2);
  }
  button.on {
    background: var(--accent-tint);
    color: var(--navy);
    font-weight: 600;
  }
  button:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  button:disabled {
    cursor: default;
    opacity: 0.6;
  }
  .hint {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
</style>
