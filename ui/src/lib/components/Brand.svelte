<script lang="ts">
  // The gammity mark (petrol badge, white "g", green tally light) and the outlined wordmark.
  // Both are inline SVG; the wordmark uses the exact outlines of docs/brand/gammity-wordmark.svg.
  import { wordmark } from '../brand-wordmark';

  let { part, height = 24 }: { part: 'mark' | 'word'; height?: number } = $props();
</script>

{#if part === 'mark'}
  <svg width={height} height={height} viewBox="0 0 32 32" aria-hidden="true" class="brand-mark">
    <rect width="32" height="32" rx="7" fill="#0B6577" />
    <circle cx="14.5" cy="14" r="5.6" fill="none" stroke="#FFFFFF" stroke-width="3.2" />
    <path
      d="M20.1 9.2V21a5.4 5.4 0 0 1-5.4 5.4H10.5"
      fill="none"
      stroke="#FFFFFF"
      stroke-width="3.2"
      stroke-linecap="round"
    />
    <circle cx="25.4" cy="6.6" r="2.7" fill="#3DDC84" />
  </svg>
{:else}
  <svg
    width={(wordmark.width / wordmark.height) * height}
    {height}
    viewBox={wordmark.viewBox}
    aria-hidden="true"
    class="brand-word"
  >
    <path fill="currentColor" d={wordmark.letters} />
    <circle cx={wordmark.dot.cx} cy={wordmark.dot.cy} r={wordmark.dot.r} fill="#3DDC84" />
  </svg>
{/if}
