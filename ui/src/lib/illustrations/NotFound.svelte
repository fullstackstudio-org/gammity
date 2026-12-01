<script lang="ts">
  // Not found or no access: a plug and a socket that are not connected.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <path class="s" d="M6 50c8 0 8-10 16-10s8 10 16 10" />
  <rect class="s f" x="38" y="38" width="26" height="24" rx="4" />
  <path class="s" d="M64 45h12M64 55h12" />
  <rect class="s f" x="100" y="34" width="34" height="32" rx="5" />
  <path class="s" d="M100 45h10M100 55h10" />
  <path class="s" d="M134 50h20" />
  <path class="bad" d="M82 22l8 8M90 22l-8 8" />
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
  .bad {
    fill: none;
    stroke: var(--alarm);
    stroke-width: 1.5;
    stroke-linecap: round;
  }
</style>
