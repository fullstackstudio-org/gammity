<script lang="ts">
  // No DVB adapters: a PCIe tuner card with its bracket and a coax lead.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="12" y="28" width="108" height="42" rx="3" />
  <path class="s" d="M26 70v8M34 70v8M42 70v8M50 70v8M58 70v8M66 70v8M74 70v8M82 70v8M104 70v8" />
  <rect class="s" x="26" y="38" width="26" height="20" rx="2" />
  <path class="s" d="M60 40h30M60 48h42M60 56h24" />
  <rect class="s f" x="120" y="22" width="9" height="56" rx="2" />
  <circle class="s" cx="124.5" cy="36" r="4" />
  <path class="s" d="M129 36c14 0 14 26 27 26" />
  <circle class="ok" cx="108" cy="36" r="2.6" />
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
