<script lang="ts">
  // One line under the stream header while an old id of the stream still reaches it on the link
  // (after a rename): "Also reachable as ch1 until 14:05 · b followed, c pending". Nothing is
  // shown when the stream has no such alias, or when the server cannot tell.
  import { api } from '../api';
  import { clockShort } from '../format';
  import { aliasProgress, type LinkAlias, type LinkRenames } from '../linkrenames';

  let { stream }: { stream: string } = $props();
  let aliases = $state.raw<LinkAlias[]>([]);

  async function load() {
    try {
      const r = await api.get<LinkRenames>('/link/renames');
      aliases = (r?.aliases ?? []).filter((a) => a.to === stream);
    } catch {
      aliases = [];
    }
  }

  $effect(() => {
    void stream;
    void load();
    const timer = setInterval(() => void load(), 30_000);
    return () => clearInterval(timer);
  });
</script>

{#each aliases as a (a.from)}
  {@const p = aliasProgress(a)}
  <div class="alias t-meta" data-stream-alias={a.from}>
    Also reachable on the link as <span class="mono">{a.from}</span> until {clockShort(a.until_ms)}
    {#if p.followed.length > 0}<span> · {p.followed.join(', ')} followed</span>{/if}
    {#if p.pending.length > 0}<span class="pending"> · {p.pending.join(', ')} not yet</span>{/if}
  </div>
{/each}

<style>
  .alias {
    margin-top: var(--s-2);
  }
  .pending {
    color: var(--wait);
  }
</style>
