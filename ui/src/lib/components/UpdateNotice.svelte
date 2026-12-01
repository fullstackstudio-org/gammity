<script lang="ts">
  // "Update available" in the top bar: shown when the server's background check found a newer
  // release, or while an update started from the dashboard runs. It says what is going on and
  // sends you to Settings, System, Updates, where the update is started and followed: that block
  // knows whether the update helper is installed and whether updating from the dashboard is on.
  import { auth } from '../auth.svelte';
  import { live } from '../live.svelte';
  import { settingsHref } from '../router.svelte';
  import { update } from '../update.svelte';
  import { isUpgrade, STATE_TEXT, tag } from '../updatestate';

  let open = $state(false);

  const notice = $derived(live.system?.update ?? null);
  const run = $derived(update.run);
  const running = $derived(update.running);
  // Never name a release that is not newer than the running one.
  const offered = $derived(notice != null && (live.serverVersion === '' || isUpgrade(notice.latest, live.serverVersion)) ? notice : null);
  const visible = $derived(offered != null || running);

  function onKey(event: KeyboardEvent) {
    if (event.key === 'Escape') open = false;
  }

  // Admins see an update that runs (or just ended) without opening the notice first.
  $effect(() => {
    if (auth.canAdmin) return update.watch();
  });
</script>

<svelte:window onkeydown={onKey} />

{#if visible}
  <span class="wrap">
    <button
      type="button"
      class="pill"
      aria-expanded={open}
      aria-haspopup="dialog"
      title={running ? 'An update is running' : `gammity ${offered?.latest} is available`}
      onclick={() => (open = !open)}
    >
      {running ? `Updating to ${run?.to ?? ''}` : `Update ${offered?.latest}`}
    </button>
    {#if open}
      <div class="pop" role="dialog" aria-label="Update">
        {#if running && run}
          <p aria-live="polite">
            <strong>{STATE_TEXT[run.state] ?? run.state}</strong>
            {#if run.to}<span class="muted"> ({run.from ? `${tag(run.from)} to ` : ''}{run.to})</span>{/if}
          </p>
        {:else if offered}
          <p>
            gammity <strong>{offered.latest}</strong> is available{live.serverVersion ? ` (running ${tag(live.serverVersion)})` : ''}.
          </p>
        {/if}
        <p>
          <a class="go" href={settingsHref('system')} onclick={() => (open = false)}>
            {running ? 'Follow the update' : auth.canAdmin ? 'Update gammity' : 'See the details'}
          </a>
        </p>
        {#if offered?.url && !running}
          <p class="muted"><a href={offered.url} target="_blank" rel="noopener noreferrer">Release notes</a></p>
        {/if}
      </div>
    {/if}
  </span>
{/if}

<style>
  .wrap {
    position: relative;
    display: inline-flex;
  }
  .pill {
    padding: 2px 9px;
    border: 1px solid var(--accent);
    border-radius: 999px;
    background: transparent;
    color: var(--accent);
    font: inherit;
    font-size: 12.5px;
    font-weight: 500;
    white-space: nowrap;
    cursor: pointer;
  }
  .pill:hover {
    background: var(--surface-2);
  }
  .pop {
    position: absolute;
    top: calc(100% + 10px);
    right: 0;
    z-index: 50;
    width: min(340px, calc(100vw - 32px));
    padding: 12px 14px;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 8px;
    box-shadow: var(--shadow-pop);
    color: var(--ink);
    font-size: 13.5px;
    line-height: 1.45;
  }
  .pop p {
    margin: 0 0 8px;
  }
  .pop p:last-child {
    margin-bottom: 0;
  }
  .muted {
    color: var(--muted);
  }
  .go {
    font-weight: 500;
  }
</style>
