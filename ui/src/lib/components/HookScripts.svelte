<script lang="ts">
  // Settings, Hooks: whether hook endpoints may run local scripts. Read-only on purpose: the switch
  // is set in the config file and read at start, never through the dashboard, the API or the
  // cluster (`settings.hook_scripts`). A script runs with the rights of gammity, so this block
  // says so wherever scripts are mentioned.
  import { onMount } from 'svelte';
  import { hooks } from '../hooks.svelte';
  import InsecureTag from './InsecureTag.svelte';

  onMount(() => void hooks.load());

  const scripts = $derived(hooks.scripts);
</script>

<div class="scripts" data-setting="settings.hook_scripts" role="group" aria-label="Local scripts">
  {#if scripts?.enabled}
    <p class="lead"><InsecureTag /> <strong>Enabled.</strong> Hooks may run a script from the folder below.</p>
    <dl class="facts">
      <div>
        <dt>Folder</dt>
        <dd class="mono">{scripts.dir}</dd>
      </div>
      {#if scripts.user}
        <div>
          <dt>Runs as</dt>
          <dd class="mono">{scripts.user}</dd>
        </div>
      {/if}
    </dl>
    <p class="warn" role="note">Insecure: a script runs with the rights of gammity.</p>
  {:else}
    <p class="lead"><strong>Disabled.</strong> gammity only calls addresses.</p>
    <p class="t-small">
      To let it run scripts from a folder on this server, set <code class="mono">settings.hook_scripts.enabled</code> in the config file and restart.
    </p>
    <p class="warn" role="note">Insecure: a script runs with the rights of gammity.</p>
  {/if}
  {#if scripts?.restart_required}
    <p class="t-small" role="status">The config file says something else than this server runs. Restart gammity to apply it.</p>
  {/if}
</div>

<style>
  .scripts {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  p {
    margin: 0;
  }
  .lead {
    font-size: var(--t-body);
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    gap: 0 var(--s-5);
    margin: 0;
  }
  .facts > div {
    padding: var(--s-2) 0;
    min-width: 0;
  }
  .facts dt {
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .facts dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .warn {
    padding: var(--s-2) var(--s-3);
    border-left: 3px solid var(--warn);
    background: var(--warn-tint);
    font-size: var(--t-meta);
  }
</style>
