<script lang="ts">
  // Deleting one DVB adapter, from its card in the list or from its page. An adapter that streams
  // read from cannot go (the server answers 409 adapter_in_use): instead of a review, a dialog
  // names those streams with a link to each, so their DVB input can be changed first. Otherwise
  // the usual review of a delete: the stored adapter against nothing, sent with the revision it
  // was read at.
  import type { AdapterWrite } from '../api-types';
  import { usesOf } from '../adapters';
  import { api, ApiFailure, errorText } from '../api';
  import { streamHref } from '../router.svelte';
  import { live } from '../live.svelte';
  import { toasts } from '../toast.svelte';
  import DeleteReview from './DeleteReview.svelte';
  import Modal from './Modal.svelte';

  let { id, name, ondeleted }: { id: string; name: string; ondeleted?: () => void } = $props();

  let review = $state<DeleteReview | undefined>();
  let blocked = $state(false);
  /** The streams that read from the adapter, as the server or the live config names them. */
  let users = $state<{ id: string; name: string }[]>([]);

  const nameOf = (sid: string) => live.streamConfig[sid]?.name ?? live.rows[sid]?.name ?? sid;

  /** Opens the refusal when streams use the adapter, else the review of the delete. */
  export function start() {
    const uses = usesOf(id);
    if (uses.length > 0) {
      const ids = [...new Set(uses.map((u) => u.stream))];
      users = ids.map((sid) => ({ id: sid, name: nameOf(sid) }));
      blocked = true;
      return;
    }
    void review?.start();
  }

  async function remove(revision: string): Promise<boolean> {
    try {
      await api.change<AdapterWrite>('DELETE', `/adapters/${encodeURIComponent(id)}`, revision);
      toasts.show('ok', `Adapter ${name} deleted.`);
      return true;
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'adapter_in_use') {
        // A stream started to use it after the page was drawn: say which.
        const ids = e.details.map((d) => /^streams\[id=(.+)\]$/.exec(d.path)?.[1]).filter((x): x is string => !!x);
        users = ids.map((sid) => ({ id: sid, name: nameOf(sid) }));
        blocked = true;
        return false;
      }
      const text = e instanceof ApiFailure && e.code === 'revision_conflict' ? 'The configuration changed in the meantime. Try again.' : errorText(e);
      toasts.show('bad', `Adapter ${name} not deleted: ${text}`);
      return false;
    }
  }
</script>

{#snippet note()}
  <p>
    <strong>{name}</strong> is removed from the config and its tuner is closed. No stream reads from it. The config history keeps
    the previous version.
  </p>
{/snippet}

<DeleteReview bind:this={review} base="/adapters" {id} noun="adapter" {note} {remove} ondeleted={() => ondeleted?.()} />

<Modal title="Adapter {name} is in use" bind:open={blocked}>
  <div class="blocked">
    <p>
      {users.length === 1 ? 'A stream reads' : `${users.length} streams read`} from this adapter, so it cannot be deleted yet. Point
      {users.length === 1 ? 'its DVB input' : 'their DVB inputs'} at another adapter or remove
      {users.length === 1 ? 'that input' : 'those inputs'}, then delete the adapter.
    </p>
    <ul aria-label="Streams that read from {name}">
      {#each users as u (u.id)}
        <li>
          <span><strong>{u.name}</strong> <span class="t-small mono">{u.id}</span></span>
          <a class="btn small" href={streamHref(u.id, 'inputs')} onclick={() => (blocked = false)}>Open stream</a>
        </li>
      {/each}
    </ul>
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (blocked = false)}>Close</button>
  {/snippet}
</Modal>

<style>
  .blocked {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .blocked p {
    margin: 0;
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    padding: var(--s-2) 0;
    border-top: 1px solid var(--line);
  }
</style>
