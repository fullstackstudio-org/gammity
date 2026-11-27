<script lang="ts">
  // Active client sessions (HTTP-TS viewers), refreshed every two seconds.
  import type { SessionInfo } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { bytes, duration, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { streamHref } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';

  let sessions = $state<SessionInfo[] | null>(null);
  let failure = $state<string | null>(null);
  let search = $state('');

  $effect(() => {
    let alive = true;
    let timer: number | undefined;
    async function poll() {
      try {
        const next = await api.get<SessionInfo[]>('/sessions');
        if (!alive) return;
        sessions = next;
        failure = null;
      } catch (e) {
        if (alive) failure = errorText(e);
      }
      if (alive) timer = window.setTimeout(poll, 2000);
    }
    void poll();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  });

  const names = $derived(
    Object.fromEntries(live.streams.map((s) => [s.id, s.name])) as Record<string, string>,
  );
  const visible = $derived(
    (sessions ?? []).filter((s) => {
      const q = search.trim().toLowerCase();
      if (!q) return true;
      return [s.stream, names[s.stream] ?? '', s.output, s.remote ?? '', s.user_agent ?? '']
        .join(' ')
        .toLowerCase()
        .includes(q);
    }),
  );
  const totalBytes = $derived(visible.reduce((sum, s) => sum + s.bytes_sent, 0));

  async function close(s: SessionInfo) {
    try {
      await api.delete(`/sessions/${s.id}`);
      toasts.show('ok', `Sessie ${s.id} gesloten.`);
      sessions = (sessions ?? []).filter((x) => x.id !== s.id);
    } catch (e) {
      toasts.show('bad', `Sessie sluiten mislukt: ${errorText(e)}`);
    }
  }
</script>

<section class="flex flex-col gap-4">
  <div class="flex flex-wrap items-end justify-between gap-3">
    <h1 class="text-lg font-semibold tracking-tight">Sessies</h1>
    <div class="flex items-center gap-4 text-[13px] text-muted">
      <span>Actief <strong class="num text-fg">{int(visible.length)}</strong></span>
      <span>Verzonden <strong class="num text-fg">{bytes(totalBytes)}</strong></span>
      <label>
        <span class="sr-only">Zoeken</span>
        <input
          type="search"
          bind:value={search}
          placeholder="Zoek op stream, client…"
          class="w-60 max-w-full rounded-md border border-border bg-surface px-3 py-1.5 text-[13px] placeholder:text-muted"
        />
      </label>
    </div>
  </div>

  {#if failure}
    <div class="rounded-md border border-warn/40 bg-warn/10 px-3 py-2 text-sm text-warn">
      Sessies konden niet worden opgehaald: {failure}
    </div>
  {/if}

  <div class="card overflow-x-auto" class:opacity-60={live.stale}>
    <table class="tbl">
      <thead>
        <tr>
          <th>Stream</th><th>Uitgang</th><th>Client</th><th>Programma</th>
          <th class="r">Duur</th><th class="r">Verzonden</th><th class="r">Gemist</th><th class="r">Actie</th>
        </tr>
      </thead>
      <tbody>
        {#each visible as s (s.id)}
          <tr>
            <td>
              <a href={streamHref(s.stream)} class="font-medium hover:underline">{names[s.stream] ?? s.stream}</a>
              <div class="font-mono text-xs text-muted">{s.stream}</div>
            </td>
            <td class="font-mono text-xs">{s.output}</td>
            <td class="font-mono text-xs">{s.remote ?? '–'}</td>
            <td class="max-w-[22rem] truncate text-xs text-muted" title={s.user_agent ?? ''}>{s.user_agent ?? '–'}</td>
            <td class="r num">{duration(s.age_s)}</td>
            <td class="r num">{bytes(s.bytes_sent)}</td>
            <td class="r num" class:text-bad={s.dropped_chunks > 0}>{int(s.dropped_chunks)}</td>
            <td class="r"><ConfirmButton label="Sluiten" confirmText="Sessie sluiten?" danger onconfirm={() => close(s)} /></td>
          </tr>
        {:else}
          <tr>
            <td colspan="8" class="px-4 py-10 text-center text-muted">
              {sessions === null ? 'Sessies laden…' : 'Er zijn geen actieve sessies.'}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</section>
