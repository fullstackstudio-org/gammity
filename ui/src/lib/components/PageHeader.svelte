<script lang="ts">
  // The page header: the title (or a breadcrumb on detail pages) on the left and the status pill
  // on the right; under it the tabs of the section, with a square "+" for "new" on list pages.
  // Pages with tabs of their own pass `tabs`; the list pages of a section get the tabs of that
  // section by themselves (see lib/nav.ts); `plain` turns that off.
  //
  // Inside a Settings view (the shell sets the context `gammity:embedded`) the page is one block
  // of the view: the header then shrinks to a section heading with its actions, without the
  // status pill, the tabs or the menu button.
  import { getContext, type Snippet } from 'svelte';
  import { live } from '../live.svelte';
  import { sessionsTabs, streamsTabs, multiplexesTabShown, transcodersTabShown, type NavTab } from '../nav';
  import { router } from '../router.svelte';
  import { servers } from '../servers.svelte';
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
    /** One quiet line under the title that says what the page is for. */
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

  const embedded = getContext<boolean | undefined>('gammity:embedded') === true;

  const auto = $derived.by((): { label: string; tabs: NavTab[] } | null => {
    if (tabs || plain || embedded) return null;
    switch (router.path) {
      case '/streams':
      case '/multiplexes':
      case '/transcoders':
      case '/media':
      case '/provisioning':
        return { label: 'Streams sections', tabs: streamsTabs(router.path, transcodersTabShown(live.configRaw), multiplexesTabShown(live.configRaw)) };
      case '/sessions':
        return { label: 'Sessions sections', tabs: sessionsTabs(router.sessionsTab) };
      default:
        return null;
    }
  });
</script>

{#if embedded}
  <div class="ehead">
    <div class="etitles">
      <h2>{title}</h2>
      {#if context}<span class="context">{context}</span>{/if}
    </div>
    {#if actions}<div class="eactions">{@render actions()}</div>{/if}
  </div>
  {#if lead}<div class="lead">{@render lead()}</div>{/if}
{:else}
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
                <a href={tab.href} class:active={tab.active} aria-current={tab.active ? 'page' : undefined}>{tab.label}</a>
              {/each}
            </nav>
          </div>
        {/if}
      </div>
    {/if}
    {#if actions}
      <div class="actions">{@render actions()}</div>
    {/if}
  </header>
{/if}

<style>
  .head {
    padding: var(--s-5) var(--page-pad-x) 0;
    background: var(--paper);
  }
  .row1 {
    display: flex;
    align-items: center;
    gap: var(--s-3) var(--s-5);
    min-height: 40px;
  }
  .titles {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 2px;
  }
  .right {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    margin-left: auto;
    min-width: 0;
    flex: none;
  }
  h1 {
    font-size: var(--t-title);
    font-weight: 600;
    line-height: 28px;
    letter-spacing: -0.01em;
    color: var(--ink);
  }
  .crumbs {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px var(--s-2);
  }
  .crumbs a {
    color: var(--ink-2);
    text-decoration: none;
  }
  .crumbs a:hover {
    color: var(--navy);
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .crumbs .last {
    color: var(--ink);
  }
  .sep {
    color: var(--ink-3);
    font-weight: 400;
  }
  .context {
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .menu {
    display: none;
    place-items: center;
    width: 36px;
    height: 36px;
    border: 1px solid var(--line-strong);
    border-radius: var(--r-control);
    background: var(--paper);
    color: var(--ink);
    cursor: pointer;
  }
  .row2 {
    display: flex;
    align-items: flex-end;
    gap: var(--s-4);
    margin-top: var(--s-4);
    box-shadow: inset 0 -1px 0 var(--line);
  }
  .add {
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    margin-bottom: 6px;
    border-radius: var(--r-control);
    background: var(--navy);
    color: var(--on-navy);
    flex: none;
    transition: background-color 120ms ease;
  }
  .add:hover {
    background: var(--navy-hover);
  }
  .tabs {
    display: flex;
    min-width: 0;
    flex: 1;
  }
  .navtabs {
    display: flex;
    gap: var(--s-1);
  }
  .navtabs a {
    position: relative;
    display: inline-flex;
    align-items: center;
    padding: 10px var(--s-3) 12px;
    color: var(--ink-2);
    font-size: var(--t-body);
    font-weight: 500;
    text-decoration: none;
    white-space: nowrap;
    transition: color 120ms ease;
  }
  .navtabs a:hover {
    color: var(--ink);
  }
  .navtabs a.active {
    color: var(--navy);
    font-weight: 600;
  }
  .navtabs a.active::after {
    content: '';
    position: absolute;
    left: var(--s-3);
    right: var(--s-3);
    bottom: 0;
    height: 2px;
    background: var(--navy);
  }
  .actions {
    padding: var(--s-3) 0 2px;
  }
  .lead {
    margin-top: 6px;
  }

  /* Embedded in a Settings view: a section heading with its actions. */
  .ehead {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-4);
  }
  .etitles {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 2px;
  }
  h2 {
    font-size: var(--t-section);
    font-weight: 600;
    line-height: 22px;
  }
  .eactions {
    display: flex;
    gap: var(--s-2);
    align-items: center;
  }

  @media (max-width: 760px) {
    .head {
      padding: var(--s-3) var(--page-pad-x) 0;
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
