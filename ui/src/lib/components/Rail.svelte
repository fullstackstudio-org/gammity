<script lang="ts">
  // The rail on the left: the sections of the dashboard as icons (labels as tooltips, or beside
  // the icons when the rail is expanded with the hamburger), Settings, Help and the user menu at
  // the bottom. Its width is a token and never depends on the page. On a narrow screen it is a
  // drawer that the hamburger of the page header opens.
  import { api } from '../api';
  import { auth } from '../auth.svelte';
  import { live } from '../live.svelte';
  import { RAIL, clusterPresent, featureOn, railOf } from '../nav';
  import { router } from '../router.svelte';
  import { servers } from '../servers.svelte';
  import { tally } from '../status';
  import { shell } from '../shell.svelte';
  import Brand from './Brand.svelte';
  import DevicesDialog from './DevicesDialog.svelte';
  import Icon from './Icon.svelte';
  import PasswordDialog from './PasswordDialog.svelte';
  import TwoFactorDialog from './TwoFactorDialog.svelte';

  const HELP = 'https://github.com/fullstackstudio-org/gammity/tree/main/docs';

  let passwordOpen = $state(false);
  let twoFactorOpen = $state(false);
  let devicesOpen = $state(false);
  let userOpen = $state(false);
  /** Whether the server reports two-factor support in `GET /auth/me`; null until asked. */
  let twoFactor = $state<boolean | null>(null);

  const current = $derived(railOf(router.path));

  /** The cluster page only shows when this server is in a cluster or has link peers. */
  const clustered = $derived(clusterPresent(live.configRaw));
  const visible = $derived(RAIL.filter((r) => (!r.servers || servers.list.length > 0) && (!r.cluster || clustered) && (!r.feature || featureOn(live.configRaw, r.feature) || railOf(router.path) === r.key)));
  const main = $derived(visible.filter((r) => !r.bottom));
  const bottom = $derived(visible.filter((r) => r.bottom));

  // The two-factor entry is feature-detected: it shows when /auth/me carries a two-factor field.
  $effect(() => {
    if (!userOpen || twoFactor !== null) return;
    api
      .get<Record<string, unknown>>('/auth/me')
      .then((me) => (twoFactor = Object.keys(me).some((k) => /two_?factor|totp|mfa/i.test(k))))
      .catch(() => (twoFactor = false));
  });

  function onKey(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      userOpen = false;
      shell.drawer = false;
    }
  }
  const ROLE_WORDS: Record<string, string> = { admin: 'Administrator', operator: 'Operator', observer: 'Observer' };
  /** A role in words ("Administrator"), or the raw role when it is not one of the known ones. */
  const roleWord = (r: string | null | undefined) => (r ? (ROLE_WORDS[r] ?? r) : '');
  /** Up to two initials of the user name ("jan.de.vries" gives "JD"). */
  const initials = (name: string) => {
    const parts = name.split(/[\s._@-]+/).filter(Boolean);
    return (parts.length > 1 ? parts[0][0] + parts[1][0] : name.slice(0, 2)).toUpperCase();
  };
  /** Streams that are off air (enabled, not running): the badge on Streams. */
  const offAir = $derived(tally(live.streams).offair);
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
    <a href="#/overview" class="brand" aria-label="gammity, go to the overview">
      <Brand part="mark" height={24} />
      <span class="word"><Brand part="word" height={20} /></span>
    </a>
  </div>

  <nav aria-label="Main menu">
  <div class="items">
    {#each main as item (item.key)}
      {@const active = current === item.key}
      <a href={item.href} class:active aria-current={active ? 'page' : undefined} title={item.key === 'streams' && offAir > 0 ? `${offAir} off air` : undefined} onclick={() => (shell.drawer = false)}>
        <Icon name={item.icon} size={20} />
        <span class="label">{item.label}</span>
        {#if item.key === 'streams' && offAir > 0}
          <span class="badge" aria-hidden="true">{offAir}</span>
        {/if}
      </a>
    {/each}
  </div>

  <div class="bottom">
    {#each bottom as item (item.key)}
      {@const active = current === item.key}
      <a href={item.href} class="entry" class:active aria-current={active ? 'page' : undefined} onclick={() => (shell.drawer = false)}>
        <Icon name={item.icon} size={20} />
        <span class="label">{item.label}</span>
      </a>
    {/each}
    <a href={HELP} target="_blank" rel="noopener noreferrer" class="entry">
      <Icon name="help" size={20} />
      <span class="label">Help</span>
      <span class="ext"><Icon name="external" size={14} /></span>
    </a>
    {#if auth.enabled && auth.user}
      <div class="userbox">
        <button
          type="button"
          class="entry"
          aria-haspopup="menu"
          aria-expanded={userOpen}
          title={`Signed in as ${auth.user} (${roleWord(auth.role)})`}
          onclick={() => (userOpen = !userOpen)}
        >
          <span class="avatar" aria-hidden="true">{initials(String(auth.user))}</span>
          <span class="label who-row">
            <span class="nm">{auth.user}</span>
            {#if roleWord(auth.role) && roleWord(auth.role).toLowerCase() !== String(auth.user).toLowerCase()}<span class="rl">{roleWord(auth.role)}</span>{/if}
          </span>
        </button>
        {#if userOpen}
          <div class="pop" role="menu">
            <!-- The role says what this account may do; it is named in words and left out when it only repeats the user name. -->
            <div class="who">Signed in as <strong>{auth.user}</strong>{#if roleWord(auth.role) && roleWord(auth.role).toLowerCase() !== String(auth.user).toLowerCase()}<span class="role"> · {roleWord(auth.role)}</span>{/if}</div>
            <button type="button" role="menuitem" onclick={() => { userOpen = false; passwordOpen = true; }}>Change password</button>
            {#if twoFactor}
              <button type="button" role="menuitem" onclick={() => { userOpen = false; twoFactorOpen = true; }}>Two-factor authentication</button>
            {/if}
            <button type="button" role="menuitem" onclick={() => { userOpen = false; devicesOpen = true; }}>Signed-in devices</button>
            <button type="button" role="menuitem" onclick={() => { userOpen = false; void auth.logout(); }}>
              <Icon name="logout" size={16} /> Sign out
            </button>
          </div>
        {/if}
      </div>
    {/if}
  </div>
  </nav>
</aside>

<PasswordDialog bind:open={passwordOpen} />
<TwoFactorDialog bind:open={twoFactorOpen} />
<DevicesDialog bind:open={devicesOpen} />

<style>
  /* Geometry: the icons sit at the same x (centre of the 64px collapsed rail) whether the rail is
     collapsed or expanded, so nothing jumps when the hamburger toggles. */
  .rail {
    --icon-x: 22px;
    position: sticky;
    top: 0;
    z-index: 50;
    flex: none;
    display: flex;
    flex-direction: column;
    width: var(--rail-w);
    min-width: var(--rail-w);
    height: 100vh;
    box-sizing: border-box;
    background: var(--rail);
    color: var(--rail-ink);
    border-right: 1px solid var(--rail-line);
    transition:
      width 140ms var(--ease-out),
      min-width 140ms var(--ease-out);
  }
  .rail.wide {
    width: var(--rail-w-wide);
    min-width: var(--rail-w-wide);
  }
  /* The logo row is as tall as the page header up to its title row (24px padding + 40px), with the
     burger and logo centred on the title baseline. */
  .top {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    height: 64px;
    padding: var(--s-5) 0 0 12px;
    box-sizing: border-box;
    flex: none;
  }
  .rail:not(.wide) .brand {
    display: none;
  }
  .burger {
    all: unset;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    justify-content: center;
    width: 40px;
    height: 40px;
    border-radius: var(--r-control);
    color: var(--ink-3);
    cursor: pointer;
    flex: none;
    transition:
      background-color 120ms ease,
      color 120ms ease;
  }
  .burger:hover {
    background: var(--rail-hover);
    color: var(--ink);
  }
  .brand {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    min-width: 0;
    color: var(--ink);
    text-decoration: none;
  }
  .word {
    display: inline-flex;
  }
  nav {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .items {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: var(--s-3) 0;
  }
  .bottom {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: var(--s-2) 0 var(--s-3);
    flex: none;
    border-top: 1px solid var(--rail-line);
  }

  /* One row: 40px, icon in ink-3, label in ink-2. Hover lights the row, active is a navy 2px bar on
     the left edge with navy text and icon. */
  nav a,
  .entry {
    all: unset;
    box-sizing: border-box;
    position: relative;
    display: flex;
    align-items: center;
    gap: var(--s-3);
    height: 40px;
    width: 100%;
    padding: 0 var(--s-3) 0 var(--icon-x);
    color: var(--rail-ink);
    text-decoration: none;
    font-size: var(--t-body);
    font-weight: 500;
    white-space: nowrap;
    cursor: pointer;
    transition:
      background-color 120ms ease,
      color 120ms ease;
  }
  nav a :global(svg),
  .entry :global(svg) {
    flex: none;
    color: var(--ink-3);
    transition: color 120ms ease;
  }
  nav a::before,
  .entry::before {
    content: '';
    position: absolute;
    left: 0;
    top: 6px;
    bottom: 6px;
    width: 2px;
    border-radius: 2px;
    background: transparent;
    transition: background-color 120ms ease;
  }
  nav a:hover,
  .entry:hover {
    background: var(--rail-hover);
    color: var(--ink);
  }
  nav a:hover :global(svg),
  .entry:hover :global(svg) {
    color: var(--ink-2);
  }
  nav a.active,
  .entry.active {
    color: var(--navy);
  }
  nav a.active :global(svg),
  .entry.active :global(svg) {
    color: var(--navy);
  }
  nav a.active::before,
  .entry.active::before {
    background: var(--navy);
  }
  nav a:focus-visible,
  .burger:focus-visible,
  .entry:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }

  .label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* Live badge on Streams: how many streams are off air. */
  .badge {
    margin-left: auto;
    min-width: 18px;
    height: 18px;
    padding: 0 6px;
    box-sizing: border-box;
    border-radius: 9px;
    background: var(--alarm-tint);
    color: var(--alarm);
    font-size: var(--t-small);
    font-weight: 600;
    line-height: 18px;
    text-align: center;
    font-variant-numeric: tabular-nums;
  }
  .ext {
    margin-left: auto;
    flex: none;
  }

  /* The user: avatar with initials, name and role word. */
  .userbox {
    position: relative;
  }
  .userbox .entry {
    height: 48px;
    padding-left: calc(var(--icon-x) - 4px);
  }
  .avatar {
    flex: none;
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border-radius: 50%;
    background: var(--navy-tint);
    color: var(--navy);
    font-size: var(--t-small);
    font-weight: 600;
    letter-spacing: 0.02em;
    text-transform: uppercase;
  }
  .who-row {
    display: flex;
    flex-direction: column;
    min-width: 0;
    line-height: 1.25;
  }
  .who-row .nm {
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--ink);
    font-size: var(--t-body);
  }
  .who-row .rl {
    color: var(--ink-3);
    font-size: var(--t-small);
    font-weight: 400;
  }

  /* Collapsed: icons only, the labels are tooltips beside the row. */
  .rail:not(.wide) nav a,
  .rail:not(.wide) .entry {
    padding: 0;
    justify-content: center;
  }
  .rail:not(.wide) .userbox .entry {
    padding: 0;
  }
  .rail:not(.wide) .label {
    position: absolute;
    left: calc(100% + var(--s-2));
    top: 50%;
    transform: translateY(-50%);
    z-index: 60;
    padding: 4px 9px;
    border-radius: var(--r-control);
    background: var(--ink);
    color: var(--paper);
    font-size: var(--t-meta);
    font-weight: 500;
    opacity: 0;
    pointer-events: none;
    transition: opacity 100ms;
    overflow: visible;
  }
  .rail:not(.wide) .who-row .nm {
    color: inherit;
    font-size: inherit;
  }
  .rail:not(.wide) .who-row .rl {
    color: var(--video-muted);
  }
  .rail:not(.wide) a:hover .label,
  .rail:not(.wide) a:focus-visible .label,
  .rail:not(.wide) .entry:hover .label,
  .rail:not(.wide) .entry:focus-visible .label {
    opacity: 1;
  }
  /* In the collapsed rail the badge becomes a small dot on the icon. */
  .rail:not(.wide) .badge {
    position: absolute;
    top: 7px;
    left: calc(50% + 4px);
    min-width: 0;
    width: 8px;
    height: 8px;
    padding: 0;
    background: var(--alarm);
    border: 2px solid var(--paper);
    box-sizing: content-box;
    font-size: 0;
  }
  .rail:not(.wide) .ext {
    display: none;
  }

  .pop {
    position: absolute;
    left: calc(100% + var(--s-2));
    bottom: 0;
    z-index: 70;
    min-width: 220px;
    padding: var(--s-1);
    display: flex;
    flex-direction: column;
    background: var(--paper);
    color: var(--ink);
    border: 1px solid var(--line);
    border-radius: var(--r-dialog);
    box-shadow: var(--shadow-float);
  }
  .rail.wide .pop {
    left: var(--s-2);
    right: var(--s-2);
    bottom: calc(100% + var(--s-1));
    min-width: 0;
  }
  .pop .who {
    padding: var(--s-2) 10px;
    border-bottom: 1px solid var(--line);
    margin-bottom: var(--s-1);
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .pop .who strong {
    color: var(--ink);
  }
  .role {
    font-size: var(--t-small);
  }
  .pop button {
    all: unset;
    display: flex;
    align-items: center;
    gap: var(--s-2);
    padding: var(--s-2) 10px;
    border-radius: var(--r-control);
    cursor: pointer;
    font-size: var(--t-body);
  }
  .pop button:hover,
  .pop button:focus-visible {
    background: var(--frame-bg);
  }
  .scrim {
    display: none;
  }

  /* Phone: a drawer over the page, always with labels. */
  @media (max-width: 760px) {
    .rail {
      position: fixed;
      left: 0;
      top: 0;
      bottom: 0;
      width: var(--rail-w-wide);
      min-width: var(--rail-w-wide);
      transform: translateX(-100%);
      transition: transform 160ms var(--ease-out);
    }
    .rail.open {
      transform: none;
      box-shadow: var(--shadow-float);
    }
    .top {
      padding-top: 0;
      height: 56px;
    }
    .rail:not(.wide) .brand {
      display: flex;
    }
    .rail:not(.wide) .label {
      position: static;
      transform: none;
      opacity: 1;
      background: transparent;
      color: inherit;
      padding: 0;
      pointer-events: auto;
    }
    .rail:not(.wide) nav a,
    .rail:not(.wide) .entry {
      justify-content: flex-start;
      padding: 0 var(--s-3) 0 var(--icon-x);
    }
    .rail:not(.wide) .userbox .entry {
      padding-left: calc(var(--icon-x) - 4px);
    }
    .rail:not(.wide) .who-row .nm {
      color: var(--ink);
      font-size: var(--t-body);
    }
    .rail:not(.wide) .who-row .rl {
      color: var(--ink-3);
    }
    .rail:not(.wide) .badge {
      position: static;
      width: auto;
      min-width: 18px;
      height: 18px;
      padding: 0 6px;
      border: 0;
      box-sizing: border-box;
      background: var(--alarm-tint);
      font-size: var(--t-small);
    }
    .rail:not(.wide) .ext {
      display: block;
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
      background: var(--scrim);
    }
  }
</style>
