<script lang="ts">
  // Save buttons for anything that connects outward (softcam, EPG source, access backend, link
  // peer, exporter, network input): a secondary "Save" and a primary "Save & test", which saves
  // and then runs the test and shows its TestResult. Without a test handler (no test exists, or
  // the server answered 404 to it) only "Save" shows and it is the primary button.
  let {
    onsave,
    ontest,
    busy = false,
    testing = false,
    disabled = false,
    saveLabel = 'Save',
    testLabel = 'Save & test',
  }: {
    onsave: () => void;
    /** Saves, then tests. Leave out when there is nothing to test. */
    ontest?: () => void;
    busy?: boolean;
    testing?: boolean;
    disabled?: boolean;
    saveLabel?: string;
    testLabel?: string;
  } = $props();
</script>

<div class="buttons">
  <button type="button" class="btn" class:primary={!ontest} disabled={disabled || busy || testing} onclick={onsave}>
    {busy && !testing ? 'Saving' : saveLabel}
  </button>
  {#if ontest}
    <button type="button" class="btn primary" disabled={disabled || busy || testing} onclick={ontest}>
      {testing ? 'Testing' : testLabel}
    </button>
  {/if}
</div>

<style>
  .buttons {
    display: inline-flex;
    gap: var(--s-2);
  }
</style>
