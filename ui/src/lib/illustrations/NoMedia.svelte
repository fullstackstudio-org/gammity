<script lang="ts">
  // No pictures or videos yet: a video frame behind a picture frame, with an upload arrow.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="58" y="12" width="68" height="50" rx="4" />
  <path class="ok" d="M102 26l14 10-14 10z" />
  <rect class="s f" x="26" y="30" width="68" height="50" rx="4" />
  <path class="s" d="M32 72l16-18 12 12 9-8 19 14" />
  <circle class="s" cx="76" cy="44" r="4" />
  <path class="s" d="M124 84V66M116 74l8-8 8 8" />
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
