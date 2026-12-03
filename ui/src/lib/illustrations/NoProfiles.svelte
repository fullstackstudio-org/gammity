<script lang="ts">
  // No profiles yet: three stacked cards with a slider each, settings that are shared.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="26" y="10" width="108" height="24" rx="4" />
  <path class="s" d="M38 22h56" />
  <circle class="d" cx="62" cy="22" r="3.5" />
  <circle class="ok" cx="120" cy="22" r="3.5" />
  <rect class="s f" x="26" y="38" width="108" height="24" rx="4" />
  <path class="s" d="M38 50h56" />
  <circle class="d" cx="80" cy="50" r="3.5" />
  <path class="s" d="M114 50h12" />
  <rect class="s f" x="26" y="66" width="108" height="24" rx="4" />
  <path class="s" d="M38 78h56" />
  <circle class="d" cx="48" cy="78" r="3.5" />
  <path class="s" d="M114 78h12" />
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
