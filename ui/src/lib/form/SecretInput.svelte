<script lang="ts">
  // A secret value. The server shows stored secrets as "***" and keeps them when that
  // placeholder is sent back, so an unchanged secret shows as dots and a "Change" button.
  let {
    value = $bindable(),
    id,
    label,
    invalid = false,
    describedby,
    disabled = false,
  }: {
    value: string | undefined;
    id: string;
    label: string;
    invalid?: boolean;
    describedby?: string;
    disabled?: boolean;
  } = $props();

  const KEPT = '***';
  let changing = $state(false);
  let reveal = $state(false);
  const kept = $derived(value === KEPT && !changing);
</script>

{#if kept}
  <div class="kept field">
    <span class="dots" aria-hidden="true">•••••••</span>
    <span class="t-small" id="{id}-kept">Stored. Kept unless you change it.</span>
    <button
      type="button"
      class="btn small"
      {disabled}
      onclick={() => {
        changing = true;
        value = '';
      }}
      aria-describedby="{id}-kept"
      aria-label="Change {label}">Change</button
    >
  </div>
{:else}
  <div class="row">
    <input
      {id}
      class="field grow"
      type={reveal ? 'text' : 'password'}
      autocomplete="off"
      spellcheck="false"
      placeholder={'Value or ${env:NAME}'}
      aria-describedby={describedby}
      aria-invalid={invalid}
      {disabled}
      bind:value
    />
    <button type="button" class="btn small" onclick={() => (reveal = !reveal)} aria-pressed={reveal}>{reveal ? 'Hide' : 'Show'}</button>
  </div>
{/if}

<style>
  .kept,
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .kept {
    min-height: 32px;
    padding: 2px 8px 2px 10px;
    background: var(--sunk);
  }
  .dots {
    letter-spacing: 1px;
    font-size: var(--t-body);
  }
  .kept button {
    margin-left: auto;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
</style>
