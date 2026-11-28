<script lang="ts">
  // The Settings area: a category menu on the left (a select on narrow screens) and the page of
  // the chosen category next to it.
  import type { Snippet } from 'svelte';
  import { MENU, type SectionKey } from '../settings';
  import { settingsHref } from '../router.svelte';
  import { settingsGuard } from '../settingsguard.svelte';
  import { auth } from '../auth.svelte';

  let { current, children }: { current: SectionKey; children: Snippet } = $props();

  function go(event: MouseEvent) {
    if (!settingsGuard.leave()) event.preventDefault();
  }

  function pick(event: Event) {
    const select = event.currentTarget as HTMLSelectElement;
    if (!settingsGuard.leave()) {
      select.value = current;
      return;
    }
    window.location.hash = settingsHref(select.value as SectionKey);
  }
</script>

<div class="settings">
  <aside>
    <nav class="menu" aria-label="Settings categories">
      {#each MENU as group (group.title)}
        <div class="group">
          <h2>{group.title}</h2>
          {#each group.sections.filter((x) => !x.admin || auth.canAdmin) as section (section.key)}
            <a
              href={settingsHref(section.key)}
              class:active={current === section.key}
              aria-current={current === section.key ? 'page' : undefined}
              onclick={go}>{section.label}</a
            >
          {/each}
        </div>
      {/each}
    </nav>
    <div class="narrow">
      <label for="settings-pick">Settings category</label>
      <select id="settings-pick" class="field" value={current} onchange={pick}>
        {#each MENU as group (group.title)}
          <optgroup label={group.title}>
            {#each group.sections.filter((x) => !x.admin || auth.canAdmin) as section (section.key)}<option value={section.key}>{section.label}</option>{/each}
          </optgroup>
        {/each}
      </select>
    </div>
  </aside>
  <div class="content">{@render children()}</div>
</div>

<style>
  .settings {
    display: grid;
    grid-template-columns: 232px minmax(0, 1fr);
    align-items: start;
  }
  aside {
    position: sticky;
    top: 48px;
    align-self: start;
    max-height: calc(100vh - 48px);
    overflow-y: auto;
    padding: 24px 12px 24px 28px;
  }
  .group + .group {
    margin-top: 18px;
  }
  h2 {
    margin: 0 0 4px 10px;
    font-size: 13px;
    font-weight: 600;
    color: var(--muted);
  }
  .menu a {
    display: block;
    padding: 6px 10px;
    border-radius: 6px;
    color: var(--ink);
    font-size: 14.5px;
    text-decoration: none;
    border-left: 3px solid transparent;
  }
  .menu a:hover {
    background: var(--surface-2);
  }
  .menu a.active {
    background: var(--surface);
    border-left-color: var(--accent);
    color: var(--accent);
    font-weight: 600;
  }
  .narrow {
    display: none;
  }
  .content {
    min-width: 0;
  }
  @media (max-width: 860px) {
    .settings {
      display: block;
    }
    aside {
      position: static;
      max-height: none;
      padding: 16px 16px 0;
    }
    .menu {
      display: none;
    }
    .narrow {
      display: flex;
      flex-direction: column;
      gap: 4px;
    }
    .narrow label {
      font-size: 13px;
      color: var(--muted);
      font-weight: 500;
    }
  }
</style>
