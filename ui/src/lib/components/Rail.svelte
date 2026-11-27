<script lang="ts">
  // The deep cobalt icon rail: navigation on the left, expandable to show labels (remembered).
  import { routes, router } from '../router.svelte';
  import { live } from '../live.svelte';
  import { prefs } from '../prefs.svelte';
  import { theme } from '../theme.svelte';
  import Icon from './Icon.svelte';

  const errors = $derived(live.system?.streams_error ?? 0);
  const expanded = $derived(prefs.railExpanded);
</script>

<aside class="rail" class:expanded aria-label="Navigation">
  <a href="#/overview" class="brand" title="gammity" aria-label="gammity, go to the overview">
    <span class="mark" aria-hidden="true">g</span>
    {#if expanded}<span class="brand-name">gammity</span>{/if}
  </a>

  <nav aria-label="Main menu">
    {#each routes as route (route.path)}
      {@const active = router.path === route.path}
      <a
        href={'#' + route.path}
        class="item"
        class:active
        aria-current={active ? 'page' : undefined}
        title={expanded ? undefined : route.label}
      >
        <span class="icon">
          <Icon name={route.icon} />
          {#if route.path === '/streams' && errors > 0}
            <span class="badge" title="{errors} {errors === 1 ? 'stream' : 'streams'} with an error">{errors}</span>
          {/if}
        </span>
        {#if expanded}<span class="label">{route.label}</span>{:else}<span class="sr-only">{route.label}</span>{/if}
      </a>
    {/each}
  </nav>

  <div class="foot">
    <button
      type="button"
      class="item"
      onclick={() => theme.toggle()}
      title={theme.current === 'dark' ? 'Light theme' : 'Dark theme'}
      aria-label={theme.current === 'dark' ? 'Switch to the light theme' : 'Switch to the dark theme'}
    >
      <span class="icon"><Icon name={theme.current === 'dark' ? 'sun' : 'moon'} /></span>
      {#if expanded}<span class="label">{theme.current === 'dark' ? 'Light' : 'Dark'}</span>{/if}
    </button>
    <button
      type="button"
      class="item"
      onclick={() => prefs.toggleRail()}
      aria-expanded={expanded}
      title={expanded ? 'Collapse menu' : 'Expand menu'}
      aria-label={expanded ? 'Collapse menu' : 'Expand menu'}
    >
      <span class="icon"><Icon name={expanded ? 'left' : 'right'} /></span>
      {#if expanded}<span class="label">Collapse</span>{/if}
    </button>
  </div>
</aside>

<style>
  .rail {
    position: sticky;
    top: 0;
    z-index: 20;
    display: flex;
    flex-direction: column;
    gap: 6px;
    width: 64px;
    height: 100vh;
    padding: 12px 10px;
    background: var(--rail);
    color: var(--rail-ink);
    box-sizing: border-box;
  }
  .rail.expanded {
    width: 220px;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 10px;
    height: 44px;
    margin-bottom: 10px;
    padding-left: 2px;
    text-decoration: none;
    color: var(--rail-ink-strong);
  }
  .mark {
    display: grid;
    place-items: center;
    width: 40px;
    height: 40px;
    flex-shrink: 0;
    border-radius: 8px;
    background: var(--rail-ink-strong);
    color: var(--rail);
    font-family: var(--font-display);
    font-size: 28px;
    font-weight: 700;
    line-height: 1;
    padding-bottom: 3px;
    box-sizing: border-box;
  }
  .brand-name {
    font-family: var(--font-display);
    font-size: 22px;
    font-weight: 600;
    letter-spacing: 0.01em;
  }
  nav {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .foot {
    margin-top: auto;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .item {
    position: relative;
    display: flex;
    align-items: center;
    gap: 12px;
    height: 44px;
    padding: 0 10px;
    border: 0;
    border-radius: 8px;
    background: transparent;
    color: var(--rail-ink);
    font: inherit;
    font-size: 14.5px;
    font-weight: 500;
    text-decoration: none;
    cursor: pointer;
    box-sizing: border-box;
    width: 100%;
    text-align: left;
  }
  .item:hover {
    background: var(--rail-hover);
    color: var(--rail-ink-strong);
  }
  .item.active {
    background: var(--rail-active);
    color: var(--rail-ink-strong);
  }
  .item.active::before {
    content: '';
    position: absolute;
    left: -10px;
    top: 10px;
    bottom: 10px;
    width: 3px;
    border-radius: 0 3px 3px 0;
    background: var(--rail-ink-strong);
  }
  .item:focus-visible {
    outline: 2px solid var(--rail-ink-strong);
    outline-offset: -2px;
  }
  .icon {
    position: relative;
    display: grid;
    place-items: center;
    width: 24px;
    flex-shrink: 0;
  }
  .badge {
    position: absolute;
    top: -9px;
    right: -12px;
    min-width: 17px;
    height: 17px;
    padding: 0 4px;
    border-radius: 3px;
    background: var(--alarm);
    color: #fff;
    font-size: 11.5px;
    font-weight: 700;
    line-height: 17px;
    text-align: center;
    box-sizing: border-box;
    font-variant-numeric: tabular-nums;
  }
  .rail:not(.expanded) .badge {
    right: -10px;
  }
  @media (max-width: 760px) {
    .rail.expanded {
      width: 64px;
    }
    .rail.expanded .label,
    .rail.expanded .brand-name {
      display: none;
    }
  }
</style>
