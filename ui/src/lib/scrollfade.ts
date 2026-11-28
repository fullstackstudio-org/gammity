// Svelte action for a horizontally scrolling bar (tabs): marks it with data-fade-l / data-fade-r
// while there is more to scroll to on that side, so the stylesheet can fade that edge.

export function scrollfade(node: HTMLElement) {
  const update = () => {
    node.dataset.fadeL = node.scrollLeft > 2 ? '1' : '0';
    node.dataset.fadeR = node.scrollLeft + node.clientWidth < node.scrollWidth - 2 ? '1' : '0';
  };
  update();
  node.addEventListener('scroll', update, { passive: true });
  const resize = new ResizeObserver(update);
  resize.observe(node);
  const mutate = new MutationObserver(update);
  mutate.observe(node, { childList: true, subtree: true, characterData: true });
  return {
    destroy() {
      node.removeEventListener('scroll', update);
      resize.disconnect();
      mutate.disconnect();
    },
  };
}
