<script lang="ts">
  // "Update available" in the top bar: shown only when the server's background check
  // (settings.update_check) found a newer release. It never installs anything; it tells you the
  // command to run on the host.
  import { live } from '../live.svelte';

  const COMMAND = 'sudo gammity update';

  let open = $state(false);
  let copied = $state(false);
  const notice = $derived(live.system?.update ?? null);

  async function copy() {
    try {
      await navigator.clipboard.writeText(COMMAND);
      copied = true;
      window.setTimeout(() => (copied = false), 1500);
    } catch {
      copied = false;
    }
  }

  function onKey(event: KeyboardEvent) {
    if (event.key === 'Escape') open = false;
  }
</script>

<svelte:window onkeydown={onKey} />

{#if notice}
  <span class="wrap">
    <button
      type="button"
      class="pill"
      aria-expanded={open}
      aria-haspopup="dialog"
      title={`gammity ${notice.latest} is available`}
      onclick={() => (open = !open)}
    >
      Update {notice.latest}
    </button>
    {#if open}
      <div class="pop" role="dialog" aria-label="Update available">
        <p>
          gammity <strong>{notice.latest}</strong> is available{live.serverVersion ? ` (running v${live.serverVersion})` : ''}.
          Install it on the host with:
        </p>
        <div class="cmd">
          <code>{COMMAND}</code>
          <button type="button" class="btn small" onclick={() => void copy()}>{copied ? 'Copied' : 'Copy'}</button>
        </div>
        <p class="muted">
          The update is verified (signature and checksum) before the binary is replaced; <code>gammity update --rollback</code>
          restores the previous one.
          {#if notice.url}<a href={notice.url} target="_blank" rel="noopener noreferrer">Release notes</a>.{/if}
        </p>
        <p class="muted">Turn this check off with <code>settings.update_check: false</code>.</p>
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
    width: min(360px, calc(100vw - 32px));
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
  .cmd {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin: 0 0 8px;
    padding: 6px 8px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    border-radius: 6px;
  }
  .muted {
    color: var(--muted);
  }
  code {
    font-family: var(--font-mono);
    font-size: 12.5px;
  }
</style>
