<script lang="ts">
  // Nothing recorded yet: a page of lines with a clock beside it.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="38" y="10" width="58" height="76" rx="4" />
  <path class="s" d="M48 26h38M48 38h38M48 50h24" />
  <circle class="s f" cx="106" cy="64" r="20" />
  <path class="s" d="M106 52v12l8 5" />
  <circle class="ok" cx="106" cy="64" r="3" />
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
