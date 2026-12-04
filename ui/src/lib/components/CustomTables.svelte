<script lang="ts">
  // Custom tables of a stream or multiplex (an expert setting, shown under "More options"): a row
  // per table with on/off, Edit and Remove, "Add table" and "Import TSDuck XML". Edit opens the
  // entry as JSON with a live preview from the server: the decoded table, its sections, size and
  // bit rate, or the problem with its place in the table.
  import { api, ApiFailure } from '../api';
  import type { CustomTableImport, CustomTablePreview } from '../api-types';
  import {
    blankEntry,
    entryText,
    parseEntry,
    rateText,
    tableFacts,
    tableLabel,
    pidText,
    withDecoded,
    type CustomTableEntry,
  } from '../customtables';
  import ConfirmButton from './ConfirmButton.svelte';
  import Icon from './Icon.svelte';
  import JsonEditor from './JsonEditor.svelte';
  import Toggle from './Toggle.svelte';

  let {
    value = $bindable(),
    editable = true,
    problems = [],
    listProblems = [],
    docs = 'docs/custom-tables.md',
  }: {
    value: CustomTableEntry[] | undefined;
    editable?: boolean;
    /** Validation messages per entry (`entryProblems`). */
    problems?: string[];
    /** Validation messages of the list as a whole. */
    listProblems?: string[];
    docs?: string;
  } = $props();

  const list = $derived(value ?? []);

  /** The entry being edited (`list.length` for a new one), and its text. */
  let editing = $state<number | null>(null);
  let text = $state('');
  let preview = $state<CustomTablePreview | null>(null);
  let problem = $state<string | null>(null);
  let previewing = $state(false);
  let importNote = $state<{ added: number; warnings: string[]; error?: string } | null>(null);
  let fileInput: HTMLInputElement | undefined = $state();

  function setList(next: CustomTableEntry[]) {
    value = next.length > 0 ? next : undefined;
  }

  function edit(i: number) {
    editing = i;
    text = entryText(i < list.length ? list[i] : blankEntry());
    importNote = null;
  }

  function apply() {
    if (editing === null) return;
    const parsed = parseEntry(text);
    if (!parsed.entry) return;
    const next = [...list];
    if (editing < next.length) next[editing] = parsed.entry;
    else next.push(parsed.entry);
    setList(next);
    editing = null;
  }

  function remove(i: number) {
    setList(list.filter((_, k) => k !== i));
    if (editing === i) editing = null;
  }

  function setEnabled(i: number, on: boolean) {
    const next = [...list];
    const { enabled: _e, ...rest } = next[i];
    next[i] = on ? rest : { ...rest, enabled: false };
    setList(next);
  }

  // The preview follows the text, 400 ms after the last change.
  $effect(() => {
    if (editing === null) return;
    const current = text;
    const timer = setTimeout(() => void runPreview(current), 400);
    return () => clearTimeout(timer);
  });

  async function runPreview(current: string) {
    const parsed = parseEntry(current);
    if (!parsed.entry) {
      preview = null;
      problem = parsed.error ?? null;
      return;
    }
    previewing = true;
    try {
      preview = await api.post<CustomTablePreview>('/custom-tables/preview', parsed.entry);
      problem = null;
    } catch (e) {
      preview = null;
      if (e instanceof ApiFailure) {
        const d = e.details[0];
        problem = d && d.path ? `${d.path}: ${d.message}` : e.message;
      } else problem = String(e);
    } finally {
      if (current === text) previewing = false;
    }
  }

  function toJson() {
    const parsed = parseEntry(text);
    if (!parsed.entry || !preview?.decoded) return;
    text = entryText(withDecoded(parsed.entry, preview.decoded as Record<string, unknown>));
  }

  async function importFile(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    input.value = '';
    if (!file) return;
    try {
      const xml = await file.text();
      const result = await api.raw<CustomTableImport>('/custom-tables/import/tsduck', new Blob([xml], { type: 'application/xml' }), 'application/xml');
      setList([...list, ...(result.tables as CustomTableEntry[])]);
      importNote = { added: result.tables.length, warnings: result.warnings };
    } catch (e) {
      importNote = { added: 0, warnings: [], error: e instanceof ApiFailure ? e.message : String(e) };
    }
  }

  const isBinary = $derived.by(() => {
    const parsed = parseEntry(text);
    return !!parsed.entry && !parsed.entry.table && ((parsed.entry.hex?.length ?? 0) > 0 || (parsed.entry.base64?.length ?? 0) > 0);
  });
  const decodedText = $derived(preview?.decoded ? JSON.stringify(preview.decoded, null, 2) : '');
</script>

<div class="ct">
  <p class="help">
    Tables of your own, sent next to the tables gammity generates or instead of one. Write them as JSON, paste binary sections in
    hexadecimal or base64, or import a TSDuck XML file. gammity computes the CRC and moves the version on when a table changes.
    See <span class="mono">{docs}</span>.
  </p>

  {#each listProblems as m (m)}<p class="err">{m}</p>{/each}

  {#if list.length > 0}
    <ul class="rows">
      {#each list as t, i (i)}
        <li class="row" class:off={t.enabled === false}>
          <div class="main">
            <Toggle
              checked={t.enabled !== false}
              disabled={!editable}
              label={tableLabel(t, i)}
              help={tableFacts(t)}
              onchange={(on) => setEnabled(i, on)}
            />
            {#if problems[i]}<p class="err">{problems[i]}</p>{/if}
          </div>
          {#if editable}
            <div class="acts">
              <button type="button" class="btn small" onclick={() => edit(i)} aria-label="Edit {tableLabel(t, i)}">Edit</button>
              <ConfirmButton
                label="Remove"
                small
                danger
                confirmText="Remove {tableLabel(t, i)}?"
                detail="The table is no longer sent once you save."
                onconfirm={() => remove(i)}
              />
            </div>
          {/if}
        </li>
      {/each}
    </ul>
  {:else}
    <p class="t-small empty">No custom tables. gammity sends only the tables it generates.</p>
  {/if}

  {#if editable}
    <div class="bar">
      <button type="button" class="btn" onclick={() => edit(list.length)}><Icon name="plus" size={15} /> Add table</button>
      <button type="button" class="btn" onclick={() => fileInput?.click()}>Import TSDuck XML</button>
      <input bind:this={fileInput} type="file" accept=".xml,application/xml,text/xml" class="hidden" onchange={importFile} aria-label="TSDuck XML file" />
    </div>
  {/if}

  {#if importNote}
    <div class="note" role="status">
      {#if importNote.error}
        <p class="err">{importNote.error}</p>
      {:else}
        <p>Imported {importNote.added} {importNote.added === 1 ? 'table' : 'tables'}. Check them and save.</p>
      {/if}
      {#if importNote.warnings.length > 0}
        <p class="warn">Left out:</p>
        <ul class="warns">
          {#each importNote.warnings as w (w)}<li>{w}</li>{/each}
        </ul>
      {/if}
    </div>
  {/if}

  {#if editing !== null}
    <section class="editor" aria-label="Edit custom table">
      <div class="ed-head">
        <strong>{editing < list.length ? `Edit ${tableLabel(list[editing], editing)}` : 'New custom table'}</strong>
        <span class="sp"></span>
        <button type="button" class="btn" onclick={() => (editing = null)}>Cancel</button>
        <button type="button" class="btn primary" disabled={!!parseEntry(text).error} onclick={apply}>
          {editing < list.length ? 'Apply' : 'Add'}
        </button>
      </div>
      <div class="cols">
        <div class="col">
          <span class="t-label">Table (JSON)</span>
          <JsonEditor bind:text label="Custom table JSON" height="420px" />
        </div>
        <div class="col">
          <span class="t-label">Preview {#if previewing}<span class="t-small">(updating)</span>{/if}</span>
          {#if problem}
            <p class="err">{problem}</p>
          {:else if preview}
            <dl class="facts">
              <div><dt>Table</dt><dd>{preview.table_name}{preview.extension !== undefined ? `, extension ${preview.extension}` : ''}</dd></div>
              <div><dt>PID</dt><dd class="mono">{pidText(preview.pid ?? undefined)}</dd></div>
              <div><dt>Repeated</dt><dd class="num">every {preview.interval_ms} ms, {rateText(preview.bitrate_bps)}</dd></div>
              <div><dt>Time</dt><dd>{preview.live_time ? 'The clock of the server, at every repetition' : 'As written'}</dd></div>
            </dl>
            <table class="tbl">
              <thead><tr><th>Section</th><th class="r">Bytes</th><th>CRC</th></tr></thead>
              <tbody>
                {#each preview.sections as sec, k (k)}
                  <tr>
                    <td class="num">{sec.section_number !== undefined ? `${sec.section_number} of ${(sec.last_section_number ?? 0) + 1}` : 'short section'}</td>
                    <td class="r num">{sec.size}</td>
                    <td class="mono">{sec.crc ?? '-'}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
            {#if isBinary && preview.decoded}
              <button type="button" class="btn small" onclick={toJson}>Convert to JSON</button>
            {/if}
            {#if decodedText}
              <details class="decoded">
                <summary>Decoded table</summary>
                <pre class="mono">{decodedText}</pre>
              </details>
            {/if}
            <details class="decoded">
              <summary>Sections in hexadecimal</summary>
              {#each preview.sections as sec, k (k)}<pre class="mono hex">{sec.hex}</pre>{/each}
            </details>
          {:else}
            <p class="t-small">The preview shows here.</p>
          {/if}
        </div>
      </div>
    </section>
  {/if}
</div>

<style>
  .ct {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .help {
    margin: 0;
    max-width: 70ch;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .rows {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    border-top: 1px solid var(--line);
  }
  .row {
    display: flex;
    align-items: flex-start;
    gap: var(--s-3);
    padding: var(--s-2) 0;
    border-bottom: 1px solid var(--line);
  }
  .row .main {
    flex: 1;
    min-width: 0;
  }
  .acts {
    display: flex;
    gap: var(--s-2);
    padding-top: 8px;
  }
  .bar {
    display: flex;
    gap: var(--s-2);
    flex-wrap: wrap;
  }
  .hidden {
    display: none;
  }
  .empty {
    margin: 0;
  }
  .note p {
    margin: 0 0 4px;
  }
  .warns {
    margin: 0;
    padding-left: 18px;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .editor {
    border-top: 1px solid var(--line);
    padding-top: var(--s-3);
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .ed-head {
    display: flex;
    align-items: center;
    gap: var(--s-2);
  }
  .sp {
    flex: 1;
  }
  .cols {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--s-4);
  }
  @media (max-width: 900px) {
    .cols {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .col {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--s-2) var(--s-3);
    margin: 0;
  }
  .facts dt {
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .facts dd {
    margin: 0;
  }
  .tbl {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--t-meta);
  }
  .tbl th,
  .tbl td {
    text-align: left;
    padding: 4px 8px 4px 0;
    border-bottom: 1px solid var(--line);
  }
  .tbl .r {
    text-align: right;
  }
  .decoded summary {
    cursor: pointer;
    font-size: var(--t-meta);
  }
  pre {
    margin: 6px 0 0;
    max-height: 320px;
    overflow: auto;
    font-size: 12px;
    white-space: pre-wrap;
    word-break: break-all;
  }
  .err {
    color: var(--alarm);
    margin: 0;
    font-size: var(--t-meta);
  }
  .warn {
    color: var(--warn);
  }
  .off :global(.t) {
    color: var(--ink-3);
  }
</style>
