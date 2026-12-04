<script lang="ts" module>
  import type { TestResponse } from '../../lib/api-types';

  /** The state of the test of an entry before it is saved. */
  export interface TestState {
    running: boolean;
    result: TestResponse | null;
    /** The test could not be run at all. */
    failure: string | null;
  }
</script>

<script lang="ts">
  // Step 4 of Add node, "Check": the name (generated, editable), one sentence that says what is
  // about to happen and, for a server that is written in the config (an upstream by hand, a managed
  // server), the result of testing it. Nothing is made or saved until the finish button.
  import { asksName, checkProblem, nodeId, sharingLines, suggestedName, summaryOf, testLine, writesEntry, type Context, type WizardForm } from '../../lib/nodewizard';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import '../../lib/drawer.css';

  let {
    form = $bindable(),
    ctx,
    test,
    error = null,
    insecureHint = false,
    onretest,
    onallowinsecure,
  }: {
    form: WizardForm;
    ctx: Context;
    test: TestState;
    /** What the finish action answered when it failed. */
    error?: string | null;
    /** The error is about allowing insecure pairing: offer to go to that switch. */
    insecureHint?: boolean;
    onretest: () => void;
    onallowinsecure: () => void;
  } = $props();

  const uid = $props.id();
  const problem = $derived(checkProblem(form, ctx));
  const label = $derived(form.relation === 'managed' ? 'Name' : 'Name here');
  const note = $derived(
    form.relation === 'managed'
      ? 'Shown in the server switcher and in the list.'
      : form.relation === 'neighbor'
        ? 'How the cluster names the new node.'
        : form.relation === 'downstream'
          ? 'How this server knows the other one.'
          : 'How this server calls the other one.',
  );
</script>

<div class="step">
  {#if asksName(form, ctx)}
    <div class="ld-field">
      <label class="ld-label" for="{uid}-name">{label}</label>
      <input id="{uid}-name" class="field mono" autocomplete="off" spellcheck="false" bind:value={form.name} placeholder={suggestedName(form, ctx)} aria-invalid={problem ? 'true' : undefined} />
      {#if problem && form.name.trim() !== ''}<p class="ld-err" role="alert">{problem}</p>{:else}<p class="ld-hint">{note} Left as it is, it is <span class="mono">{nodeId(form, ctx)}</span>.</p>{/if}
    </div>
  {/if}

  <p class="sum" data-summary>{summaryOf(form, ctx)}</p>
  {#each sharingLines(form, ctx, nodeId(form, ctx)) as line (line)}<p class="sum" data-sharing-line>{line}</p>{/each}

  {#if writesEntry(form)}
    <div class="test" role="status" aria-label="Test result" aria-busy={test.running}>
      {#if test.running}
        <StatusMark status="starting" label="Testing" />
      {:else if test.failure}
        <StatusMark status="error" label="Could not test" />
        <p class="ld-err">{test.failure}</p>
      {:else if test.result}
        <StatusMark status={test.result.ok ? 'onair' : 'error'} label={test.result.ok ? 'Works' : 'Does not work'} />
        <p class="ld-hint">{testLine(test.result.summary, test.result.latency_ms)}</p>
        {#if !test.result.ok}<p class="ld-hint">You can still save it and fix it later.</p>{/if}
      {/if}
      {#if !test.running}<button type="button" class="btn small" onclick={onretest}>Test again</button>{/if}
    </div>
  {/if}

  {#if error}
    <div class="ld-field">
      <p class="ld-err" role="alert">{error}</p>
      {#if insecureHint}
        <div class="ld-row"><button type="button" class="btn small" onclick={onallowinsecure}>Allow insecure pairing</button></div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .step {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .sum {
    margin: 0;
    line-height: 22px;
    color: var(--ink);
  }
  .test {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-2);
    padding: var(--s-3);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
  }
  .test p {
    margin: 0;
  }
</style>
