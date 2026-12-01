<script lang="ts">
  // The review of deleting one entity (a stream or a multiplex): its stored JSON against nothing,
  // and the server's plan of what removing it does (`POST .../{id}/plan?action=delete`). The entity
  // is read when the review opens and the delete is sent with the revision of that read, so a
  // config that moved on meanwhile answers 409 instead of being written over; the person then
  // opens the review again.
  import type { Snippet } from 'svelte';
  import { api, errorText } from '../api';
  import { stableJson } from '../streamedit';
  import { toasts } from '../toast.svelte';
  import ReviewDialog from './ReviewDialog.svelte';

  let {
    base,
    id,
    noun,
    note,
    remove,
    ondeleted,
  }: {
    /** REST collection path: `/streams`. */
    base: string;
    id: string;
    /** `stream`, `multiplex`: used in the messages. */
    noun: string;
    /** Extra text above the diff (who is watching). */
    note?: Snippet;
    /** The delete itself, with the revision the review was opened at; true when it was stored. */
    remove: (revision: string) => Promise<boolean>;
    ondeleted: () => void;
  } = $props();

  let open = $state(false);
  let deleting = $state(false);
  let before = $state('');
  let revision = '';

  /** Reads the entity and opens the review. */
  export async function start() {
    try {
      const reply = await api.read<unknown>(`${base}/${encodeURIComponent(id)}`);
      before = stableJson(reply.data, 2);
      revision = reply.revision;
      open = true;
    } catch (e) {
      toasts.show('bad', `Could not open the review: ${errorText(e)}`);
    }
  }

  async function confirm() {
    deleting = true;
    const done = await remove(revision);
    deleting = false;
    open = false;
    if (done) ondeleted();
  }
</script>

<ReviewDialog
  bind:open
  title="Delete {noun} {id}"
  {before}
  after=""
  planPath="{base}/{encodeURIComponent(id)}/plan?action=delete"
  verb="Delete {noun}"
  saving={deleting}
  {note}
  onconfirm={() => void confirm()}
/>
