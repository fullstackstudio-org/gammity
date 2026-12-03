<script lang="ts">
  // No outputs yet: a stream with three ways out, none of them connected.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="8" y="30" width="44" height="40" rx="4" />
  <path class="ok" d="M24 40l14 10-14 10z" />
  <path class="s" d="M52 50h12" />
  <path class="s dash" d="M68 50V24h22M68 50h22M68 50v26h22" />
  <circle class="ok" cx="66" cy="50" r="3.5" />
  <rect class="s f" x="94" y="12" width="52" height="24" rx="3" />
  <rect class="s f" x="94" y="38" width="52" height="24" rx="3" />
  <rect class="s f" x="94" y="64" width="52" height="24" rx="3" />
  <path class="s" d="M102 24h22M102 50h22M102 76h22" />
  <circle class="d" cx="136" cy="24" r="2" />
  <circle class="d" cx="136" cy="50" r="2" />
  <circle class="d" cx="136" cy="76" r="2" />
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
