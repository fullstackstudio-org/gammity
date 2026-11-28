<script lang="ts">
  // "Ad break now" and "Return now" on the Overview tab of a stream with
  // processing.scte35.insert: inserts an SCTE-35 splice_insert out (with the planned duration)
  // or in at the current picture. Both ask for confirmation first.
  import type { StreamEventInfo } from '../api-types';
  import { Scte35State } from '../scte35.svelte';
  import ConfirmButton from './ConfirmButton.svelte';

  let { streamId, events }: { streamId: string; events: StreamEventInfo[] } = $props();

  // svelte-ignore state_referenced_locally
  const st = new Scte35State(streamId);
  $effect(() => st.start());
  $effect(() => st.follow(events));

  let duration = $state(30);
  const insert = $derived(st.data?.insert ?? null);
  const valid = $derived(Number.isFinite(duration) && duration > 0 && duration <= 86_400);
  const last = $derived((st.data?.cues ?? []).find((c) => c.kind === 'out' || c.kind === 'in') ?? null);
</script>

{#if insert}
  <section class="panel adbreak" aria-label="Ad break">
    <div class="panel-head">
      <span>Ad break</span>
      <span class="t-small num">SCTE-35 on PID {insert.pid}{insert.ready ? '' : ', waiting for the stream'}</span>
    </div>
    <div class="row">
      <label class="dur">
        <span class="t-label">Duration (s)</span>
        <input class="field num" type="number" min="1" max="86400" step="1" bind:value={duration} aria-label="Ad break duration in seconds" />
      </label>
      <ConfirmButton
        label="Ad break now"
        confirmText={`Start a ${duration} s ad break?`}
        busy={st.busy}
        disabled={!insert.ready || !valid}
        title={insert.ready ? 'Insert an SCTE-35 out cue at the current picture' : 'The stream does not carry the SCTE-35 PID yet'}
        onconfirm={() => void st.insert({ type: 'out', duration_s: duration })}
      />
      <ConfirmButton
        label="Return now"
        confirmText="Return to the programme?"
        busy={st.busy}
        disabled={!insert.ready}
        title="Insert an SCTE-35 in cue at the current picture"
        onconfirm={() => void st.insert({ type: 'in' })}
      />
      {#if last}
        <span class="t-small last">Last cue: {last.kind === 'out' ? 'out' : 'in'}{last.event_id != null ? `, event ${last.event_id}` : ''}</span>
      {/if}
    </div>
  </section>
{/if}

<style>
  .adbreak {
    margin-top: 16px;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 12px;
    padding: 12px 16px;
  }
  .dur {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .dur input {
    width: 7em;
  }
  .last {
    align-self: center;
  }
</style>
