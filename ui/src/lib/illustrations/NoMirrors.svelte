<script lang="ts">
  // No mirror rules yet: a stream and its dashed copy on either side of a mirror line.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="12" y="28" width="48" height="44" rx="4" />
  <path class="ok" d="M30 40l14 10-14 10z" />
  <path class="s dash" d="M80 16v68" />
  <rect class="s dash" x="100" y="28" width="48" height="44" rx="4" />
  <path class="s" d="M118 40l14 10-14 10z" />
  <path class="s" d="M64 50h12M84 50h12" />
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
  .dash {
    stroke-dasharray: 2 4;
  }
  .ok {
    fill: var(--onair);
    stroke: none;
  }
</style>
