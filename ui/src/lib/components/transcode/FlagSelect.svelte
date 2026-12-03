<script lang="ts">
  // A select whose options the capability probe can flag: an option that cannot work on this node
  // stays selectable (the config may be for another node) but carries "not available here" and,
  // when it is the chosen one, the reason below the control.
  let {
    label,
    value = $bindable(),
    options,
    unset,
    disabled = false,
    hint,
    id,
  }: {
    label: string;
    value: string | null | undefined;
    options: { value: string; label?: string; ok?: boolean; reason?: string }[];
    /** Text of the empty option (the value is left unset); without it the select has no empty option. */
    unset?: string;
    disabled?: boolean;
    hint?: string;
    id: string;
  } = $props();

  const chosen = $derived(options.find((o) => o.value === value));
  const flagged = $derived(chosen && chosen.ok === false ? (chosen.reason ?? 'Not available on this node') : null);

  function change(e: Event) {
    const v = (e.currentTarget as HTMLSelectElement).value;
    value = v === '' ? undefined : v;
  }
</script>

<div class="f">
  <label for={id}>{label}</label>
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
    gap: 4px;
    min-width: 0;
  }
  label {
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink);
  }
  .m {
    margin: 0;
    min-height: 0;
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
