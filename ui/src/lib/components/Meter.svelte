<script lang="ts">
  // A small horizontal meter for a signal figure. The number is always printed next to the bar,
  // so the bar never carries the information alone. The bar is a track with one fill: no border,
  // colour only on the fill.
  let {
    fraction,
    text,
    label,
    tone = 'ok',
    width = 84,
    block = false,
  }: {
    /** 0 to 1, or null when the driver does not report the value. */
    fraction: number | null;
    text: string;
    /** For screen readers: what the meter measures. */
    label: string;
    tone?: 'ok' | 'warn' | 'bad';
    width?: number;
    /** The bar takes the width of its container (the number then sits at the end). */
    block?: boolean;
  } = $props();

  const color = $derived(tone === 'bad' ? 'var(--alarm)' : tone === 'warn' ? 'var(--warn)' : 'var(--onair)');
</script>

<span class="meter" class:block>
  <span
    class="bar"
    style:width={block ? undefined : `${width}px`}
    role="meter"
    aria-label={label}
    aria-valuemin="0"
    aria-valuemax="100"
    aria-valuenow={fraction === null ? undefined : Math.round(fraction * 100)}
    aria-valuetext={text === '' ? undefined : text}
  >
    {#if fraction !== null}<span class="fill" style:width="{Math.round(fraction * 100)}%" style:background={color}></span>{/if}
  </span>
  {#if text !== ''}<span class="val num narrow">{text}</span>{/if}
</span>

<style>
  .meter {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    white-space: nowrap;
  }
  .meter.block {
    display: flex;
  }
  .bar {
    display: inline-block;
    height: 6px;
    border-radius: 3px;
    background: var(--line);
    overflow: hidden;
    flex-shrink: 0;
  }
  .block .bar {
    flex: 1;
  }
  .fill {
    display: block;
    height: 100%;
    border-radius: 3px;
    transition: width 400ms var(--ease-out), background-color 120ms ease;
  }
  .val {
    min-width: 52px;
  }
  .block .val {
    min-width: 0;
  }
  @media (prefers-reduced-motion: reduce) {
    .fill {
      transition: none;
    }
  }
</style>
