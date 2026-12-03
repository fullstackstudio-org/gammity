<script lang="ts" module>
  /** Local date as YYYY-MM-DD. */
  export function isoDay(d: Date): string {
    const p = (n: number) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  }

  export const PRESETS = [
    { key: 'today', label: 'Today', days: 0 },
    { key: 'yesterday', label: 'Yesterday', days: 1 },
    { key: '7d', label: 'Last 7 days', days: 6 },
    { key: '30d', label: 'Last 30 days', days: 29 },
  ] as const;

  /** The calendar date of a moment in an IANA time zone (the browser's own zone without one). */
  export function zonedDay(d: Date, timeZone?: string): string {
    if (timeZone) {
      try {
        return new Intl.DateTimeFormat('en-CA', { timeZone, year: 'numeric', month: '2-digit', day: '2-digit' }).format(d);
      } catch {
        // An unknown zone name: fall back to the browser's zone.
      }
    }
    return isoDay(d);
  }

  /** The date `back` days before an ISO date (calendar arithmetic, no zone involved). */
  function shiftDay(iso: string, back: number): string {
    const [y, m, d] = iso.split('-').map(Number);
    return new Date(Date.UTC(y, m - 1, d - back)).toISOString().slice(0, 10);
  }

  /**
   * The from and to dates of a preset, counted back from `now`. With a `timeZone` "today" is the
   * day it is in that zone (the server's), not in the browser's.
   */
  export function presetRange(
    key: (typeof PRESETS)[number]['key'],
    now = new Date(),
    timeZone?: string,
  ): { from: string; to: string } {
    const today = zonedDay(now, timeZone);
    const day = (back: number) => shiftDay(today, back);
    if (key === 'yesterday') return { from: day(1), to: day(1) };
    const p = PRESETS.find((x) => x.key === key)!;
    return { from: day(p.days), to: day(0) };
  }

  const ISO = /^\d{4}-\d{2}-\d{2}$/;
  export function validDay(s: string): boolean {
    if (!ISO.test(s)) return false;
    const d = new Date(`${s}T00:00:00`);
    return !Number.isNaN(d.getTime()) && isoDay(d) === s;
  }
</script>

<script lang="ts">
  // Presets plus an ISO from and to, in place of the native date inputs (which show the browser's
  // own date format). Values are YYYY-MM-DD; the pair is only passed on once both are valid and in order.
  let {
    from = $bindable(),
    to = $bindable(),
    onchange,
    timeZone,
  }: {
    from: string;
    to: string;
    /** The zone "today" is counted in (an IANA name); the browser's own when left out. */
    timeZone?: string;
    onchange?: (range: { from: string; to: string }) => void;
  } = $props();

  const uid = $props.id();
  let custom = $state(false);
  let draftFrom = $state('');
  let draftTo = $state('');

  const active = $derived(PRESETS.find((p) => {
    const r = presetRange(p.key, new Date(), timeZone);
    return r.from === from && r.to === to;
  })?.key);
  const showCustom = $derived(custom || active === undefined);
  const fromBad = $derived(draftFrom !== '' && !validDay(draftFrom));
  const toBad = $derived(draftTo !== '' && !validDay(draftTo));
  const order = $derived(validDay(draftFrom) && validDay(draftTo) && draftFrom > draftTo);

  function pick(key: (typeof PRESETS)[number]['key']) {
    const r = presetRange(key, new Date(), timeZone);
    custom = false;
    from = r.from;
    to = r.to;
    onchange?.(r);
  }

  function openCustom() {
    draftFrom = from;
    draftTo = to;
    custom = true;
  }

  function apply() {
    if (!validDay(draftFrom) || !validDay(draftTo) || draftFrom > draftTo) return;
    from = draftFrom;
    to = draftTo;
    onchange?.({ from, to });
  }

  $effect.pre(() => {
    if (active === undefined && draftFrom === '' && draftTo === '') {
      draftFrom = from;
      draftTo = to;
    }
  });
</script>

<div class="dr" role="group" aria-label="Date range">
  <div class="seg">
    {#each PRESETS as p (p.key)}
      <button type="button" aria-pressed={active === p.key && !custom} onclick={() => pick(p.key)}>{p.label}</button>
    {/each}
    <button type="button" aria-pressed={showCustom} onclick={openCustom}>Custom</button>
  </div>
  {#if showCustom}
    <div class="custom">
      <label class="sr-only" for="{uid}-f">From (YYYY-MM-DD)</label>
      <input id="{uid}-f" class="field compact num" inputmode="numeric" placeholder="YYYY-MM-DD" maxlength="10" aria-invalid={fromBad} bind:value={draftFrom} onchange={apply} />
      <span class="to">to</span>
      <label class="sr-only" for="{uid}-t">To (YYYY-MM-DD)</label>
      <input id="{uid}-t" class="field compact num" inputmode="numeric" placeholder="YYYY-MM-DD" maxlength="10" aria-invalid={toBad || order} bind:value={draftTo} onchange={apply} />
      {#if order}<span class="err">From is after to.</span>{/if}
    </div>
  {/if}
</div>

<style>
  .dr {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-3);
  }
  .dr :global(.seg) {
    flex-wrap: wrap;
    max-width: 100%;
  }
  .custom {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
  }
  .custom input {
    width: 118px;
  }
  .to {
    color: var(--ink-2);
  }
  .err {
    color: var(--alarm);
    font-size: var(--t-meta);
  }
</style>
