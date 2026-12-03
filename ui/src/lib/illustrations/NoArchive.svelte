<script lang="ts">
  // Nothing recorded yet: an empty timeline of segments with a record dot at its start.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="12" y="24" width="136" height="36" rx="4" />
  <path class="s" d="M44 24v36M76 24v36M108 24v36" />
  <circle class="ok" cx="28" cy="42" r="5" />
  <path class="s" d="M12 76h136M12 72v8M44 72v8M76 72v8M108 72v8M148 72v8" />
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
