<script lang="ts">
  // No transcoded streams yet: one source picture that feeds a stack of smaller frames, a stream
  // becoming several renditions.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="8" y="30" width="48" height="40" rx="4" />
  <path class="s" d="M14 62l11-12 8 8 7-6 10 10" />
  <circle class="s" cx="44" cy="40" r="3" />
  <path class="s" d="M56 50h14V22h14M70 50h14M70 50v28h14" />
  <rect class="s f" x="84" y="12" width="38" height="22" rx="3" />
  <rect class="s f" x="84" y="39" width="30" height="22" rx="3" />
  <rect class="s f" x="84" y="66" width="22" height="22" rx="3" />
  <path class="s" d="M122 23h8M114 50h16M106 77h24" />
  <path class="ok" d="M96 17l9 6-9 6z" />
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
