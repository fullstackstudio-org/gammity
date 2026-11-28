<script lang="ts">
  // What an entity page says about its edits, above the tab content: why editing is not possible,
  // that the config changed under the form, a save conflict, a general error and the list of
  // problems that stop a save.
  import type { EditSession } from '../editsession.svelte';
  import { shortRevision } from '../format';
  import ConfirmButton from './ConfirmButton.svelte';
  import Icon from './Icon.svelte';
  import ReadOnlyNote from './ReadOnlyNote.svelte';

  let { s }: { s: EditSession } = $props();
</script>

{#if !s.editable}<ReadOnlyNote />{/if}

{#if s.changedElsewhere && !s.conflict && s.loaded}
  <div class="banner" role="status">
    <Icon name="warn" size={16} />
    <span><strong>The configuration changed.</strong> Reload to see the latest version.</span>
    {#if s.dirty}
      <ConfirmButton small label="Reload" confirmText="Discard your edits and reload?" onconfirm={() => void s.load(true)} />
    {:else}
      <button type="button" class="btn small" onclick={() => void s.load(true)}>Reload</button>
    {/if}
  </div>
{/if}

{#if s.conflict}
  <div class="panel conflict" role="alert">
    <h2>The configuration changed since you opened this page</h2>
    <p>
      Someone else saved a change{s.conflict.revision ? ` (revision ${shortRevision(s.conflict.revision)})` : ''}, or the file was edited on disk.
      Nothing was saved.
    </p>
    <div class="acts">
      <button type="button" class="btn primary" onclick={() => void s.reapply()}>Reload and re-apply</button>
      <ConfirmButton
        label="Overwrite anyway"
        confirmText="Replace the latest version with yours?"
        danger
        busy={s.saving}
        onconfirm={() => void s.save(true)}
      />
      <button type="button" class="btn" onclick={() => (s.conflict = null)}>Keep editing</button>
    </div>
    <p class="t-small">
      Reload and re-apply loads the latest version and keeps the settings you changed. Overwrite anyway saves your settings as they are.
    </p>
  </div>
{/if}

{#if s.general}
  <div class="panel alert" role="alert">{s.general}</div>
{/if}

{#if s.shown.length > 0 && s.attempted}
  <div class="panel problems" role="alert">
    <strong>{s.shown.length} {s.shown.length === 1 ? 'problem' : 'problems'} to fix</strong>
    <ul>
      {#each s.shown.slice(0, 8) as issue, i (i)}
        <li>
          <button type="button" class="link" onclick={() => s.goTab(s.kind.tabOf(issue.path, s.draft))}>
            <code class="mono">{issue.path || s.kind.noun}</code>
          </button>
          {issue.message}
        </li>
      {/each}
      {#if s.shown.length > 8}<li class="t-small">and {s.shown.length - 8} more.</li>{/if}
    </ul>
  </div>
{/if}

<style>
  .alert {
    padding: 14px 16px;
    color: var(--alarm);
  }
  .banner {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px;
    padding: 9px 14px;
    border: 1px solid color-mix(in srgb, var(--caution) 55%, var(--line));
    border-radius: 8px;
    background: color-mix(in srgb, var(--caution) 10%, var(--surface));
    font-size: 14px;
  }
  .conflict {
    padding: 14px 18px;
    border-color: color-mix(in srgb, var(--caution) 60%, var(--line));
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .conflict h2 {
    font-size: 16px;
    font-weight: 600;
  }
  .conflict p {
    margin: 0;
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .problems {
    padding: 12px 16px;
    border-color: color-mix(in srgb, var(--alarm) 55%, var(--line));
  }
  .problems ul {
    margin: 6px 0 0;
    padding-left: 18px;
    font-size: 13.5px;
  }
  .link {
    all: unset;
    cursor: pointer;
    color: var(--accent);
  }
  .link:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
</style>
