<script lang="ts">
  // Settings: a vertical list of sections on the left, one view on the right (plan 3.3). A view
  // is the form of its section (drawn from the config schema) with, above it, the live blocks
  // that belong to the same subject: the users of Access, the softcam state of DVB & CAS, the
  // host card of System. "Backup & history" holds pages of its own, one tab each; "Optimize" is one page of host checks.
  import { auth } from '../lib/auth.svelte';
  import { live } from '../lib/live.svelte';
  import { settingsLinks, subViews } from '../lib/nav';
  import { router, settingsHref } from '../lib/router.svelte';
  import { sectionOf } from '../lib/settings';
  import { settingsGuard } from '../lib/settingsguard.svelte';
  import { scrollfade } from '../lib/scrollfade';
  import Embedded from '../lib/components/Embedded.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import CasSystems from './CasSystems.svelte';
  import AlertRules from '../lib/components/AlertRules.svelte';
  import DrmProviders from '../lib/components/DrmProviders.svelte';
  import TlsBlock from '../lib/components/TlsBlock.svelte';
  import ApiTokens from './ApiTokens.svelte';
  import ViewerTokens from './ViewerTokens.svelte';
  import SecretRotation from './cluster/SecretRotation.svelte';
  import Softcams from './Softcams.svelte';
  import System from './System.svelte';
  import Optimize from './Optimize.svelte';
  import Config from './Config.svelte';
  import EpgSettings from './EpgSettings.svelte';

  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster);
  const section = $derived(sectionOf(router.settingsSection) ?? sectionOf('general')!);
  const links = $derived(settingsLinks(section.key, auth.canAdmin));
  const views = $derived(subViews(section, auth.canAdmin));
  /**
   * The sub-view on screen: the one in the address. An address that names none opens the first one
   * this person may see; one that names a page they may not see still opens it (it says so itself).
   */
  const sub = $derived(router.settingsSub ?? views[0]?.key ?? null);

  /** The page of one guide source, and Transcoding profiles (title with its New profile action), draw their own header. */
  const ownHeader = $derived((section.view === 'epg' && !!sub && sub.startsWith('sources/')) || section.key === 'transcoding');

  function leave(event: MouseEvent) {
    if (!settingsGuard.leave()) event.preventDefault();
  }

  const lazy = {
    form: () => import('./SettingsForm.svelte'),
    users: () => import('./Users.svelte'),
    versions: () => import('./ConfigHistory.svelte'),
    audit: () => import('./AuditLog.svelte'),
    profiles: () => import('./ProfilesSettings.svelte'),
  };

  // The section list stays where it is while the view scrolls: it sticks at the place it starts
  // (right under the sticky page header), so it does not first travel with the page and then stop.
  let subNav = $state<HTMLElement>();
  $effect(() => {
    const nav = subNav;
    if (!nav) return;
    const place = () => {
      if (window.scrollY > 0) return;
      const top = `${Math.max(0, Math.round(nav.getBoundingClientRect().top))}px`;
      nav.style.top = top;
      // Section titles stick at the same height as the section list, under the page header.
      nav.parentElement?.style.setProperty('--fs-sticky-top', top);
    };
    place();
    window.addEventListener('resize', place);
    return () => window.removeEventListener('resize', place);
  });
</script>

<!-- The title and the live numbers stay in view while a view scrolls, like the section list. -->
<div class="phead">
  <PageHeader title="Settings" />
</div>

<div class="settings" class:stale={live.stale}>
  <nav class="sub hscroll" aria-label="Settings sections" use:scrollfade bind:this={subNav}>
    {#each links as link (link.key)}
      <a href={link.href} class:active={link.active} aria-current={link.active ? 'page' : undefined} onclick={leave}>{link.label}</a>
    {/each}
  </nav>

  <div class="view">
    <header class="vhead" class:hidden={ownHeader}>
      <div>
        <h2>{section.title}</h2>
        <p>{section.context}</p>
      </div>
    </header>

    <Embedded>
      {#key section.key}
        {#each section.blocks ?? [] as block (block)}
          {#if block === 'alertrules'}
            <AlertRules />
          {:else if block === 'users'}
            {#if auth.canAdmin}
              {#await lazy.users() then page}
                <page.default />
              {/await}
            {/if}
          {:else if block === 'tokens'}
            {#if auth.canAdmin}<ApiTokens />{/if}
          {:else if block === 'viewer-tokens'}
            {#if auth.canAdmin}<ViewerTokens />{/if}
          {:else if block === 'cluster'}
            {#if clustered}<SecretRotation />{/if}
          {:else if block === 'cas-live'}
            <section class="block" aria-label="Live state of softcams and CA systems">
              <Softcams />
              <CasSystems />
            </section>
          {:else if block === 'drm'}
            <DrmProviders />
          {:else if block === 'tls'}
            <TlsBlock />
          {:else if block === 'host'}
            <System />
          {:else if block === 'link'}
            <p class="nodes-note" data-nodes-note>
              Servers that read from this one, servers this one reads from, mirror rules and the nodes of a cluster are on the
              <a href="#/nodes" onclick={leave}>Nodes</a> page. What is set here is this server's own link: its name, its address and SRT.
            </p>
          {/if}
        {/each}

        {#if section.view === 'epg'}
          {#key sub}
            <EpgSettings {section} {sub} />
          {/key}
        {:else if section.kind === 'form'}
          {#await lazy.form()}
            <div class="loading" aria-busy="true">Loading the settings.</div>
          {:then form}
            <form.default {section} />
          {/await}
        {:else if section.key === 'transcoding'}
          {#await lazy.profiles() then page}<page.default />{/await}
        {:else if section.key === 'optimize'}
          <Optimize />
        {:else if section.key === 'tls'}
          <!-- The TLS block above is the whole view. -->
        {:else}
          <Tabs items={views} current={sub ?? ''} href={(key) => settingsHref(section.key, key)} label="Backup and history sections" />
          {#key sub}
            {#if sub === 'versions'}
              {#await lazy.versions() then page}<page.default />{/await}
            {:else if sub === 'audit'}
              {#await lazy.audit() then page}<page.default />{/await}
            {:else}
              <Config />
            {/if}
          {/key}
        {/if}
      {/key}
    </Embedded>
  </div>
</div>

<style>
  .nodes-note {
    margin: 0;
    color: var(--muted);
    font-size: var(--t-small);
  }
  .phead {
    position: sticky;
    top: 0;
    /* Above every field, hint and section title that scrolls under it. */
    z-index: 30;
    background: var(--paper);
  }
  .settings {
    display: grid;
    grid-template-columns: 200px minmax(0, 1fr);
    gap: var(--s-6);
    align-items: start;
    /* Short views must not spread the rows (the section list, then the view) over the page height. */
    align-content: start;
    padding: var(--s-5) var(--s-5) 0;
    flex: 1;
  }
  .settings.stale {
    opacity: 0.85;
  }
  .sub {
    position: sticky;
    top: var(--s-5);
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  /* The section list: plain links; the open section has a navy bar on its left and navy text. */
  .sub a {
    position: relative;
    display: block;
    padding: 7px 12px;
    border-radius: 0;
    color: var(--ink-2);
    font-size: var(--t-body);
    font-weight: 500;
    text-decoration: none;
    white-space: nowrap;
    outline: none;
    transition: color 120ms ease;
  }
  .sub a::before {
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
  .sub a:hover {
    color: var(--ink);
  }
  .sub a:hover::before {
    background: var(--line);
  }
  .sub a.active {
    color: var(--navy);
    font-weight: 600;
  }
  .sub a.active::before {
    background: var(--navy);
  }
  /* Keyboard focus only: a quiet ring, not the outline a mouse click leaves behind. */
  .sub a:focus-visible {
    box-shadow: 0 0 0 2px var(--navy-tint);
    border-radius: var(--r-control);
  }
  .view {
    min-width: 0;
    max-width: 1100px;
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .vhead {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--s-4);
  }
  .vhead.hidden {
    display: none;
  }
  .vhead h2 {
    font-size: var(--t-figure);
    line-height: 24px;
    font-weight: 600;
  }
  .vhead p {
    margin: 2px 0 0;
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .block {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .loading {
    color: var(--ink-2);
  }
  /* Embedded pages bring their own page padding; inside a view the view has it already. */
  .view :global(.pg) {
    padding: 0;
  }

  @media (max-width: 900px) {
    .settings {
      grid-template-columns: minmax(0, 1fr);
      gap: var(--s-4);
      padding: var(--s-4) var(--s-4) 0;
    }
    .sub {
      position: static;
      flex-direction: row;
      gap: var(--s-1);
      box-shadow: inset 0 -1px 0 var(--line);
    }
    .sub a {
      border-radius: var(--r-control) var(--r-control) 0 0;
    }
    /* In a row the bar of the open section sits under it, like the other tabs. */
    .sub a::before {
      display: none;
    }
    .sub a.active {
      box-shadow: inset 0 -2px 0 var(--navy);
    }
  }
</style>
