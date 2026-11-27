<script lang="ts">
  // The top bar: wordmark left, the pages as text tabs, link state, theme toggle and version right.
  // Below 760 px the pages move into a menu.
  import { routes, router } from '../router.svelte';
  import { live } from '../live.svelte';
  import { theme } from '../theme.svelte';
  import Icon from './Icon.svelte';

  let menuOpen = $state(false);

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
    <svg width="22" height="22" viewBox="0 0 22 22" aria-hidden="true">
      <rect x="2" y="9" width="4" height="11" rx="1" fill="var(--accent)" />
      <rect x="9" y="3" width="4" height="17" rx="1" fill="var(--accent)" />
      <rect x="16" y="12" width="4" height="8" rx="1" fill="var(--accent)" />
    </svg>
    <span class="word display">gammity</span>
  </a>

  <nav class="pages" class:open={menuOpen} aria-label="Main menu">
    {#each routes as route (route.path)}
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
    <span class="link" role="status" style:color={link.color}>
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
    gap: 8px;
    color: var(--ink);
    text-decoration: none;
  }
  .word {
    font-size: 23px;
    font-weight: 700;
    letter-spacing: 0.005em;
    line-height: 1;
    padding-bottom: 2px;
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
  @media (max-width: 1000px) {
    .ver {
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
