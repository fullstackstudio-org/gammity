<script lang="ts">
  // A list of short values shown as chips: type a value and press Enter or comma to add it.
  let {
    items = $bindable(),
    id,
    label,
    suggestions,
    numeric = false,
    placeholder = 'Add a value',
    invalid = false,
    describedby,
    disabled = false,
  }: {
    items: (string | number)[] | undefined;
    id: string;
    label: string;
    /** Id of a `<datalist>` with suggestions. */
    suggestions?: string;
    /** Whole numbers are stored as numbers. */
    numeric?: boolean;
    placeholder?: string;
    invalid?: boolean;
    describedby?: string;
    disabled?: boolean;
  } = $props();

  let draft = $state('');

  function parse(text: string): string | number {
    return numeric && /^\d+$/.test(text) ? Number(text) : text;
  }

  function add() {
    const parts = draft
      .split(',')
      .map((p) => p.trim())
      .filter((p) => p !== '');
    if (parts.length === 0) return;
    const next = [...(items ?? [])];
    for (const p of parts) {
      const v = parse(p);
      if (!next.includes(v)) next.push(v);
    }
    items = next;
    draft = '';
  }

  function remove(i: number) {
    items = (items ?? []).filter((_, n) => n !== i);
  }

  function onkey(e: KeyboardEvent) {
    if (e.key === 'Enter' || e.key === ',') {
      e.preventDefault();
      add();
    } else if (e.key === 'Backspace' && draft === '' && (items?.length ?? 0) > 0) {
      remove((items?.length ?? 1) - 1);
    }
  }
</script>

<div class="tags field" class:invalid>
  {#each items ?? [] as item, i (item)}
    <span class="chip-v">
      <span class="mono">{item}</span>
      <button type="button" aria-label="Remove {item}" {disabled} onclick={() => remove(i)}>×</button>
    </span>
  {/each}
  <input
    {id}
    type="text"
    class="bare"
    list={suggestions}
    bind:value={draft}
    {placeholder}
    {disabled}
    aria-label={label}
    aria-describedby={describedby}
    aria-invalid={invalid}
    autocomplete="off"
    onkeydown={onkey}
    onblur={add}
  />
</div>

<style>
  .tags {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
    padding: 3px 6px;
    min-height: 34px;
  }
  .tags:focus-within {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .tags.invalid {
    border-color: var(--alarm);
  }
  .chip-v {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    border: 1px solid var(--line);
    background: var(--surface-2);
    border-radius: 4px;
    padding: 0 2px 0 7px;
    line-height: 22px;
  }
  .chip-v button {
    all: unset;
    cursor: pointer;
    width: 18px;
    height: 18px;
    text-align: center;
    line-height: 18px;
    border-radius: 3px;
    color: var(--muted);
  }
  .chip-v button:hover {
    color: var(--alarm);
  }
  .chip-v button:focus-visible {
    outline: 2px solid var(--accent);
  }
  .bare {
    flex: 1;
    min-width: 110px;
    border: 0;
    outline: 0;
    background: transparent;
    color: inherit;
    font: inherit;
    padding: 3px 2px;
  }
</style>
