<script lang="ts">
  // The frame rate of a transcoder or rendition: a whole number (25) or an exact fraction
  // (30000/1001). The generic form cannot draw this setting (it is a number or a string), so it
  // has its own field. Empty keeps the source rate.
  let {
    label = 'Frame rate',
    value = $bindable(),
    disabled = false,
    id,
    error,
  }: { label?: string; value: number | string | null | undefined; disabled?: boolean; id: string; error?: string } = $props();

  const PRESETS = ['25', '30', '50', '60', '24000/1001', '30000/1001', '60000/1001'];

  function change(e: Event) {
    const v = (e.currentTarget as HTMLInputElement).value.trim();
    if (v === '') value = undefined;
    else if (/^\d+$/.test(v)) value = Number(v);
    else value = v;
  }

  const bad = $derived.by(() => {
    if (value === undefined || value === null || value === '') return null;
    if (typeof value === 'number') return value >= 1 && value <= 240 ? null : 'A whole number from 1 to 240.';
    return /^[0-9]{1,6}\/[0-9]{1,6}$/.test(value) ? null : 'A whole number (25) or a fraction (30000/1001).';
  });
</script>

<div class="f">
  <label for={id}>{label}</label>
  <input
    {id}
    class="field num"
    type="text"
    list="{id}-l"
    inputmode="text"
    value={value ?? ''}
    {disabled}
    placeholder="Same as the source"
    autocomplete="off"
    spellcheck="false"
    aria-invalid={bad || error ? true : undefined}
    aria-describedby="{id}-m"
    oninput={change}
  />
  <datalist id="{id}-l">{#each PRESETS as p (p)}<option value={p}></option>{/each}</datalist>
  <p class="m" class:err={bad || error} id="{id}-m">{bad ?? error ?? 'A number or a fraction such as 30000/1001.'}</p>
</div>

<style>
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  label {
    font-size: 13px;
    font-weight: 500;
    color: var(--muted);
  }
  .m {
    margin: 0;
    font-size: 12px;
    line-height: 1.35;
    color: var(--muted);
  }
  .m.err {
    color: var(--alarm);
    font-weight: 500;
  }
</style>
