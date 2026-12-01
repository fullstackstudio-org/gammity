<script lang="ts">
  // No softcams: a smartcard going into a reader.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="50" y="10" width="60" height="46" rx="5" />
  <rect class="s" x="60" y="20" width="16" height="13" rx="2" />
  <path class="s" d="M60 26.5h16M68 20v13" />
  <path class="s" d="M84 24h16M84 32h10" />
  <rect class="s f" x="26" y="46" width="108" height="36" rx="5" />
  <path class="s" d="M38 58h84" />
  <circle class="ok" cx="122" cy="72" r="3" />
  <path class="s" d="M38 72h30" />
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
