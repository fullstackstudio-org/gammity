<script lang="ts">
  // The private options of an encoder as name and value rows (`-tune zerolatency`), checked while
  // typing with the rules of the server: the allowed pattern is in the help text, a refused
  // option names why. gammity passes each as its own argument for this stream.
  import { getContext } from 'svelte';
  import { FORM, type FormContext } from '../../form/context.svelte';
  import { ENCODER_KEY_HELP, ENCODER_VALUE_HELP, encoderOptionProblems, type Family } from '../../transcode/args';

  let {
    value = $bindable(),
    path,
    families = [],
    disabled = false,
  }: {
    value: Record<string, string> | undefined;
    /** Config path of the map, for the problems the server reports. */
    path: string;
    /** The encoder families the stream can end up with (empty: not checked). */
    families?: Family[];
    disabled?: boolean;
  } = $props();

  const ctx = getContext<FormContext>(FORM);
  const uid = $props.id();

  type Row = { key: string; val: string };
  const read = (v: Record<string, string> | undefined): Row[] => Object.entries(v ?? {}).map(([key, val]) => ({ key, val }));
  const write = (rows: Row[]): Record<string, string> | undefined => {
    const filled = rows.filter((r) => r.key !== '');
    return filled.length > 0 ? Object.fromEntries(filled.map((r) => [r.key, r.val])) : undefined;
  };

  let rows = $state<Row[]>(read(value));
  // What this editor last wrote. A value that differs from it came from outside (discard,
  // reload): start from it again.
  let written = JSON.stringify(value ?? {});
  $effect(() => {
    const now = JSON.stringify(value ?? {});
    if (now !== written) {
      written = now;
      rows = read(value);
    }
  });

  const commit = () => {
    const next = write(rows);
    written = JSON.stringify(next ?? {});
    value = next;
  };
  function add() {
    rows.push({ key: '', val: '' });
  }
  function remove(i: number) {
    rows.splice(i, 1);
    commit();
  }

  /** What is wrong with row `i`: the rules, a name used twice, then what the server says. */
  function problems(i: number): string[] {
    const r = rows[i];
    if (r.key === '' && r.val === '') return [];
    const out = r.key === '' ? ['Give the option a name.'] : encoderOptionProblems(r.key, r.val, families);
    if (r.key !== '' && rows.findIndex((x) => x.key === r.key) !== i) out.push(`"${r.key}" is set twice: the last one counts.`);
    if (r.key !== '') out.push(...ctx.at(`${path}.${r.key}`).filter((m) => !out.includes(m)));
    return out;
  }
</script>

<div class="eo">
  <div class="head">
    <span class="t" id="{uid}-t">Extra encoder options</span>
    {#if !disabled}<button type="button" class="btn small" onclick={add}>Add an option</button>{/if}
  </div>
  <p class="hint">
    Settings of the encoder itself, such as <span class="mono">tune</span> with <span class="mono">zerolatency</span>. {ENCODER_KEY_HELP}
    {ENCODER_VALUE_HELP}
  </p>
  {#each rows as r, i (i)}
    {@const bad = problems(i)}
    <div class="row" role="group" aria-label="Encoder option {i + 1}">
      <input class="field mono" aria-label="Option name" placeholder="tune" {disabled} aria-invalid={bad.length > 0 ? true : undefined} value={r.key} oninput={(e) => { r.key = e.currentTarget.value; commit(); }} />
      <input class="field mono" aria-label="Option value" placeholder="zerolatency" {disabled} aria-invalid={bad.length > 0 ? true : undefined} value={r.val} oninput={(e) => { r.val = e.currentTarget.value; commit(); }} />
      {#if !disabled}<button type="button" class="btn small" aria-label="Remove option {r.key || i + 1}" onclick={() => remove(i)}>Remove</button>{/if}
      {#if bad.length > 0}<p class="err">{bad.join(' ')}</p>{/if}
    </div>
  {:else}
    <p class="none">None. gammity sets everything the encoder needs.</p>
  {/each}
</div>

<style>
  .eo {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
  }
  .t {
    font-size: 13px;
    font-weight: 600;
  }
  .hint,
  .none {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto;
    gap: var(--s-2);
    align-items: center;
  }
  .err {
    grid-column: 1 / -1;
    margin: 0;
    font-size: var(--t-meta);
    color: var(--alarm);
    font-weight: 500;
  }
  input[aria-invalid='true'] {
    border-color: var(--alarm);
  }
</style>
