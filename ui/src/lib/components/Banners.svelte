<script lang="ts">
  // Messages that must not be missed: the connection to the server is gone, the config file
  // on disk was rejected, or an account still has the default password of the first start.
  import { live } from '../live.svelte';
  import { shortRevision } from '../format';
  import { api } from '../api';
  import type { MeInfo } from '../api-types';

  let defaultPassword = $state(false);
  $effect(() => {
    // Asked again whenever the config changed (a password change is a config change).
    void live.configChange.seq;
    api
      .get<MeInfo>('/auth/me')
      .then((me) => (defaultPassword = me.default_password ?? false))
      .catch(() => undefined);
  });
</script>

{#if live.conn !== 'open'}
  <div class="banner alarm" role="alert">
    <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><rect x="0.75" y="0.75" width="8.5" height="8.5" fill="currentColor" /></svg>
    <strong>No connection to the server.</strong>
    <span>
      The numbers on screen are out of date.
      {#if live.conn === 'connecting'}
        Connecting.
      {:else}
        Retrying in {live.retryInSec} s.
      {/if}
    </span>
  </div>
{:else if live.stale}
  <div class="banner caution" role="status">
    <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.8" /></svg>
    <strong>The server stopped sending data.</strong>
    <span>The numbers on screen may be out of date.</span>
  </div>
{/if}

{#if defaultPassword}
  <div class="banner caution" role="status">
    <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.8" /></svg>
    <strong>The default password is still in use.</strong>
    <span>An account (normally admin) can still sign in with the password gammity. Sign in with it and choose a new password, or delete the account under Settings, Users.</span>
  </div>
{/if}

{#if live.config && !live.config.valid}
  <div class="banner alarm block" role="alert">
    <div class="line">
      <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><rect x="0.75" y="0.75" width="8.5" height="8.5" fill="currentColor" /></svg>
      <strong>The config file is invalid.</strong>
      <span>
        The previous config ({shortRevision(live.config.revision)}) stays active. Fix the file to apply your changes.
      </span>
    </div>
    <ul>
      {#each live.config.problems as problem, i (i)}
        <li>
          {#if problem.path}<code class="mono">{problem.path}</code>: {/if}{problem.message}
          {#if problem.line && !problem.message.includes('line')}<span class="where"> (line {problem.line}{problem.column ? `, column ${problem.column}` : ''})</span>{/if}
        </li>
      {/each}
    </ul>
  </div>
{/if}

<style>
  .banner {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 10px;
    padding: 9px 28px;
    border-bottom: 1px solid;
    font-size: 14px;
  }
  .banner.alarm {
    color: var(--alarm);
    border-color: color-mix(in srgb, var(--alarm) 35%, var(--line));
    background: color-mix(in srgb, var(--alarm) 9%, var(--surface));
  }
  .banner.caution {
    color: var(--caution);
    border-color: color-mix(in srgb, var(--caution) 35%, var(--line));
    background: color-mix(in srgb, var(--caution) 9%, var(--surface));
  }
  .banner span,
  .banner li {
    color: var(--ink);
  }
  .banner.block {
    display: block;
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 10px;
  }
  ul {
    margin: 6px 0 0 20px;
    padding: 0;
    list-style: disc;
  }
  li {
    overflow-wrap: anywhere;
  }
  .where {
    color: var(--muted);
  }
</style>
