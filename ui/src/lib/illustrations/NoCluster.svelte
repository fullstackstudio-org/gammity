<script lang="ts">
  // No cluster yet: three servers that are not joined into a group.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <path class="s dash" d="M80 34L34 62M80 34l46 28M44 74h72" />
  <rect class="s f" x="66" y="8" width="28" height="26" rx="4" />
  <path class="s" d="M66 21h28" />
  <circle class="d" cx="73" cy="14.5" r="1.8" />
  <rect class="s f" x="20" y="62" width="28" height="26" rx="4" />
  <path class="s" d="M20 75h28" />
  <circle class="d" cx="27" cy="68.5" r="1.8" />
  <rect class="s f" x="112" y="62" width="28" height="26" rx="4" />
  <path class="s" d="M112 75h28" />
  <circle class="d" cx="119" cy="68.5" r="1.8" />
  <circle class="ok" cx="80" cy="74" r="3.5" />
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
  .d {
    fill: var(--navy);
    stroke: none;
  }
  .ok {
    fill: var(--onair);
    stroke: none;
  }
</style>
