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
    gap: var(--s-1);
  }
  a {
    position: relative;
    display: inline-flex;
    align-items: center;
    gap: 7px;
    padding: 10px var(--s-3) 12px;
    color: var(--ink-2);
    font-size: var(--t-body);
    font-weight: 500;
    text-decoration: none;
    white-space: nowrap;
    transition: color 120ms ease;
  }
  a:hover {
    color: var(--ink);
  }
  a.active {
    color: var(--navy);
    font-weight: 600;
  }
  a.active::after {
    content: '';
    position: absolute;
    left: var(--s-3);
    right: var(--s-3);
    bottom: 0;
    height: 2px;
    background: var(--navy);
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--warn);
  }
  .n {
    font-size: var(--t-meta);
    font-weight: 500;
    padding: 0 6px;
    border-radius: 4px;
    background: var(--frame-bg);
    color: var(--ink-2);
    line-height: 18px;
  }
  .n.bad {
    background: var(--alarm-tint);
    color: var(--alarm);
    font-weight: 600;
  }
</style>
