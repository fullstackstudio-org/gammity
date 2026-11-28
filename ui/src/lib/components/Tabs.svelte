<script lang="ts" generics="K extends string">
  // Tab links under the page title. Each tab is a link (a hash route), so tabs can be bookmarked.
  let {
    items,
    current,
    href,
    label = 'Tabs',
  }: {
    items: { key: K; label: string; count?: number; dirty?: boolean; problems?: number }[];
    current: K;
    href: (key: K) => string;
    label?: string;
  } = $props();
</script>

<nav class="tabs" aria-label={label}>
  {#each items as item (item.key)}
    <a href={href(item.key)} class:active={current === item.key} aria-current={current === item.key ? 'page' : undefined}>
      {item.label}
      {#if item.count !== undefined && item.count > 0}<span class="n num">{item.count}</span>{/if}
      {#if item.problems}<span class="n bad num" aria-label="{item.problems} problems">{item.problems}</span>{/if}
      {#if item.dirty}<span class="dot" role="img" aria-label="unsaved changes" title="Unsaved changes"></span>{/if}
    </a>
  {/each}
</nav>

<style>
  .tabs {
    display: flex;
    gap: 4px;
  }
  a {
    position: relative;
    display: inline-flex;
    align-items: center;
    gap: 7px;
    padding: 9px 14px 11px;
    color: var(--muted);
    font-size: 14.5px;
    font-weight: 500;
    text-decoration: none;
    white-space: nowrap;
  }
  a:hover {
    color: var(--ink);
  }
  a.active {
    color: var(--accent);
  }
  a.active::after {
    content: '';
    position: absolute;
    left: 8px;
    right: 8px;
    bottom: 0;
    height: 3px;
    border-radius: 3px 3px 0 0;
    background: var(--accent);
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--caution);
  }
  .n.bad {
    background: var(--alarm);
    color: var(--surface);
  }
  .n {
    font-size: 12px;
    font-weight: 600;
    padding: 0 6px;
    border-radius: 9px;
    background: color-mix(in srgb, var(--accent) 12%, var(--surface));
    color: var(--accent);
    line-height: 18px;
  }
</style>
