<script lang="ts">
  // No capture device found: a webcam on its stand with no cable yet.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <circle class="s f" cx="80" cy="38" r="26" />
  <circle class="s" cx="80" cy="38" r="12" />
  <circle class="ok" cx="80" cy="38" r="4" />
  <path class="s" d="M80 64v14M62 82h36" />
  <path class="s dash" d="M98 82h28" />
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
