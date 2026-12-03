<script lang="ts">
  // No peers yet: one server that offers streams, and two servers that may not read from it yet.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="8" y="26" width="46" height="48" rx="4" />
  <path class="s" d="M8 42h46M8 58h46" />
  <circle class="d" cx="17" cy="34" r="2" />
  <circle class="d" cx="17" cy="50" r="2" />
  <circle class="d" cx="17" cy="66" r="2" />
  <path class="s" d="M26 34h20M26 50h20M26 66h20" />
  <path class="s" d="M54 50h12" />
  <path class="s dash" d="M70 50V30h34M70 50V70h34" />
  <circle class="ok" cx="68" cy="50" r="3.5" />
  <rect class="s f" x="108" y="16" width="44" height="28" rx="4" />
  <path class="s" d="M108 30h44" />
  <circle class="d" cx="117" cy="23" r="2" />
  <rect class="s f" x="108" y="56" width="44" height="28" rx="4" />
  <path class="s" d="M108 70h44" />
  <circle class="d" cx="117" cy="63" r="2" />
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
