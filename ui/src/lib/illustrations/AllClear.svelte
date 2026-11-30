<script lang="ts">
  // Nothing broken: a row of green tally lamps.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="8" y="32" width="144" height="36" rx="18" />
  <circle cx="30" cy="50" r="8" fill="var(--onair-tint)" stroke="var(--onair)" stroke-width="1.5" />
  <circle class="ok" cx="30" cy="50" r="3.4" />
  <circle cx="55" cy="50" r="8" fill="var(--onair-tint)" stroke="var(--onair)" stroke-width="1.5" />
  <circle class="ok" cx="55" cy="50" r="3.4" />
  <circle cx="80" cy="50" r="8" fill="var(--onair-tint)" stroke="var(--onair)" stroke-width="1.5" />
  <circle class="ok" cx="80" cy="50" r="3.4" />
  <circle cx="105" cy="50" r="8" fill="var(--onair-tint)" stroke="var(--onair)" stroke-width="1.5" />
  <circle class="ok" cx="105" cy="50" r="3.4" />
  <circle cx="130" cy="50" r="8" fill="var(--onair-tint)" stroke="var(--onair)" stroke-width="1.5" />
  <circle class="ok" cx="130" cy="50" r="3.4" />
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
