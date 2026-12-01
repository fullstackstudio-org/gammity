<script lang="ts">
  // No sessions in range: a player frame, paused.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="22" y="10" width="116" height="62" rx="5" />
  <path class="s" d="M72 28v26M88 28v26" />
  <path class="s" d="M22 84h116" />
  <path class="okline" d="M22 84h42" />
  <circle class="ok" cx="64" cy="84" r="3.4" />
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
  .okline {
    fill: none;
    stroke: var(--onair);
    stroke-width: 1.5;
    stroke-linecap: round;
  }
</style>
