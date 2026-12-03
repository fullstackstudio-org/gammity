<script lang="ts">
  // No users yet: two people, the first one with a plus beside it.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <circle class="s f" cx="98" cy="38" r="9" />
  <path class="s f" d="M80 76c0-11 8-19 18-19s18 8 18 19z" />
  <circle class="s f" cx="58" cy="36" r="11" />
  <path class="s f" d="M36 78c0-13 10-22 22-22s22 9 22 22z" />
  <circle class="ok" cx="128" cy="30" r="9" />
  <path class="s" d="M128 25v10M123 30h10" />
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
