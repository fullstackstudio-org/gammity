<script lang="ts">
  // The key providers of `drm.providers[]`, live: one line per provider with its type, state, the
  // last answer and the counters; a row opens to the last error and the figures, and "Test" asks
  // the provider once for a key (POST /drm/providers/{id}/test) and shows whether a usable key
  // and which systems came back. It sits above the form of the providers in Settings > DRM, so
  // the state is next to the thing that fixes it. The overview is for administrators.
  import { onDestroy, onMount } from 'svelte';
  import type { DrmProviderInfo, DrmProviderTestResult, DrmProviders, DrmSystem } from '../api-types';
  import { api, ApiFailure, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { ago, providerState, providersOf, SYSTEM_LABEL, typeWord } from '../drm';
  import { int } from '../format';
  import { live } from '../live.svelte';
  import EmptyState from './EmptyState.svelte';
  import Icon from './Icon.svelte';
  import StatusMark from './StatusMark.svelte';
  import TestResult, { type TestOutcome } from './TestResult.svelte';

  /** Providers as the server shows them; null until the first answer. */
  let info = $state.raw<DrmProviderInfo[] | null>(null);
  let failure = $state<string | null>(null);
  let now = $state(Date.now());
  let open = $state<string | null>(null);
  let testing = $state<string | null>(null);
  let outcomes = $state.raw<Record<string, TestOutcome>>({});
  /** FairPlay is not asked unless the person ticks it (it needs cbcs and a FairPlay-enabled account). */
  let fairplay = $state<Record<string, boolean>>({});

  // What the config says about the providers (preset and so on), for the words of the type.
  const configured = $derived(providersOf(live.configRaw));
  const lite = (id: string) => configured.find((p) => p.id === id);

  async function load() {
    try {
      const reply = await api.read<DrmProviders>('/drm/providers');
      info = reply.data.providers;
      failure = null;
    } catch (e) {
      // Only administrators may read the providers; others see a note instead of a list.
      failure = e instanceof ApiFailure && e.status === 403 ? 'Only administrators can see the state of the key providers.' : errorText(e);
      if (info === null) info = [];
    }
    now = Date.now();
  }

  let timer: ReturnType<typeof setInterval> | undefined;
  onMount(() => {
    void load();
    timer = setInterval(() => void load(), 5000);
  });
  onDestroy(() => clearInterval(timer));
  // A saved change of the providers reaches the registry at once: look again.
  let seen = live.configChange.seq;
  $effect(() => {
    const seq = live.configChange.seq;
    if (seq !== seen) {
      seen = seq;
      void load();
    }
  });

  async function test(p: DrmProviderInfo) {
    testing = p.id;
    const systems: DrmSystem[] | undefined = fairplay[p.id] ? ['widevine', 'playready', 'fairplay'] : undefined;
    try {
      const r = await api.post<DrmProviderTestResult>(`/drm/providers/${encodeURIComponent(p.id)}/test`, systems ? { systems } : undefined);
      outcomes = {
        ...outcomes,
        [p.id]: {
          ok: r.ok,
          title: `${p.id}: ${r.ok ? 'test passed' : 'test failed'}. ${r.message}`,
          numbers: [
            { label: 'Systems back', value: r.systems.length > 0 ? r.systems.map((s) => SYSTEM_LABEL[s as DrmSystem] ?? s).join(', ') : 'none' },
            ...(r.key_id ? [{ label: 'Key id', value: r.key_id }] : []),
            { label: 'Took', value: `${r.duration_ms} ms` },
          ],
          raw: JSON.stringify({ ...r }, null, 2),
        },
      };
    } catch (e) {
      outcomes = { ...outcomes, [p.id]: { ok: false, title: `${p.id}: test failed. ${errorText(e)}` } };
    } finally {
      testing = null;
      void load();
    }
  }

  /** Scrolls to the list of the form below and opens a new entry. */
  function addProvider() {
    const group = document.querySelector('section[aria-label="Key providers"]');
    group?.scrollIntoView({ behavior: 'smooth', block: 'start' });
    const add = [...(group?.querySelectorAll('button') ?? [])].find((b) => /^add/i.test(b.textContent?.trim() ?? ''));
    add?.click();
  }

  function advice(p: DrmProviderInfo): string | null {
    if (p.state === 'invalid') return 'This provider cannot be set up, so every output that uses it is held back. Fix the setting named below.';
    if (p.state === 'error') return 'The key server did not give a key. Outputs go on with the previous key until the stale limit, then they stop publishing.';
    return null;
  }

  const providers = $derived(info ?? []);
</script>

<div class="pg" class:stale={live.stale} data-block="drm">
  {#if info === null}
    <div class="muted">Loading the key providers.</div>
  {:else if failure && providers.length === 0}
    <p class="muted" role="status">{failure}</p>
  {:else if providers.length === 0}
    <EmptyState title="No key providers yet." text="A key provider gives the content keys for encrypted HLS (fMP4) and DASH outputs: fixed keys, or a DRM service such as BuyDRM. Add one below, then pick it in the DRM block of an output.">
      <button type="button" class="btn primary" onclick={addProvider}>Add key provider</button>
    </EmptyState>
  {:else}
    <h3>Live state</h3>
    <div class="scroll">
      <table class="tbl narrow" aria-label="Key providers, live">
        <thead>
          <tr>
            <th>Provider</th>
            <th>Type</th>
            <th>State</th>
            <th>Last answer</th>
            <th class="r">Outputs</th>
            <th><span class="sr-only">Actions</span></th>
          </tr>
        </thead>
        <tbody>
          {#each providers as p (p.id)}
            {@const st = providerState(p.state)}
            {@const cfg = lite(p.id)}
            <tr class="line" data-provider={p.id}>
              <td><span class="name mono">{p.id}</span></td>
              <td>{cfg ? typeWord(cfg) : p.type}</td>
              <td data-state={p.state}><StatusMark status={st.mark} word={false} /> {st.word}</td>
              <td class="num">{p.type === 'static' || p.type === 'playready' ? 'No network' : ago(p.last_success_ms, now)}</td>
              <td class="r num">{int(p.sources)}</td>
              <td class="act">
                {#if auth.canAdmin}
                  {#if p.type === 'cpix'}
                    <label class="fp t-small" title="Also ask for FairPlay signalling data (the account needs FairPlay, and the output cbcs)">
                      <input type="checkbox" bind:checked={fairplay[p.id]} /> FairPlay
                    </label>
                  {/if}
                  <button type="button" class="btn small" disabled={testing === p.id || p.state === 'invalid'} onclick={() => test(p)}>
                    <Icon name="restart" size={14} /> {testing === p.id ? 'Testing' : 'Test'}
                  </button>
                {/if}
                <button type="button" class="btn small ghost" aria-expanded={open === p.id} aria-controls="drm-{p.id}" onclick={() => (open = open === p.id ? null : p.id)}>
                  Details
                  <span class="chev" class:up={open === p.id}><Icon name="chevron-down" size={14} /></span>
                </button>
              </td>
            </tr>
            {#if advice(p) || p.error}
              <tr class="note">
                <td colspan="6">
                  {#if advice(p)}<span class="bad">{advice(p)}</span>{/if}
                  {#if p.error}<span class="t-small">Last error{p.error_ms ? ` (${ago(p.error_ms, now)})` : ''}: {p.error}</span>{/if}
                </td>
              </tr>
            {/if}
            {#if outcomes[p.id] || testing === p.id}
              <tr class="note result">
                <td colspan="6">
                  {#if testing === p.id}<TestResult running />{:else}<TestResult result={outcomes[p.id]} />{/if}
                </td>
              </tr>
            {/if}
            {#if open === p.id}
              <tr class="detail" id="drm-{p.id}">
                <td colspan="6">
                  <dl class="facts">
                    <div><dt>Requests</dt><dd class="num">{int(p.requests)}</dd></div>
                    <div><dt>Failed requests</dt><dd class="num" class:warn={p.failures > 0}>{int(p.failures)}</dd></div>
                    <div><dt>Keys received</dt><dd class="num">{int(p.keys)}</dd></div>
                    <div>
                      <dt>Stale uses</dt>
                      <dd class="num" class:warn={p.stale_uses > 0}>{int(p.stale_uses)} <span class="t-small">key periods that went on with the previous key</span></dd>
                    </div>
                    <div><dt>Content ids being fetched</dt><dd class="num">{int(p.sources)}</dd></div>
                  </dl>
                </td>
              </tr>
            {/if}
          {/each}
        </tbody>
      </table>
    </div>
    {#if failure}<p class="t-small bad" role="status">{failure}</p>{/if}
  {/if}
</div>

<style>
  h3 {
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .scroll {
    overflow-x: auto;
  }
  .name {
    font-weight: 500;
  }
  .act {
    text-align: right;
    white-space: nowrap;
  }
  .act .btn + .btn {
    margin-left: var(--s-1);
  }
  .fp {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    margin-right: var(--s-2);
    color: var(--ink-2);
  }
  .chev {
    display: inline-grid;
    transition: transform 160ms var(--ease-out);
  }
  .chev.up {
    transform: rotate(180deg);
  }
  .note td {
    padding-top: 0;
    border-bottom: 1px solid var(--line);
    font-size: var(--t-meta);
    overflow-wrap: anywhere;
  }
  .note td span + span {
    margin-left: var(--s-2);
  }
  .line:has(+ .note) td {
    border-bottom: 0;
  }
  .detail td {
    background: var(--sunk);
    padding: var(--s-4);
  }
  .tbl tbody .detail:hover td {
    background: var(--sunk);
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: 10px 20px;
    margin: 0;
  }
  .facts dt {
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  @media (max-width: 640px) {
    th:nth-child(2),
    td:nth-child(2):not([colspan]),
    th:nth-child(4),
    td:nth-child(4):not([colspan]),
    th:nth-child(5),
    td:nth-child(5) {
      display: none;
    }
    .act {
      white-space: normal;
    }
  }
  .warn {
    color: var(--warn);
  }
  .bad {
    color: var(--alarm);
  }
  .muted {
    color: var(--ink-2);
  }
</style>
