<script lang="ts">
  // The dialogs of a ConfigEdit: the review of a proposed change with its impact plan, and the two small
  // dialogs of saving without review (the confirmation of a wide impact, the diff of what was saved).
  import type { ConfigEdit } from '../configedit.svelte';
  import QuickSaveDialogs from './QuickSaveDialogs.svelte';
  import ReviewDialog from './ReviewDialog.svelte';

  let { edit }: { edit: ConfigEdit } = $props();
</script>

{#snippet note()}
  {#if edit.pending?.proposal.note}<p class="t-meta">{edit.pending.proposal.note}</p>{/if}
  <p class="t-small">Keys and tokens are never shown here: a new one appears as "(new ...)".</p>
{/snippet}

<QuickSaveDialogs bind:confirm={edit.confirming} saving={edit.saving} onsave={() => void edit.save()} ondetails={() => edit.details()} last={edit.last} bind:showLast={edit.showLast} />
<ReviewDialog
  bind:open={edit.open}
  title={edit.pending?.proposal.title ?? 'Review the change'}
  before={edit.pending?.before ?? ''}
  after={edit.pending?.after ?? ''}
  verb={edit.pending?.proposal.verb ?? 'Save'}
  planPath="/config/plan"
  planBody={edit.planBody}
  saving={edit.saving}
  {note}
  onconfirm={() => void edit.save()}
/>
