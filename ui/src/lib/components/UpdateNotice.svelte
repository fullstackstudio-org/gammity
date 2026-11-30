<script lang="ts">
  // "Update available" in the top bar: shown when the server's background check
  // (settings.update_check) found a newer release, or while an update started from the
  // dashboard runs. Admins can start the update here when settings.update.api is on and the
  // host has the update helper (gammity-update.path); otherwise it tells you the command to run
  // on the host. The server never installs anything itself: it writes a request that the root
  // helper verifies (signature and checksum), installs and rolls back when the new version does
  // not come up healthy.
  import { api, errorText } from '../api';
  import type { UpdateStatus, UpdateStatusFile } from '../api-types';
  import { auth } from '../auth.svelte';
  import { live } from '../live.svelte';
  import ConfirmButton from './ConfirmButton.svelte';

  const COMMAND = 'sudo gammity update';
  const POLL_MS = 2000;

  let open = $state(false);
  let copied = $state(false);
  let status = $state<UpdateStatus | null>(null);
  let starting = $state(false);
  let error = $state<string | null>(null);
  let timer: number | undefined;

  const notice = $derived(live.system?.update ?? null);
  const run = $derived<UpdateStatusFile | null>(status?.api?.run ?? null);
  const running = $derived(run != null && !isFinal(run.state));
  const canUpdate = $derived(
    auth.canAdmin && status?.api?.enabled === true && status?.api?.helper === true && !running,
  );
  const visible = $derived(notice != null || running);

  const STATE_TEXT: Record<string, string> = {
    idle: 'Idle',
    requested: 'Requested; waiting for the update helper',
    downloading: 'Downloading',
    verifying: 'Checking signature and checksum',
    installing: 'Installing',
    restarting: 'Restarting gammity and waiting until it is healthy',
    done: 'Done',
    rolled_back: 'Rolled back',
    failed: 'Failed',
  };

  function isFinal(state: string): boolean {
    return state === 'idle' || state === 'done' || state === 'rolled_back' || state === 'failed';
  }

  async function refresh() {
    try {
      status = await api.get<UpdateStatus>('/system/update');
    } catch {
      // The server restarts during an update; keep polling.
    }
  }

  function schedule() {
    window.clearTimeout(timer);
    if (open || running) timer = window.setTimeout(() => void tick(), POLL_MS);
  }

  async function tick() {
    await refresh();
    schedule();
  }

  async function toggle() {
    open = !open;
    if (open) await tick();
  }

  async function start() {
    if (!notice) return;
    starting = true;
    error = null;
    try {
      await api.post('/system/update', { version: notice.latest });
      await tick();
    } catch (e) {
      error = errorText(e);
    } finally {
      starting = false;
    }
  }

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

  // Admins see an update that runs (or just ended) without opening the notice first.
  $effect(() => {
    if (auth.canAdmin) void tick();
  });

  $effect(() => () => window.clearTimeout(timer));
</script>

<svelte:window onkeydown={onKey} />

{#if visible}
  <span class="wrap">
    <button
      type="button"
      class="pill"
      aria-expanded={open}
      aria-haspopup="dialog"
      title={running ? 'An update is running' : `gammity ${notice?.latest} is available`}
      onclick={() => void toggle()}
    >
      {running ? `Updating to ${run?.to ?? ''}` : `Update ${notice?.latest}`}
    </button>
    {#if open}
      <div class="pop" role="dialog" aria-label="Update">
        {#if run && (running || run.state !== 'idle')}
          <div class="run" aria-live="polite">
            <p>
              <strong>{STATE_TEXT[run.state] ?? run.state}</strong>
              {#if run.to}<span class="muted"> ({run.from ? `v${run.from} to ` : ''}{run.to})</span>{/if}
            </p>
            {#if run.state === 'done'}
              <p>gammity {run.to} is running. <button type="button" class="link" onclick={() => location.reload()}>Reload the dashboard</button></p>
            {/if}
            {#if run.error}<p class="err">{run.error}</p>{/if}
            {#if run.log && run.log.length > 0}
              <p class="muted small">{run.log[run.log.length - 1]}</p>
            {/if}
          </div>
        {/if}
        {#if notice && !running}
          <p>
            gammity <strong>{notice.latest}</strong> is available{live.serverVersion ? ` (running v${live.serverVersion})` : ''}.
          </p>
          {#if canUpdate}
            <div class="act">
              <ConfirmButton
                label="Update now"
                confirmText={`Install ${notice.latest} and restart gammity?`}
                busy={starting}
                onconfirm={() => void start()}
              />
            </div>
            <p class="muted">
              The release is verified (signature and checksum) before the binary is replaced; streams stop briefly while
              gammity restarts. If the new version does not come up healthy within a minute, the previous one is put back.
            </p>
          {:else}
            <p>Install it on the host with:</p>
            <div class="cmd">
              <code>{COMMAND}</code>
              <button type="button" class="btn small" onclick={() => void copy()}>{copied ? 'Copied' : 'Copy'}</button>
            </div>
            <p class="muted">
              The update is verified (signature and checksum) before the binary is replaced; <code>gammity update --rollback</code>
              restores the previous one.
              {#if auth.canAdmin && status?.api && !status.api.enabled}
                Turn on <code>settings.update.api</code> to update from here.
              {:else if auth.canAdmin && status?.api && !status.api.helper}
                Updating from here needs the update helper (<code>sudo gammity service install</code>).
              {/if}
            </p>
          {/if}
          {#if error}<p class="err">{error}</p>{/if}
          {#if notice.url}<p class="muted"><a href={notice.url} target="_blank" rel="noopener noreferrer">Release notes</a></p>{/if}
          <p class="muted">Turn this check off with <code>settings.update_check: false</code>.</p>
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
    width: min(380px, calc(100vw - 32px));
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
  .run {
    margin: 0 0 10px;
    padding: 8px 10px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    border-radius: 6px;
  }
  .act {
    margin: 0 0 8px;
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
  .small {
    font-size: 12.5px;
  }
  .err {
    color: var(--alarm);
  }
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    text-decoration: underline;
    cursor: pointer;
  }
  code {
    font-family: var(--font-mono);
    font-size: 12.5px;
  }
</style>
