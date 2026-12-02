<script lang="ts">
  // Burned-in texts of a running transcoder, changed live: `PUT /transcoders/{id}/burn/{name}`
  // shows the new text within a tenth of a second without restarting the worker. This is the one
  // write of the page that does not go through the review dialog, because it writes nothing to the
  // config: the text lasts until the configured text changes or the transcoder restarts.
  import { api, ApiFailure, errorText } from '../../api';
  import { auth } from '../../auth.svelte';
  import { toasts } from '../../toast.svelte';

  let {
    id,
    running,
    base: basePath,
  }: {
    id: string;
    running: boolean;
    /** The API path of the transcoder: `/transcoders/{id}` (default) or `/streams/{id}/transcode`. */
    base?: string;
  } = $props();

  const base = $derived(basePath ?? `/transcoders/${encodeURIComponent(id)}`);

  interface Row {
    name: string;
    text: string;
    changed: boolean;
  }

  let rows = $state<Row[]>([]);
  let drafts = $state<Record<string, string>>({});
  let loaded = $state(false);
  let error = $state<string | null>(null);
  let busy = $state<string | null>(null);

  async function load() {
    try {
      const next = await api.get<Row[]>(`${base}/burn`);
      rows = next;
      for (const r of next) if (!(r.name in drafts)) drafts[r.name] = r.text;
      error = null;
    } catch (e) {
      error = e instanceof ApiFailure && e.status === 404 ? null : errorText(e);
      rows = [];
    } finally {
      loaded = true;
    }
  }

  $effect(() => {
    void id;
    void running;
    void load();
  });

  async function apply(r: Row) {
    busy = r.name;
    try {
      await api.put(`${base}/burn/${encodeURIComponent(r.name)}`, { text: drafts[r.name] ?? '' });
      toasts.show('ok', `Text ${r.name} changed on air.`);
      await load();
    } catch (e) {
      toasts.show('bad', `Text ${r.name} not changed: ${errorText(e)}`);
    } finally {
      busy = null;
    }
  }
</script>

<section class="panel" aria-label="Burned-in texts">
  <div class="panel-head">Burned-in text, live</div>
  <div class="body">
    {#if !loaded}
      <p class="t-small">Loading.</p>
    {:else if error}
      <p class="t-small err">{error}</p>
    {:else if rows.length === 0}
      <p class="t-small">
        There is no text burn-in with a name. Add a burn-in of type text with a name under Overlays; its text can then be changed here while it runs.
      </p>
    {:else}
      <p class="t-small">The new text shows within a tenth of a second, without a restart. It is not written to the config: it lasts until the configured text changes or the transcoder restarts.</p>
      {#each rows as r (r.name)}
        <form
          class="row"
          onsubmit={(e) => {
            e.preventDefault();
            void apply(r);
          }}
        >
          <label for="burn-{r.name}">
            <span class="mono">{r.name}</span>
            {#if r.changed}<span class="tag">changed live</span>{/if}
          </label>
          <input id="burn-{r.name}" class="field" type="text" maxlength="200" bind:value={drafts[r.name]} disabled={!auth.canOperate || !running} autocomplete="off" />
          <button type="submit" class="btn primary" disabled={!auth.canOperate || !running || busy === r.name || drafts[r.name] === r.text}>
            {busy === r.name ? 'Applying' : 'Apply now'}
          </button>
        </form>
      {/each}
      {#if !running}<p class="t-small">The transcoder is not running, so the text cannot be changed now.</p>{/if}
    {/if}
  </div>
</section>

<style>
  .body {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 14px 16px 16px;
  }
  .body p {
    margin: 0;
  }
  .row {
    display: grid;
    grid-template-columns: 160px minmax(0, 1fr) auto;
    gap: 10px;
    align-items: center;
  }
  .row label {
    display: flex;
    flex-direction: column;
    gap: 3px;
    font-size: 13px;
    color: var(--muted);
  }
  .err {
    color: var(--alarm);
  }
  @media (max-width: 700px) {
    .row {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
