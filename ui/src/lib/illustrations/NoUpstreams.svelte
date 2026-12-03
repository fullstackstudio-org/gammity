<script lang="ts">
  // No upstreams yet: two servers that could feed one server, not connected yet.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="8" y="16" width="44" height="28" rx="4" />
  <path class="s" d="M8 30h44" />
  <circle class="d" cx="17" cy="23" r="2" />
  <rect class="s f" x="8" y="56" width="44" height="28" rx="4" />
  <path class="s" d="M8 70h44" />
  <circle class="d" cx="17" cy="63" r="2" />
  <path class="s dash" d="M56 30h30V50M56 70h30V50" />
  <path class="s" d="M86 50h8" />
  <path class="s" d="M90 46l5 4-5 4" />
  <circle class="ok" cx="86" cy="50" r="3.5" />
  <rect class="s f" x="106" y="26" width="46" height="48" rx="4" />
  <path class="s" d="M106 42h46M106 58h46" />
  <circle class="d" cx="115" cy="34" r="2" />
  <circle class="d" cx="115" cy="50" r="2" />
  <circle class="d" cx="115" cy="66" r="2" />
  <path class="s" d="M124 34h20M124 50h20M124 66h20" />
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
