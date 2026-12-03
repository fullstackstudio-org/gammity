<script lang="ts">
  // A setting of a stream or transcoded stream that overrides its profile: a small marker with a
  // Reset that removes the override, so the setting follows the profile again.
  let { label = 'Overridden', disabled = false, onreset }: { label?: string; disabled?: boolean; onreset: () => void } = $props();
</script>

<span class="ovr" data-overridden>
  {label} · <button type="button" class="reset" {disabled} onclick={onreset}>Reset</button>
</span>

<style>
  .ovr {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 12px;
    color: var(--ink-3);
  }
  .reset {
    all: unset;
    cursor: pointer;
    color: var(--accent);
    text-decoration: underline;
  }
  .reset:disabled {
    cursor: default;
    color: var(--muted);
    text-decoration: none;
  }
  .reset:focus-visible {
    outline: 2px solid var(--accent);
  }
</style>
