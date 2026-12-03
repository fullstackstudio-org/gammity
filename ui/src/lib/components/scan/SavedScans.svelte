<script lang="ts">
  // The finished scan results the server kept: date, adapter, system, what range was scanned and
  // how much was found. Open one to browse and search it again (and make streams from it), or
  // export it as CSV. The server saves every scan that ends with services, up to 50 of them.
  import { onMount } from 'svelte';
  import type { SavedScanMeta } from '../../api-types';
  import { errorText } from '../../api';
  import { auth } from '../../auth.svelte';
  import { downloadText } from '../../download';
  import { dateTime, int } from '../../format';
  import { live } from '../../live.svelte';
  import { adapterHref, adapterScanHref } from '../../router.svelte';
  import { getSaved, listSaved, removeSaved } from '../../savedscans';
  import { allHits, csvName, rangeLabel, scanCsv, systemName, transponderRows, type StreamFact } from '../../scanresult';
  import { toasts } from '../../toast.svelte';
  import ConfirmButton from '../ConfirmButton.svelte';
  import EmptyState from '../EmptyState.svelte';
  import Icon from '../Icon.svelte';

  let {
    adapter = null,
    compact = false,
  }: {
    /** Only the results of this adapter. */
    adapter?: string | null;
    /** Inside a panel (the setup step): no empty state. */
    compact?: boolean;
  } = $props();

  let list = $state.raw<SavedScanMeta[] | null>(null);
  let failure = $state<string | null>(null);
  let busy = $state<string | null>(null);

  async function load() {
    try {
      list = await listSaved(adapter);
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  // A scan that just ended is written a moment after its last message: read the list again.
  const endedKey = $derived(
    Object.values(live.adapterScans)
      .filter((s) => s.state !== 'running')
      .map((s) => `${s.adapter}:${s.scan_id}`)
      .join('|'),
  );
  let first = true;
  $effect(() => {
    void endedKey;
    if (first) {
      first = false;
      return;
    }
    const timer = setTimeout(load, 700);
    return () => clearTimeout(timer);
  });
  onMount(load);

  async function exportCsv(m: SavedScanMeta) {
    busy = m.id;
    try {
      const saved = await getSaved(m.id);
      const rows = transponderRows(saved.scan, live.adapters, live.streamConfig as unknown as Record<string, StreamFact>);
      downloadText(csvName(m.adapter, m.finished_ms), scanCsv(allHits(rows)));
    } catch (e) {
      toasts.show('bad', `Could not export the scan: ${errorText(e)}`);
    } finally {
      busy = null;
    }
  }

  async function remove(m: SavedScanMeta) {
    try {
      await removeSaved(m.id);
      toasts.show('ok', 'Saved scan removed.');
    } catch (e) {
      toasts.show('bad', `Scan not removed: ${errorText(e)}`);
    }
    await load();
  }

  const label = (m: SavedScanMeta) => m.adapter_name || m.adapter;
</script>

{#if failure && !list}
  <p class="err" role="alert">Could not read the saved scans: {failure}</p>
{:else if list === null}
  <p class="t-small note" aria-busy="true">Loading the saved scans.</p>
{:else if list.length === 0}
  {#if !compact}
    <EmptyState art="adapters" title="No saved scans yet." text="A scan that finishes with services is saved on the server, so you can open and export it later." />
  {/if}
{:else}
  <table class="tbl" data-table="saved-scans" aria-label="Saved scans">
    <thead>
      <tr>
        <th>Scanned</th>
        {#if adapter === null}<th>Adapter</th>{/if}
        <th>System</th>
        <th>Range</th>
        <th class="r">Transponders</th>
        <th class="r">Services</th>
        <th><span class="sr-only">Actions</span></th>
      </tr>
    </thead>
    <tbody>
      {#each list as m (m.id)}
        <tr data-saved-scan={m.id}>
          <td class="num">{dateTime(m.finished_ms)}</td>
          {#if adapter === null}
            <td>
              <a href={adapterHref(m.adapter)}>{label(m)}</a>
              {#if m.device}<div class="t-small dev">{m.device}</div>{/if}
            </td>
          {/if}
          <td>{m.delivery_system ? systemName(m.delivery_system) : '-'}</td>
          <td class="num">{rangeLabel(m.frequency_min_mhz, m.frequency_max_mhz)}</td>
          <td class="r num">{int(m.transponders_with_services)}{#if m.transponders_with_services !== m.transponders}<span class="of"> of {int(m.transponders)}</span>{/if}</td>
          <td class="r num">{int(m.services)}</td>
          <td class="acts">
            <a class="btn small" href={adapterScanHref(m.adapter, m.id)}>Open</a>
            <button type="button" class="btn ghost small" disabled={busy === m.id} onclick={() => exportCsv(m)}>
              <Icon name="download" size={14} /> Export CSV
            </button>
            {#if auth.canOperate}
              <ConfirmButton
                label="Remove"
                small
                danger
                confirmText="Remove this saved scan?"
                detail="Only the saved result goes. The adapter and its streams are not touched."
                ariaLabel="Remove the scan of {label(m)} from {dateTime(m.finished_ms)}"
                onconfirm={() => remove(m)}
              />
            {/if}
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
  <p class="t-small note">Kept on the server; the newest 50 stay.</p>
{/if}

<style>
  .acts {
    display: flex;
    justify-content: flex-end;
    align-items: center;
    gap: 6px;
  }
  .note {
    margin: 8px 0 0;
    color: var(--ink-3);
  }
  .dev {
    color: var(--ink-3);
  }
  .of {
    color: var(--ink-3);
  }
  .err {
    color: var(--alarm);
    margin: 0;
  }
</style>
