<script lang="ts" module>
  import type { MarkState } from '../components/StatusMark.svelte';

  /** One choice: the value that is stored and a secondary text (name, type, URL) that helps pick. */
  export interface Choice {
    value: string;
    detail?: string;
    /** Shown instead of the value when it reads better (a name for an id). */
    title?: string;
    /** A status lamp in front of the row (adapter lock, softcam connection, stream state). */
    status?: MarkState;
  }
</script>

<script lang="ts">
  import StatusMark from '../components/StatusMark.svelte';

  // A select you can search: type to filter, every option shows its id and a secondary text.
  // The listbox is a popover in the top layer, positioned from the field: it takes no room in
  // the page while closed or open, and no dialog or scroll container can clip it. ARIA combobox
  // with a listbox. Variants: one value (optionally cleared, optionally free text
  // where the options are only suggestions, optionally with "Add ..." as the last option) and
  // several values shown as chips. Read-only it is plain text.
  let {
    id,
    label,
    options = [],
    value = $bindable(),
    values = $bindable(),
    multiple = false,
    placeholder = 'Search',
    disabled = false,
    invalid = false,
    describedby,
    clearable = false,
    noneLabel = 'None',
    free = false,
    creatable = false,
    createLabel = (q: string) => `Add “${q}”`,
    oncreate,
    canCreate,
    extra,
    plain = false,
    mono = false,
    onopen,
    onquery,
    loading = false,
    onchange,
  }: {
    id: string;
    /** Accessible name when no visible label points at the input. */
    label?: string;
    options?: Choice[];
    /** Single: the chosen value. */
    value?: string | undefined;
    /** Multiple: the chosen values, shown as chips. */
    values?: string[] | undefined;
    multiple?: boolean;
    placeholder?: string;
    disabled?: boolean;
    invalid?: boolean;
    describedby?: string;
    /** Single: offers `noneLabel` as the first option, for a setting that may be empty. */
    clearable?: boolean;
    noneLabel?: string;
    /** Single: what is typed is the value; the options are suggestions. */
    free?: boolean;
    /** Offers "Add ..." as the last option for what is typed and is not an option. */
    creatable?: boolean;
    createLabel?: (query: string) => string;
    /** Called with the typed text instead of storing it, for a creation that needs more. */
    oncreate?: (query: string) => void;
    /** Whether typed text may be added (default: any text that is not an option). */
    canCreate?: (query: string) => boolean;
    /** A last option that does something else ("New EPG source from URL..."). */
    extra?: { label: string; onpick: () => void };
    /** Read-only: plain text. */
    plain?: boolean;
    mono?: boolean;
    /** Called when the list opens (to load the options lazily). */
    onopen?: () => void;
    /** Called with the typed text, for options that come from a server (the caller swaps `options`). */
    onquery?: (query: string) => void;
    /** The options are still being fetched. */
    loading?: boolean;
    /** Single: called with the new value after the person picks or types one. */
    onchange?: (value: string | undefined) => void;
  } = $props();

  let open = $state(false);
  let query = $state('');
  let active = $state(0);
  /** Free text: the options only filter once the person types. */
  let typedYet = $state(false);
  let wrap = $state<HTMLDivElement>();
  let box = $state({ top: 0, left: 0, width: 0, up: false });

  interface Row {
    kind: 'none' | 'option' | 'create' | 'extra';
    value: string;
    detail?: string;
    text: string;
    status?: MarkState;
  }

  const chosen = $derived(multiple ? (values ?? []) : []);
  const detailOf = (v: string | undefined) => options.find((o) => o.value === v)?.detail;

  const rows = $derived.by((): Row[] => {
    const words = (free && !typedYet ? '' : query).trim().toLowerCase().split(/\s+/).filter(Boolean);
    const hit = (o: Choice) => {
      const hay = `${o.value} ${o.title ?? ''} ${o.detail ?? ''}`.toLowerCase();
      return words.every((w) => hay.includes(w));
    };
    const out: Row[] = [];
    if (!multiple && clearable && words.length === 0) out.push({ kind: 'none', value: '', text: noneLabel });
    for (const o of options) {
      if (multiple && chosen.includes(o.value)) continue;
      if (hit(o)) out.push({ kind: 'option', value: o.value, detail: o.detail, text: o.title ?? o.value, status: o.status });
    }
    const q = query.trim();
    if (creatable && q !== '' && !options.some((o) => o.value === q) && !chosen.includes(q) && (canCreate?.(q) ?? true)) {
      out.push({ kind: 'create', value: q, text: createLabel(q) });
    }
    if (extra) out.push({ kind: 'extra', value: '', text: extra.label });
    return out;
  });

  const titleOf = (v: string | undefined) => options.find((o) => o.value === v)?.title;
  const shown = $derived(open ? query : multiple || free ? (value ?? '') : (titleOf(value) ?? value ?? ''));
  const currentDetail = $derived(multiple || free ? undefined : detailOf(value));
  const hint = $derived(open && !multiple && value ? (titleOf(value) ?? value) : placeholder);

  function place() {
    if (!wrap) return;
    const r = wrap.getBoundingClientRect();
    const below = window.innerHeight - r.bottom;
    box = { top: r.bottom, left: r.left, width: r.width, up: below < 220 && r.top > below };
    if (box.up) box.top = r.top;
  }

  function show() {
    if (open || disabled) return;
    open = true;
    typedYet = false;
    query = free && !multiple ? (value ?? '') : '';
    active = 0;
    place();
    onopen?.();
  }

  function close() {
    open = false;
    query = '';
  }

  function pick(row: Row) {
    if (row.kind === 'extra') {
      extra?.onpick();
    } else if (row.kind === 'create' && oncreate) {
      oncreate(row.value);
    } else if (multiple) {
      if (!chosen.includes(row.value)) values = [...chosen, row.value];
    } else {
      value = row.kind === 'none' || row.value === '' ? undefined : row.value;
      onchange?.(value);
    }
    query = '';
    active = 0;
    // The list closes after a pick (it would cover what is below); typing or an arrow opens it again.
    open = false;
  }

  function typed(e: Event) {
    const text = (e.currentTarget as HTMLInputElement).value;
    if (!open) show();
    query = text;
    typedYet = true;
    active = 0;
    onquery?.(text);
    if (free && !multiple) {
      value = query === '' ? undefined : query;
      onchange?.(value);
    }
  }

  function remove(i: number) {
    values = chosen.filter((_, n) => n !== i);
  }

  function key(e: KeyboardEvent) {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (!open) show();
      else active = Math.min(active + 1, rows.length - 1);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (!open) show();
      else active = Math.max(active - 1, 0);
    } else if (e.key === 'Enter') {
      if (open && rows[active]) {
        e.preventDefault();
        pick(rows[active]);
      } else if (open) {
        e.preventDefault();
        close();
      }
    } else if (e.key === ',' && multiple && creatable && query.trim() !== '') {
      e.preventDefault();
      pick({ kind: 'create', value: query.trim(), text: '' });
    } else if (e.key === 'Escape') {
      if (open) {
        e.preventDefault();
        e.stopPropagation();
        close();
      }
    } else if (e.key === 'Backspace' && multiple && query === '' && chosen.length > 0) {
      remove(chosen.length - 1);
    } else if (e.key === 'Tab') {
      if (multiple && creatable && query.trim() !== '' && rows.length === 1 && rows[0].kind === 'create') pick(rows[0]);
      close();
    }
  }

  /** Puts the listbox in the top layer as soon as it exists. */
  function toplayer(node: HTMLElement) {
    node.showPopover();
  }

  function out(e: FocusEvent) {
    if (!wrap?.contains(e.relatedTarget as Node | null)) close();
  }

  $effect(() => {
    if (!open) return;
    const again = () => place();
    window.addEventListener('resize', again);
    window.addEventListener('scroll', again, true);
    return () => {
      window.removeEventListener('resize', again);
      window.removeEventListener('scroll', again, true);
    };
  });

  $effect(() => {
    if (active >= rows.length) active = Math.max(0, rows.length - 1);
  });
</script>

{#if plain}
  <span class="pv" class:mono>{multiple ? chosen.join(', ') : (value ?? '')}</span>
{:else}
  <div class="ss field" class:invalid class:multi={multiple} class:off={disabled} bind:this={wrap} onfocusout={out}>
    {#each chosen as item, i (item)}
      <span class="chip-v">
        <span class="mono">{item}</span>
        <button type="button" aria-label="Remove {item}" {disabled} onclick={() => remove(i)}>×</button>
      </span>
    {/each}
    <input
      {id}
      type="text"
      class="bare"
      class:mono
      role="combobox"
      aria-expanded={open}
      aria-controls="{id}-lb"
      aria-autocomplete="list"
      aria-activedescendant={open && rows[active] ? `${id}-o${active}` : undefined}
      aria-label={label}
      aria-describedby={describedby}
      aria-invalid={invalid}
      autocomplete="off"
      spellcheck="false"
      {disabled}
      placeholder={hint}
      value={shown}
      onfocus={show}
      onclick={show}
      oninput={typed}
      onkeydown={key}
    />
    {#if currentDetail && !open}<span class="cur-detail" title={currentDetail}>{currentDetail}</span>{/if}
    <button type="button" class="caret" tabindex="-1" aria-label="Show the options" {disabled} onmousedown={(e) => e.preventDefault()} onclick={() => (open ? close() : show())}>
      <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M1 3l4 4 4-4" fill="none" stroke="currentColor" stroke-width="1.6" /></svg>
    </button>
    {#if open}
      <ul
        use:toplayer
        popover="manual"
        id="{id}-lb"
        class="list"
        role="listbox"
        aria-label={label}
        aria-multiselectable={multiple}
        style:left="{box.left}px"
        style:width="{box.width}px"
        style:top={box.up ? undefined : `${box.top + 2}px`}
        style:bottom={box.up ? `${window.innerHeight - box.top + 2}px` : undefined}
      >
        {#each rows as row, i (row.kind + row.value)}
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <li
            id="{id}-o{i}"
            role="option"
            aria-selected={row.kind === 'option' && !multiple && row.value === value}
            class:active={i === active}
            class:create={row.kind === 'create' || row.kind === 'extra'}
            onmousedown={(e) => e.preventDefault()}
            onclick={() => pick(row)}
            onmouseenter={() => (active = i)}
          >
            {#if row.status}<span class="st"><StatusMark status={row.status} word={false} /></span>{/if}
            <span class="v" class:mono={row.kind === 'option' && mono}>{row.text}</span>
            {#if row.detail}<span class="d">{row.detail}</span>{/if}
          </li>
        {:else}
          <li class="none" role="presentation">{loading ? 'Searching' : 'No match'}{!loading && (free || creatable) ? '. Keep typing to use your own value.' : '.'}</li>
        {/each}
      </ul>
    {/if}
  </div>
{/if}

<style>
  .ss {
    position: relative;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
    padding: 2px 7px 2px 8px;
    min-height: 36px;
    box-sizing: border-box;
  }
  .ss:focus-within {
    border-color: var(--navy);
    box-shadow: 0 0 0 3px var(--navy-tint);
  }
  /*
    One value: the value on the left, its description on the right (cut with an ellipsis) and the
    chevron always on the same line; the field never wraps. The value takes the width it needs
    (field-sizing where the browser has it) and the description gives way first.
  */
  .ss:not(.multi) {
    flex-wrap: nowrap;
  }
  .ss:not(.multi) .bare {
    flex: 1 1 auto;
    min-width: 4ch;
    width: 0;
  }
  @supports (field-sizing: content) {
    .ss:not(.multi) .bare {
      field-sizing: content;
      width: auto;
      max-width: 100%;
    }
  }
  .ss:not(.multi) .cur-detail {
    flex: 0 1 auto;
    min-width: 0;
    max-width: 60%;
    text-align: right;
  }
  .caret {
    flex: none;
  }
  .ss.invalid {
    border-color: var(--alarm);
  }
  .ss.off {
    opacity: 0.65;
  }
  .bare {
    flex: 1;
    min-width: 90px;
    border: 0;
    outline: 0;
    background: transparent;
    color: inherit;
    font: inherit;
    padding: 4px 2px;
  }
  .bare::placeholder {
    color: var(--ink);
    opacity: 0.8;
  }
  .ss.multi .bare::placeholder {
    color: var(--ink-3);
    opacity: 1;
  }
  .cur-detail {
    max-width: 45%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--ink-3);
    font-size: var(--t-meta);
  }
  .caret {
    all: unset;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    cursor: pointer;
    color: var(--ink-3);
    border-radius: 4px;
  }
  .caret:hover {
    color: var(--ink);
  }
  .chip-v {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    background: var(--frame-bg);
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
    color: var(--ink-3);
  }
  .chip-v button:hover {
    color: var(--alarm);
  }
  .chip-v button:focus-visible {
    outline: 2px solid var(--navy);
  }
  /* A popover (top layer): the UA's centring (inset 0, margin auto) is reset; left, width and top or bottom are inline. */
  .list {
    position: fixed;
    inset: auto;
    margin: 0;
    padding: 4px;
    list-style: none;
    max-height: 260px;
    overflow-y: auto;
    background: var(--paper);
    color: var(--ink);
    border: 1px solid var(--line);
    border-radius: var(--r-dialog);
    box-shadow: var(--shadow-float);
    box-sizing: border-box;
    max-width: calc(100vw - 16px);
    transform-origin: top center;
    animation: list-in 160ms var(--ease-out);
  }
  @keyframes list-in {
    from {
      opacity: 0;
      transform: scale(0.97);
    }
  }
  .list li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 2px 10px;
    padding: 6px 8px;
    border-radius: var(--r-control);
    cursor: pointer;
    font-size: var(--t-body);
  }
  .list li.active {
    background: var(--frame-bg);
  }
  .list li[aria-selected='true'] .v {
    color: var(--navy);
    font-weight: 600;
  }
  .list li.create .v {
    color: var(--navy);
    font-weight: 600;
  }
  .list li.none {
    cursor: default;
    color: var(--ink-3);
  }
  .st {
    display: inline-grid;
  }
  .d {
    color: var(--ink-3);
    font-size: var(--t-meta);
    overflow-wrap: anywhere;
  }
  .pv {
    overflow-wrap: anywhere;
  }
</style>
