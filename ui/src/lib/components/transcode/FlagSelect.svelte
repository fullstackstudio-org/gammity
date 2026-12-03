<script lang="ts">
  // A select whose options the capability probe can flag: an option that cannot work on this node
  // stays selectable (the config may be for another node) but carries "not available here" and,
  // when it is the chosen one, the reason below the control. Drawn like every other field of a
  // form section: label (with the default on the same line, right), control, help line.
  let {
    label,
    value = $bindable(),
    options,
    unset,
    disabled = false,
    hint,
    note,
    id,
    onchange,
  }: {
    label: string;
    value: string | null | undefined;
    options: { value: string; label?: string; ok?: boolean; reason?: string }[];
    /** Text of the empty option (the value is left unset); without it the select has no empty option. */
    unset?: string;
    disabled?: boolean;
    hint?: string;
    /** Small text right of the label ("Default: Automatic"). */
    note?: string;
    id: string;
    /** Called with the new value (undefined for the empty option) after `value` was set. */
    onchange?: (value: string | undefined) => void;
  } = $props();

  const chosen = $derived(options.find((o) => o.value === value));
  const flagged = $derived(chosen && chosen.ok === false ? (chosen.reason ?? 'Not available on this node') : null);

  function change(e: Event) {
    const v = (e.currentTarget as HTMLSelectElement).value;
    const next = v === '' ? undefined : v;
    if (onchange) onchange(next);
    else value = next;
  }
</script>

<div class="f">
  <div class="cap">
    <label for={id}>{label}</label>
    {#if note}<span class="dflt num" data-default>{note}</span>{/if}
  </div>
  <select {id} class="field" {disabled} aria-invalid={flagged ? true : undefined} aria-describedby="{id}-m" onchange={change}>
    {#if unset !== undefined}<option value="" selected={value === undefined || value === null || value === ''}>{unset}</option>{/if}
    {#each options as o (o.value)}
      <option value={o.value} selected={value === o.value}>{o.label ?? o.value}{o.ok === false ? ' (not available here)' : ''}</option>
    {/each}
  </select>
  <p class="m" class:warn={flagged} id="{id}-m">{flagged ?? hint ?? ''}</p>
</div>

<style>
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .cap {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    justify-content: space-between;
    column-gap: var(--s-3);
  }
  label {
    font-size: var(--t-body);
    line-height: 20px;
    font-weight: 500;
    color: var(--ink);
  }
  .dflt {
    color: var(--ink-3);
    font-size: var(--t-meta);
    white-space: nowrap;
  }
  .m {
    margin: 0;
    max-width: 62ch;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .m:empty {
    display: none;
  }
  .m.warn {
    color: var(--caution);
    font-weight: 500;
  }
</style>
