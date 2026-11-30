<script lang="ts">
  // The page header: the title (or a breadcrumb on detail pages) on the left and the status pill
  // on the right; under it the tabs of the section, with a square "+" for "new" on list pages.
  // Pages with tabs of their own pass `tabs`; the list pages of a section get the tabs of that
  // section by themselves (see lib/nav.ts); `plain` turns that off.
  import type { Snippet } from 'svelte';
  import { auth } from '../auth.svelte';
  import { configCategories, configTabs, statisticsTabs, streamsTabs, type NavTab } from '../nav';
  import { router } from '../router.svelte';
  import { servers } from '../servers.svelte';
  import { settingsGuard } from '../settingsguard.svelte';
  import { shell } from '../shell.svelte';
  import { scrollfade } from '../scrollfade';
  import Icon from './Icon.svelte';
  import ServerSwitcher from './ServerSwitcher.svelte';
  import StatusPill from './StatusPill.svelte';
  import UpdateNotice from './UpdateNotice.svelte';

  let {
    title,
    context,
    crumbs,
    lead,
    tabs,
    actions,
    add,
    plain = false,
  }: {
    title?: string;
    /** One quiet line next to the title that says what the page is for. */
    context?: string;
    /** Breadcrumb for a detail page: every item but the last is a link. */
    crumbs?: { label: string; href?: string }[];
    /** More under the title row: the id line and the buttons of a detail page. */
    lead?: Snippet;
    /** Tabs of the page itself; without them the tabs of the section show. */
    tabs?: Snippet;
    /** Controls on the left under the tabs. */
    actions?: Snippet;
    /** The square "+" left of the tabs: where a new entry of the list is made. */
    add?: { href: string; label: string };
    /** Do not add the tabs of the section. */
    plain?: boolean;
  } = $props();

  const auto = $derived.by((): { label: string; tabs: NavTab[]; guard?: boolean } | null => {
    if (tabs || plain) return null;
    switch (router.path) {
      case '/streams':
      case '/multiplexes':
        return { label: 'Streams sections', tabs: streamsTabs(router.path) };
      case '/overview':
      case '/sessions':
        return { label: 'Statistics sections', tabs: statisticsTabs(router.path, router.sessionsTab) };
      case '/settings':
        return { label: 'Config sections', tabs: configTabs(router.settingsSection, auth.canAdmin), guard: true };
      default:
        return null;
    }
  });
  const categories = $derived(router.path === '/settings' && !tabs && !plain ? configCategories(router.settingsSection, auth.canAdmin) : []);

  function leave(event: MouseEvent) {
    if (!settingsGuard.leave()) event.preventDefault();
  }
</script>

<header class="head">
  <div class="row1">
    <button type="button" class="menu" aria-label="Open the menu" onclick={() => (shell.drawer = true)}>
      <Icon name="list" size={20} />
    </button>
    <div class="titles">
      {#if crumbs}
        <h1 class="crumbs">
          {#each crumbs as crumb, i (i)}
            {#if i > 0}<span class="sep" aria-hidden="true">&rsaquo;</span>{/if}
            {#if crumb.href && i < crumbs.length - 1}
              <a href={crumb.href}>{crumb.label}</a>
            {:else}
              <span class:last={i === crumbs.length - 1}>{crumb.label}</span>
            {/if}
          {/each}
        </h1>
        {#if context}<span class="context">{context}</span>{/if}
      {:else}
        <h1>{title}</h1>
        {#if context}<span class="context">{context}</span>{/if}
      {/if}
    </div>
    <div class="right">
      <UpdateNotice />
      {#if servers.list.length > 0}<ServerSwitcher />{/if}
      <StatusPill />
    </div>
  </div>

  {#if lead}<div class="lead">{@render lead()}</div>{/if}

  {#if tabs || auto || add}
    <div class="row2">
      {#if add}
        <a class="add" href={add.href} aria-label={add.label} title={add.label}><Icon name="plus" size={18} /></a>
      {/if}
      {#if tabs}
        <div class="tabs hscroll" use:scrollfade>{@render tabs()}</div>
      {:else if auto}
        <div class="tabs hscroll" use:scrollfade>
          <nav class="navtabs" aria-label={auto.label}>
            {#each auto.tabs as tab (tab.key)}
              <a href={tab.href} class:active={tab.active} aria-current={tab.active ? 'page' : undefined} onclick={auto.guard ? leave : undefined}>{tab.label}</a>
            {/each}
          </nav>
        </div>
      {/if}
    </div>
  {/if}
  {#if categories.length > 1}
    <nav class="cats" aria-label="Settings categories">
      {#each categories as c (c.key)}
        <a href={c.href} class:active={c.active} aria-current={c.active ? 'page' : undefined} onclick={leave}>{c.label}</a>
      {/each}
    </nav>
  {/if}
  {#if actions}
    <div class="actions">{@render actions()}</div>
  {/if}
</header>

<style>
  .head {
    padding: 14px 24px 0;
    background: var(--surface);
  }
  .row1 {
    display: flex;
    align-items: center;
    gap: 12px 20px;
    min-height: 40px;
  }
  .titles {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px 14px;
  }
  .right {
    display: flex;
    align-items: center;
    gap: 12px;
    margin-left: auto;
    min-width: 0;
    flex: none;
  }
  h1 {
    font-size: 20px;
    font-weight: 650;
    line-height: 1.25;
    letter-spacing: -0.012em;
    color: var(--accent);
  }
  .crumbs {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px 8px;
  }
  .crumbs a {
    color: var(--muted);
    text-decoration: none;
  }
  .crumbs a:hover {
    color: var(--accent);
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .crumbs .last {
    color: var(--accent);
  }
  .sep {
    color: var(--idle);
    font-weight: 400;
  }
  .context {
    color: var(--muted);
    font-size: 13px;
  }
  .menu {
    display: none;
    place-items: center;
    width: 36px;
    height: 36px;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--surface);
    color: var(--ink);
    cursor: pointer;
  }
  .row2 {
    display: flex;
    align-items: flex-end;
    gap: 14px;
    margin-top: 12px;
    box-shadow: inset 0 -1px 0 var(--line);
  }
  .add {
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    margin-bottom: 6px;
    border-radius: var(--radius);
    background: var(--accent);
    color: var(--on-accent);
    flex: none;
  }
  .add:hover {
    background: var(--accent-strong);
  }
  .tabs {
    display: flex;
    min-width: 0;
    flex: 1;
  }
  .navtabs {
    display: flex;
    gap: 4px;
  }
  .navtabs a {
    position: relative;
    display: inline-flex;
    align-items: center;
    padding: 10px 12px 12px;
    color: var(--muted);
    font-size: 14px;
    font-weight: 500;
    text-decoration: none;
    white-space: nowrap;
  }
  .navtabs a:hover {
    color: var(--ink);
  }
  .navtabs a.active {
    color: var(--accent);
  }
  .navtabs a.active::after {
    content: '';
    position: absolute;
    left: 12px;
    right: 12px;
    bottom: 0;
    height: 3px;
    border-radius: 3px 3px 0 0;
    background: var(--accent);
  }
  .navtabs a.active {
    font-weight: 600;
  }
  .cats {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    padding: 12px 0 2px;
  }
  .cats a {
    padding: 4px 12px;
    border: 1px solid var(--line);
    border-radius: 999px;
    color: var(--ink);
    font-size: 13px;
    text-decoration: none;
  }
  .cats a:hover {
    background: var(--surface-2);
  }
  .cats a.active {
    border-color: var(--accent);
    background: var(--accent);
    color: var(--on-accent);
    font-weight: 600;
  }
  .actions {
    padding: 14px 0 2px;
  }
  .lead {
    margin-top: 6px;
  }
  @media (max-width: 760px) {
    .head {
      padding: 12px 14px 0;
    }
    .menu {
      display: grid;
    }
    .right {
      flex-wrap: wrap;
      justify-content: flex-end;
    }
    .row1 {
      flex-wrap: wrap;
    }
  }
</style>
