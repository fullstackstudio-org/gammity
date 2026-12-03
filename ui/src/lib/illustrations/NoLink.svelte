<script lang="ts">
  // No link or cluster yet: two servers with a link line between them that is not connected.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="8" y="26" width="46" height="48" rx="4" />
  <path class="s" d="M8 42h46M8 58h46" />
  <circle class="d" cx="17" cy="34" r="2" />
  <circle class="d" cx="17" cy="50" r="2" />
  <circle class="d" cx="17" cy="66" r="2" />
  <path class="s" d="M26 34h20M26 50h20M26 66h20" />
  <rect class="s f" x="106" y="26" width="46" height="48" rx="4" />
  <path class="s" d="M106 42h46M106 58h46" />
  <circle class="d" cx="115" cy="34" r="2" />
  <circle class="d" cx="115" cy="50" r="2" />
  <circle class="d" cx="115" cy="66" r="2" />
  <path class="s" d="M124 34h20M124 50h20M124 66h20" />
  <path class="s" d="M54 50h14M92 50h14" />
  <path class="s dash" d="M72 50h16" />
  <circle class="ok" cx="80" cy="50" r="3.5" />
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
