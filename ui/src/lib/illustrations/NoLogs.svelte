<script lang="ts">
  // No log lines yet: a terminal window with a blinking cursor.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="16" y="16" width="128" height="68" rx="4" />
  <path class="s" d="M16 30h128" />
  <circle class="d" cx="26" cy="23" r="2" />
  <circle class="d" cx="34" cy="23" r="2" />
  <path class="s" d="M28 42h44M28 54h68" />
  <path class="ok" d="M28 64h8v8h-8z" />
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
  .d {
    fill: var(--navy);
    stroke: none;
  }
  .ok {
    fill: var(--onair);
    stroke: none;
  }
</style>
