<script lang="ts">
  // The join codes of this server (`GET /pairing/codes`) for one kind: waiting, used, expired and
  // revoked, with Revoke for a waiting one. The code itself is never listed (it was shown once).
  import { onMount } from 'svelte';
  import { api, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { dateTime } from '../format';
  import { CODE_STATE_TEXT, countdown, shownState, type CodeKind, type CodeRow } from '../pairing';
  import { toasts } from '../toast.svelte';
  import '../stack-table.css';
  import ConfirmButton from './ConfirmButton.svelte';

  let { kind, refresh = 0, heading = 'Join codes' }: { kind: CodeKind; /** Change it to load the list again. */ refresh?: number; heading?: string } = $props();

  let rows = $state.raw<CodeRow[] | null>(null);
  let failure = $state<string | null>(null);
  let now = $state(Date.now());
  let busy = $state<string | null>(null);
  const uid = $props.id();

  async function load() {
    try {
      const all = await api.get<CodeRow[]>('/pairing/codes');
      rows = all.filter((r) => r.kind === kind).sort((a, b) => b.created_ms - a.created_ms);
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  onMount(() => {
    const poll = window.setInterval(() => void load(), 5000);
    const tick = window.setInterval(() => (now = Date.now()), 1000);
    return () => {
      window.clearInterval(poll);
      window.clearInterval(tick);
    };
  });

  // Loads on entry and each time `refresh` changes.
  $effect(() => {
    void refresh;
    void load();
  });

  async function revoke(row: CodeRow) {
    busy = row.id;
    try {
      await api.delete(`/pairing/codes/${encodeURIComponent(row.id)}`);
      toasts.show('ok', 'Join code revoked.');
      await load();
    } catch (e) {
      toasts.show('bad', errorText(e));
    } finally {
      busy = null;
    }
  }
</script>

{#if auth.canAdmin && ((rows !== null && rows.length > 0) || failure)}
  <section class="jc" aria-labelledby="{uid}-h">
    <h4 id="{uid}-h">{heading}</h4>
    {#if failure}<p class="bad" role="alert">Could not load the join codes: {failure}</p>{/if}
    {#if rows && rows.length > 0}
      <div class="scroll">
        <table class="tbl stack" aria-label={heading}>
          <thead><tr><th>For</th><th>State</th><th>Made</th><th>Valid until</th><th>By</th><th class="r"><span class="sr-only">Actions</span></th></tr></thead>
          <tbody>
            {#each rows as r (r.id)}
              {@const st = shownState(r, now)}
              <tr data-code={r.id} data-state={st}>
                <td class="first">
                  <strong class="mono">{r.target || r.id}</strong>
                  {#if r.insecure}<span class="tag" title="Made without a certificate pin">insecure</span>{/if}
                </td>
                <td data-label="State">{CODE_STATE_TEXT[st]}{#if st === 'pending'}{' '}<span class="t-small">({countdown(r.expires_ms, now)} left)</span>{/if}{#if r.note}{' '}<span class="t-small">{r.note}</span>{/if}</td>
                <td data-label="Made" class="num">{dateTime(r.created_ms)}</td>
                <td data-label="Valid until" class="num">{dateTime(r.expires_ms)}</td>
                <td data-label="By">{r.created_by}</td>
                <td class="r">
                  {#if st === 'pending'}
                    <ConfirmButton small label="Revoke" confirmText="Revoke this code?" busy={busy === r.id} onconfirm={() => void revoke(r)} />
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </section>
{/if}

<style>
  .jc {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  h4 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .scroll {
    overflow-x: auto;
  }
  .bad {
    margin: 0;
    color: var(--alarm);
    font-size: var(--t-meta);
  }
</style>
