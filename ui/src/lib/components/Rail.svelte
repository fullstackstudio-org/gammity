<script lang="ts">
  // The icon rail on the left: the sections of the dashboard as icons (labels as tooltips, or
  // beside the icons when the rail is expanded with the hamburger), help and the user at the
  // bottom. On a narrow screen it is a drawer that the hamburger of the page header opens.
  import { auth } from '../auth.svelte';
  import { RAIL, railOf } from '../nav';
  import { router } from '../router.svelte';
  import { servers } from '../servers.svelte';
  import { shell } from '../shell.svelte';
  import Brand from './Brand.svelte';
  import Icon from './Icon.svelte';
  import PasswordDialog from './PasswordDialog.svelte';

  const HELP = 'https://github.com/fullstackstudio-org/gammity/tree/main/docs';

  let passwordOpen = $state(false);
  let userOpen = $state(false);

  const current = $derived(railOf(router.path));
  const items = $derived(RAIL.filter((r) => !r.servers || servers.list.length > 0));

  function onKey(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      userOpen = false;
      shell.drawer = false;
    }
  }
</script>

<svelte:window
  onkeydown={onKey}
  onclick={(e) => {
    if (!(e.target as Element).closest?.('.userbox')) userOpen = false;
  }}
/>

{#if shell.drawer}
  <button type="button" class="scrim" aria-label="Close the menu" onclick={() => (shell.drawer = false)}></button>
{/if}

<aside class="rail" class:wide={shell.expanded} class:open={shell.drawer}>
  <div class="top">
    <button
      type="button"
      class="burger"
      aria-expanded={shell.expanded}
      aria-label={shell.expanded ? 'Collapse the menu' : 'Expand the menu'}
      onclick={() => shell.toggle()}
    >
      <Icon name="list" size={20} />
    </button>
    <a href="#/streams" class="brand" aria-label="gammity, go to the streams">
      <span class="tile"><Brand part="mark" height={22} /></span>
      <span class="word"><Brand part="word" height={20} /></span>
    </a>
  </div>

  <nav aria-label="Main menu">
    {#each items as item (item.key)}
      {@const active = current === item.key}
      <a href={item.href} class:active aria-current={active ? 'page' : undefined} onclick={() => (shell.drawer = false)}>
        <Icon name={item.icon} size={20} />
        <span class="label">{item.label}</span>
      </a>
    {/each}
  </nav>

  <div class="bottom">
    <a href={HELP} target="_blank" rel="noopener noreferrer" class="entry">
      <Icon name="help" size={20} />
      <span class="label">Help</span>
    </a>
    {#if auth.enabled && auth.user}
      <div class="userbox">
        <button
          type="button"
          class="entry"
          aria-haspopup="menu"
          aria-expanded={userOpen}
          title={`Signed in as ${auth.user} (${auth.role})`}
          onclick={() => (userOpen = !userOpen)}
        >
          <Icon name="user" size={20} />
          <span class="label">{auth.user}</span>
        </button>
        {#if userOpen}
          <div class="pop" role="menu">
            <div class="who">Signed in as <strong>{auth.user}</strong> <span class="role">{auth.role}</span></div>
            <button type="button" role="menuitem" onclick={() => { userOpen = false; passwordOpen = true; }}>Change password</button>
            <button type="button" role="menuitem" onclick={() => { userOpen = false; void auth.logout(); }}>
              <Icon name="logout" size={15} /> Sign out
            </button>
          </div>
        {/if}
      </div>
    {/if}
  </div>
</aside>

<PasswordDialog bind:open={passwordOpen} />

<style>
  .rail {
    position: sticky;
    top: 0;
    z-index: 50;
    flex: none;
    display: flex;
    flex-direction: column;
    width: 52px;
    height: 100vh;
    box-sizing: border-box;
    background: var(--rail);
    color: var(--rail-ink);
    transition: width 0.14s ease-out;
  }
  .rail.wide {
    width: 196px;
  }
  .top {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 52px;
    padding: 0 6px;
    flex: none;
    border-bottom: 1px solid var(--rail-line);
  }
  .rail:not(.wide) .brand {
    display: none;
  }
  .burger,
  .entry {
    all: unset;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    justify-content: center;
    width: 40px;
    height: 36px;
    border-radius: var(--radius);
    color: var(--rail-ink);
    cursor: pointer;
    flex: none;
  }
  .burger:hover,
  .entry:hover {
    background: var(--rail-hover);
    color: #fff;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    color: #fff;
    text-decoration: none;
  }
  .tile {
    display: grid;
    place-items: center;
    width: 26px;
    height: 26px;
    border-radius: 7px;
    box-shadow: 0 0 0 1px rgb(255 255 255 / 0.28);
    flex: none;
  }
  .word {
    display: inline-flex;
  }
  nav {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 10px 6px;
  }
  nav a {
    position: relative;
    display: flex;
    align-items: center;
    gap: 12px;
    height: 36px;
    padding: 0 10px;
    border-radius: var(--radius);
    color: var(--rail-ink);
    text-decoration: none;
    font-size: 14px;
    font-weight: 500;
    white-space: nowrap;
  }
  nav a:hover {
    background: var(--rail-hover);
    color: #fff;
  }
  nav a.active {
    background: var(--rail-active);
    color: #fff;
    box-shadow: inset 0 0 0 1px var(--rail-line);
  }
  nav a.active::before {
    content: '';
    position: absolute;
    left: -6px;
    top: 9px;
    bottom: 9px;
    width: 3px;
    border-radius: 0 3px 3px 0;
    background: #8fb2e8;
  }
  nav a:focus-visible,
  .burger:focus-visible,
  .entry:focus-visible {
    outline: 2px solid #fff;
    outline-offset: -2px;
  }
  .bottom {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 8px 6px 10px;
    flex: none;
    border-top: 1px solid var(--rail-line);
  }
  .bottom .entry {
    width: auto;
    justify-content: flex-start;
    gap: 12px;
    padding: 0 10px;
    font-size: 14px;
    font-weight: 500;
    white-space: nowrap;
    text-decoration: none;
  }
  .userbox {
    position: relative;
  }
  .userbox .entry {
    width: 100%;
  }

  /* Collapsed: the labels are tooltips beside the icon. Expanded: they sit in the row. */
  .label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .rail:not(.wide) nav a,
  .rail:not(.wide) .bottom .entry {
    position: relative;
    justify-content: center;
    padding: 0;
  }
  .rail:not(.wide) .bottom .entry,
  .rail:not(.wide) .userbox .entry {
    width: 40px;
  }
  .rail:not(.wide) .label {
    position: absolute;
    left: calc(100% + 6px);
    top: 50%;
    transform: translateY(-50%);
    z-index: 60;
    padding: 4px 9px;
    border-radius: 4px;
    background: #06142a;
    color: #fff;
    font-size: 12.5px;
    font-weight: 500;
    opacity: 0;
    pointer-events: none;
    transition: opacity 0.1s;
    overflow: visible;
  }
  .rail:not(.wide) a:hover .label,
  .rail:not(.wide) a:focus-visible .label,
  .rail:not(.wide) .entry:hover .label,
  .rail:not(.wide) .entry:focus-visible .label {
    opacity: 1;
  }

  .pop {
    position: absolute;
    left: calc(100% + 6px);
    bottom: 0;
    z-index: 70;
    min-width: 200px;
    padding: 4px;
    display: flex;
    flex-direction: column;
    background: var(--surface);
    color: var(--ink);
    border: 1px solid var(--line);
    border-radius: var(--radius-card);
    box-shadow: var(--shadow-pop);
  }
  .rail.wide .pop {
    left: 8px;
    right: 8px;
    bottom: calc(100% + 4px);
    min-width: 0;
  }
  .pop .who {
    padding: 8px 10px;
    border-bottom: 1px solid var(--line);
    margin-bottom: 4px;
    font-size: 13px;
    color: var(--muted);
  }
  .pop .who strong {
    color: var(--ink);
  }
  .role {
    font-size: 12px;
  }
  .pop button {
    all: unset;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 10px;
    border-radius: 5px;
    cursor: pointer;
    font-size: 14px;
  }
  .pop button:hover,
  .pop button:focus-visible {
    background: var(--surface-2);
  }
  .scrim {
    display: none;
  }

  @media (max-width: 760px) {
    .rail {
      position: fixed;
      left: 0;
      top: 0;
      bottom: 0;
      width: 196px;
      transform: translateX(-100%);
      transition: transform 0.16s ease-out;
    }
    .rail.open {
      transform: none;
      box-shadow: var(--shadow-pop);
    }
    .rail:not(.wide) .brand {
      display: flex;
    }
    .rail:not(.wide) .label {
      position: static;
      transform: none;
      opacity: 1;
      background: transparent;
      padding: 0;
      pointer-events: auto;
    }
    .rail:not(.wide) nav a,
    .rail:not(.wide) .bottom .entry,
    .rail:not(.wide) .userbox .entry {
      width: auto;
      justify-content: flex-start;
      padding: 0 10px;
    }
    .rail:not(.wide) .userbox .entry {
      width: 100%;
    }
    .burger {
      display: none;
    }
    .scrim {
      display: block;
      position: fixed;
      inset: 0;
      z-index: 45;
      border: 0;
      background: rgb(6 20 42 / 0.5);
    }
  }
</style>
