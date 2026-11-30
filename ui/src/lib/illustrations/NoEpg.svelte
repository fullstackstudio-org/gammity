<script lang="ts">
  // No EPG source: a programme guide grid with one programme block marked.
  let { width = 160 }: { width?: number } = $props();
</script>

<svg {width} height={width * 0.625} viewBox="0 0 160 100" fill="none" aria-hidden="true">
  <rect class="s f" x="10" y="10" width="140" height="80" rx="5" />
  <path class="s" d="M44 20v62M10 28h140" />
  <path class="s" d="M60 22v4M84 22v4M108 22v4M132 22v4" />
  <rect class="s" x="16" y="34" width="22" height="10" rx="2" />
  <rect class="s" x="16" y="52" width="22" height="10" rx="2" />
  <rect class="s" x="16" y="70" width="22" height="10" rx="2" />
  <rect class="s" x="50" y="34" width="38" height="10" rx="2" />
  <rect class="s" x="92" y="34" width="50" height="10" rx="2" />
  <rect class="s" x="50" y="52" width="54" height="10" rx="2" />
  <rect x="108" y="52" width="34" height="10" rx="2" fill="var(--onair-tint)" stroke="var(--onair)" stroke-width="1.5" />
  <rect class="s" x="50" y="70" width="24" height="10" rx="2" />
  <rect class="s" x="78" y="70" width="64" height="10" rx="2" />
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
</style>
