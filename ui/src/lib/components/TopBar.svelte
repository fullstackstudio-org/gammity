<script lang="ts">
  // The top bar: wordmark left, the pages as text tabs, link state, theme toggle and version right.
  // Below 760 px the pages move into a menu.
  import { routes, router } from '../router.svelte';
  import { auth } from '../auth.svelte';
  import { live } from '../live.svelte';
  import { servers } from '../servers.svelte';
  import { target } from '../target.svelte';
  import ServerSwitcher from './ServerSwitcher.svelte';
  import { theme } from '../theme.svelte';
  import Icon from './Icon.svelte';
  import Brand from './Brand.svelte';
  import PasswordDialog from './PasswordDialog.svelte';
  import UpdateNotice from './UpdateNotice.svelte';

  let menuOpen = $state(false);
  let passwordOpen = $state(false);

  const link = $derived(
    live.conn === 'open' && !live.stale
      ? { text: 'Live', shape: 'dot' as const, color: 'var(--onair)' }
      : live.conn === 'connecting'
        ? { text: 'Connecting', shape: 'ring' as const, color: 'var(--caution)' }
        : { text: 'Not live', shape: 'square' as const, color: 'var(--alarm)' },
  );

  function onKey(event: KeyboardEvent) {
    if (event.key === 'Escape') menuOpen = false;
  }
</script>

<svelte:window onkeydown={onKey} />

<div class="top">
  <a href="#/overview" class="brand" aria-label="gammity, go to the overview">
    <Brand part="mark" height={26} />
    <Brand part="word" height={24} />
  </a>

  <nav class="pages" class:open={menuOpen} aria-label="Main menu">
    {#each routes.filter((r) => (!r.admin || auth.canAdmin) && !r.servers) as route (route.path)}
      {@const active = router.path === route.path}
      <a
        href={'#' + route.path}
        class:active
        aria-current={active ? 'page' : undefined}
        onclick={() => (menuOpen = false)}
      >
        {route.label}
      </a>
    {/each}
  </nav>

  <div class="tools">
    {#if servers.list.length > 0}
      <ServerSwitcher />
    {/if}
    <span class="link" role="status" style:color={link.color} title={target.remote ? `Live data of ${target.name}` : undefined}>
      <svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true">
        {#if link.shape === 'dot'}
          <circle cx="5" cy="5" r="4.5" fill="currentColor" />
        {:else if link.shape === 'ring'}
          <circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.8" />
        {:else}
          <rect x="0.75" y="0.75" width="8.5" height="8.5" fill="currentColor" />
        {/if}
      </svg>
      {link.text}
    </span>
    {#if live.serverVersion}<span class="ver num">v{live.serverVersion}</span>{/if}
    <UpdateNotice />
    {#if auth.enabled && auth.user}
      <span class="who" title={`Signed in as ${auth.user} (${auth.role})`}>
        <span class="user">{auth.user}</span>
        <span class="role">{auth.role}</span>
      </span>
      <button type="button" class="btn small" onclick={() => (passwordOpen = true)}>Change password</button>
      <button type="button" class="btn small" onclick={() => void auth.logout()}>Sign out</button>
    {/if}
    <button
      type="button"
      class="icon-btn"
      onclick={() => theme.toggle()}
      title={theme.current === 'dark' ? 'Light theme' : 'Dark theme'}
      aria-label={theme.current === 'dark' ? 'Switch to the light theme' : 'Switch to the dark theme'}
    >
      <Icon name={theme.current === 'dark' ? 'sun' : 'moon'} size={18} />
    </button>
    <button
      type="button"
      class="icon-btn menu"
      onclick={() => (menuOpen = !menuOpen)}
      aria-expanded={menuOpen}
      aria-label={menuOpen ? 'Close the menu' : 'Open the menu'}
    >
      <Icon name="list" size={18} />
    </button>
  </div>
</div>

<PasswordDialog bind:open={passwordOpen} />

<style>
  .top {
    position: relative;
    display: flex;
    align-items: stretch;
    gap: 28px;
    height: 48px;
    padding: 0 28px;
    background: var(--bar);
    box-sizing: border-box;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 9px;
    color: var(--ink);
    text-decoration: none;
  }
  .pages {
    display: flex;
    align-items: stretch;
    gap: 2px;
    min-width: 0;
  }
  .pages a {
    position: relative;
    display: inline-flex;
    align-items: center;
    padding: 0 12px;
    color: var(--muted);
    font-size: 14.5px;
    font-weight: 500;
    text-decoration: none;
  }
  .pages a:hover {
    color: var(--ink);
  }
  .pages a.active {
    color: var(--ink);
  }
  .pages a.active::after {
    content: '';
    position: absolute;
    left: 12px;
    right: 12px;
    bottom: 0;
    height: 2px;
    background: var(--accent);
  }
  .pages a:focus-visible {
    outline-offset: -3px;
  }
  .tools {
    display: flex;
    align-items: center;
    gap: 14px;
    margin-left: auto;
    font-size: 13.5px;
  }
  .link {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 500;
  }
  .ver {
    color: var(--muted);
  }
  .who {
    display: inline-flex;
    align-items: baseline;
    gap: 6px;
    min-width: 0;
  }
  .user {
    max-width: 140px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
  }
  .role {
    color: var(--muted);
    font-size: 12.5px;
  }
  .icon-btn {
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--muted);
    cursor: pointer;
  }
  .icon-btn:hover {
    background: var(--surface-2);
    color: var(--ink);
  }
  .menu {
    display: none;
  }
  /* Eleven menu items plus the tools need the room on a laptop screen. */
  @media (max-width: 1560px) {
    .top {
      gap: 18px;
    }
    .pages a {
      padding: 0 8px;
    }
    .pages a.active::after {
      left: 8px;
      right: 8px;
    }
  }
  @media (max-width: 1380px) {
    .ver,
    .role {
      display: none;
    }
    .top {
      gap: 14px;
      padding: 0 20px;
    }
    .tools {
      gap: 10px;
    }
    .pages a {
      padding: 0 6px;
      font-size: 14px;
    }
    .pages a.active::after {
      left: 6px;
      right: 6px;
    }
  }
  @media (max-width: 1000px) {
    .ver,
    .role {
      display: none;
    }
  }
  @media (max-width: 520px) {
    .who {
      display: none;
    }
  }
  @media (max-width: 760px) {
    .top {
      padding: 0 12px 0 16px;
      gap: 12px;
    }
    .menu {
      display: grid;
    }
    .pages {
      display: none;
      position: absolute;
      top: 100%;
      left: 0;
      right: 0;
      z-index: 40;
      flex-direction: column;
      padding: 6px 8px 10px;
      background: var(--surface);
      border-bottom: 1px solid var(--line);
      box-shadow: var(--shadow-pop);
    }
    .pages.open {
      display: flex;
    }
    .pages a {
      height: 40px;
      font-size: 15px;
    }
    .pages a.active::after {
      left: 12px;
      right: auto;
      width: 24px;
    }
  }
</style>
