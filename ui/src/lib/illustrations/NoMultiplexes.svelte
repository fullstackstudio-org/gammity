<script lang="ts">
  // No multiplexes yet: three streams that flow into one transport stream.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="8" y="12" width="30" height="20" rx="3" />
  <rect class="s f" x="8" y="40" width="30" height="20" rx="3" />
  <rect class="s f" x="8" y="68" width="30" height="20" rx="3" />
  <path class="s" d="M38 22h12V50h12M38 50h12M38 78h12V50" />
  <rect class="s f" x="62" y="34" width="90" height="32" rx="4" />
  <path class="s" d="M92 34v32M122 34v32" />
  <path class="ok" d="M70 44l8 6-8 6z" />
  <path class="s" d="M100 50h14M130 50h14" />
</svg>

<style>
  svg {
    display: block;
    max-width: 100%;
    height: auto;
  }
  .s {
    fill: none;
    stroke: var(--navy);
    stroke-width: 1.5;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .f {
    fill: var(--frame-bg);
  }
  .ok {
    fill: var(--onair);
    stroke: none;
  }
</style>
