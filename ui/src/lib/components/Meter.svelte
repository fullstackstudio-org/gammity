<script lang="ts">
  // A small horizontal meter for a signal figure. The number is always printed next to the bar,
  // so the bar never carries the information alone.
  let {
    fraction,
    text,
    label,
    tone = 'ok',
    width = 84,
  }: {
    /** 0 to 1, or null when the driver does not report the value. */
    fraction: number | null;
    text: string;
    /** For screen readers: what the meter measures. */
    label: string;
    tone?: 'ok' | 'warn' | 'bad';
    width?: number;
  } = $props();

  const color = $derived(tone === 'bad' ? 'var(--alarm)' : tone === 'warn' ? 'var(--caution)' : 'var(--onair)');
</script>

<span class="meter">
  <span
    class="bar"
    style:width="{width}px"
    role="meter"
    aria-label={label}
    aria-valuemin="0"
    aria-valuemax="100"
    aria-valuenow={fraction === null ? undefined : Math.round(fraction * 100)}
    aria-valuetext={text}
  >
    {#if fraction !== null}<span class="fill" style:width="{Math.round(fraction * 100)}%" style:background={color}></span>{/if}
  </span>
  <span class="val num">{text}</span>
</span>

<style>
  .meter {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    white-space: nowrap;
  }
  .bar {
    display: inline-block;
    height: 8px;
    border-radius: 4px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    overflow: hidden;
    flex-shrink: 0;
  }
  .fill {
    display: block;
    height: 100%;
    border-radius: 3px;
  }
  .val {
    min-width: 54px;
  }
</style>
