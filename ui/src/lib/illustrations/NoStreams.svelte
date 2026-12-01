<script lang="ts">
  // No streams yet: a source, the box that processes it, and the screens it feeds.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="8" y="38" width="26" height="24" rx="4" />
  <path class="s" d="M16 50h10M21 45v10" />
  <path class="s" d="M34 50h28" />
  <rect class="s f" x="62" y="32" width="36" height="36" rx="5" />
  <path class="s" d="M70 43h20M70 50h20M70 57h12" />
  <path class="s" d="M98 50h8V22h12M106 50h12M106 50v28h12" />
  <rect class="s f" x="118" y="12" width="34" height="20" rx="3" />
  <rect class="s f" x="118" y="40" width="34" height="20" rx="3" />
  <rect class="s f" x="118" y="68" width="34" height="20" rx="3" />
  <path class="ok" d="M131 45l9 5-9 5z" />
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
