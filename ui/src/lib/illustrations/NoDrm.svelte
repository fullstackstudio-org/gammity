<script lang="ts">
  // No key providers yet: a key and a shield with a keyhole, joined by a link that is not made yet.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <path class="s f" d="M112 18l26 8v22c0 17-11 27-26 34-15-7-26-17-26-34V26z" />
  <circle class="ok" cx="112" cy="44" r="4.5" />
  <path class="s" d="M112 49v10" />
  <circle class="s f" cx="24" cy="50" r="11" />
  <circle class="d" cx="24" cy="50" r="3" />
  <path class="s" d="M35 50h32M54 50v9M62 50v6" />
  <path class="s dash" d="M70 50h12" />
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
