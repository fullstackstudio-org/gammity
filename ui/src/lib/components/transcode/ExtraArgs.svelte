<script lang="ts">
  // Free ffmpeg arguments for one output stream, as rows of an option and its value (`-bf` `0`).
  // They are separate arguments, never a shell string, and they come after everything gammity
  // sets, so they can override it. Only the options of the server's allow-list are accepted,
  // each with exactly the value it takes; the editor checks them while typing with the same
  // table (extra-args.json).
  import { getContext, untrack } from 'svelte';
  import { FORM, type FormContext } from '../../form/context.svelte';
  import { EXTRA_ARGS_MAX, allowedNames, fromRows, rowProblems, toRows, type ArgRow, type Family, type Track } from '../../transcode/args';

  let {
    value = $bindable(),
    path,
    track = 'video',
    families = [],
    disabled = false,
  }: {
    value: string[] | undefined;
    /** Config path of the list, for the problems the server reports. */
    path: string;
    /** The track type of the stream. */
    track?: Track;
    /** The encoder families the stream can end up with (empty: not checked). */
    families?: Family[];
    disabled?: boolean;
  } = $props();

  const ctx = getContext<FormContext>(FORM);
  const uid = $props.id();

  // The track of a stream never changes; the effect below follows the value.
  let rows = $state<ArgRow[]>(untrack(() => toRows(value ?? [], track)));
  // What this editor last wrote. A list that differs from it came from outside (discard,
  // reload): start from it again.
  let written = JSON.stringify(value ?? []);
  $effect(() => {
    const now = JSON.stringify(value ?? []);
    if (now !== written) {
      written = now;
      rows = toRows(value ?? [], track);
    }
  });

  const commit = () => {
    const list = fromRows(rows);
    written = JSON.stringify(list);
    value = list.length > 0 ? list : undefined;
  };
  function add() {
    rows.push({ name: '', value: '' });
  }
  function remove(i: number) {
    rows.splice(i, 1);
    commit();
  }
  /** An option typed without its dash gets one when the field is left. */
  function dash(i: number) {
    const r = rows[i];
    if (r.name !== '' && !r.name.startsWith('-')) r.name = `-${r.name}`;
    commit();
  }

  const found = $derived(rowProblems(rows, track, families));
  const names = $derived(allowedNames(track, families));
  const at = (i: number, field: 'name' | 'value') => found.filter((p) => p.row === i && p.field === field).map((p) => p.message);
  const listProblems = $derived(found.filter((p) => p.row < 0).map((p) => p.message));
  /** What the server said that the editor did not find (it checks the same rules, so this is rare). */
  const serverProblems = $derived(
    ctx
      .at(path)
      .concat(Array.from({ length: fromRows(rows).length }, (_, n) => ctx.at(`${path}[${n}]`)).flat())
      .filter((m) => !found.some((p) => p.message === m)),
  );
</script>

<div class="xa">
  <div class="head">
    <span class="t" id="{uid}-t">Custom ffmpeg arguments</span>
    {#if !disabled}<button type="button" class="btn small" disabled={fromRows(rows).length >= EXTRA_ARGS_MAX} onclick={add}>Add an argument</button>{/if}
  </div>
  <p class="warn" role="note">
    Wrong arguments can stop the transcoder. They apply to this stream only, after gammity's own settings, so they can override them. Only known tuning options are accepted; options that move keyframes or
    timestamps are refused, because gammity keeps every rendition on the same keyframe grid.
  </p>
  <details class="allowed">
    <summary>Allowed options</summary>
    <p class="mono">{names.join(' ')}</p>
  </details>
  {#each rows as r, i (i)}
    {@const n = at(i, 'name')}
    {@const v = at(i, 'value')}
    <div class="row" role="group" aria-label="Argument {i + 1}">
      <input class="field mono" aria-label="Option" placeholder="-bf" {disabled} aria-invalid={n.length > 0 ? true : undefined} value={r.name} oninput={(e) => { r.name = e.currentTarget.value; commit(); }} onchange={() => dash(i)} />
      <input class="field mono" aria-label="Value" placeholder="0" {disabled} aria-invalid={v.length > 0 ? true : undefined} value={r.value} oninput={(e) => { r.value = e.currentTarget.value; commit(); }} />
      {#if !disabled}<button type="button" class="btn small" aria-label="Remove argument {r.name || i + 1}" onclick={() => remove(i)}>Remove</button>{/if}
      {#if n.length + v.length > 0}<p class="err">{[...n, ...v].join(' ')}</p>{/if}
    </div>
  {:else}
    <p class="none">None.</p>
  {/each}
  {#each [...listProblems, ...serverProblems] as m (m)}<p class="err">{m}</p>{/each}
</div>

<style>
  .xa {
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
  .warn,
  .none {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .warn {
    color: var(--warn);
  }
  .allowed {
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .allowed p {
    margin: var(--s-1) 0 0;
    line-height: 1.6;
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
