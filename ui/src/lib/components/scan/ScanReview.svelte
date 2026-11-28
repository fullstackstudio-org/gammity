<script lang="ts">
  // Step 5 of the scan wizard: the streams exactly as they will be written (the preview of the API),
  // the clashes with the running config, and the one button that creates them. Nothing is written
  // before that button.
  import { outputsSummary, type Clash, type PreviewStream } from '../../scan';
  import Icon from '../Icon.svelte';

  let {
    preview,
    loading,
    clashes,
    notice,
    failure,
    needsApply,
    applyTune = $bindable(),
    tuneSummary,
    creating,
    canEdit,
    onback,
    oncreate,
    onreload,
  }: {
    preview: PreviewStream[] | null;
    loading: boolean;
    clashes: Clash[];
    /** Something the operator should know after a conflict (the config changed meanwhile). */
    notice: string | null;
    failure: string | null;
    /** The transponder is not the adapter's own: the adapter must be retuned. */
    needsApply: boolean;
    applyTune: boolean;
    tuneSummary: string;
    creating: boolean;
    canEdit: boolean;
    onback: () => void;
    oncreate: () => void;
    onreload: () => void;
  } = $props();

  const errors = $derived(clashes.filter((c) => c.level === 'error'));
  const notes = $derived(clashes.filter((c) => c.level === 'note'));
  const blocked = $derived(
    !canEdit || loading || creating || !preview || preview.length === 0 || errors.length > 0 || (needsApply && !applyTune),
  );
</script>

<section class="panel" aria-labelledby="review-h">
  <div class="panel-head" id="review-h">Review the streams</div>
  <div class="body">
    {#if notice}<div class="info" role="alert"><Icon name="warn" size={15} /> {notice}</div>{/if}

    {#if loading && !preview}
      <p class="t-small" aria-busy="true">Preparing the streams.</p>
    {:else if failure && !preview}
      <p class="err" role="alert">{failure}</p>
      <div><button type="button" class="btn small" onclick={onreload}>Try again</button></div>
    {:else if preview}
      <div class="scroll">
        <table class="tbl" data-table="scan-preview">
          <thead><tr><th>Stream</th><th>Name</th><th>Reads</th><th>Outputs</th></tr></thead>
          <tbody>
            {#each preview as s (s.id)}
              <tr>
                <td class="mono id">{s.id}</td>
                <td>{s.name ?? ''}</td>
                <td class="num">{s.inputs?.map((i) => `${i.adapter} program ${i.pnr}`).join(', ')}</td>
                <td>
                  {#each outputsSummary(s) as o (o)}<div class="mono">{o}</div>{:else}<span class="t-small">None</span>{/each}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>

      {#if notes.length > 0}
        <ul class="notes" data-notes>
          {#each notes as c (c.text)}<li><Icon name="warn" size={13} /> {c.text}</li>{/each}
        </ul>
      {/if}
      {#if errors.length > 0}
        <ul class="errors" role="alert" data-errors>
          {#each errors as c (c.text)}<li><Icon name="warn" size={13} /> {c.text}</li>{/each}
        </ul>
      {/if}

      {#if needsApply}
        <label class="apply">
          <input type="checkbox" bind:checked={applyTune} />
          <span>
            <strong>Apply this transponder to the adapter</strong>
            <span class="t-small">The adapter is retuned to {tuneSummary}. Other streams on it lose their transponder. Required for these services.</span>
          </span>
        </label>
      {/if}

      <p class="t-small">Creating changes the config file in one step. The streams start at once.</p>
    {/if}

    {#if failure && preview}<p class="err" role="alert">{failure}</p>{/if}

    <div class="foot">
      <button type="button" class="btn" onclick={onback} disabled={creating}>Back</button>
      <button type="button" class="btn primary" disabled={blocked} onclick={oncreate}>
        {creating ? 'Creating' : `Create ${preview?.length ?? 0} ${preview?.length === 1 ? 'stream' : 'streams'}`}
      </button>
    </div>
  </div>
</section>

<style>
  .body {
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .scroll {
    overflow-x: auto;
    border: 1px solid var(--line);
    border-radius: 8px;
  }
  .id {
    font-weight: 600;
  }
  .info {
    display: flex;
    gap: 8px;
    padding: 9px 12px;
    border: 1px solid color-mix(in srgb, var(--caution) 55%, var(--line));
    background: color-mix(in srgb, var(--caution) 10%, var(--surface));
    border-radius: 8px;
    font-size: 13.5px;
  }
  .notes,
  .errors {
    margin: 0;
    padding: 0;
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 13.5px;
  }
  .notes {
    color: var(--caution);
  }
  .errors,
  .err {
    color: var(--alarm);
    margin: 0;
  }
  .apply {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    padding: 10px 12px;
    border: 1px solid var(--line);
    border-radius: 8px;
    cursor: pointer;
  }
  .apply span {
    display: flex;
    flex-direction: column;
  }
  .apply input {
    margin-top: 3px;
  }
  p {
    margin: 0;
  }
  .foot {
    display: flex;
    justify-content: flex-end;
    gap: 10px;
  }
</style>
