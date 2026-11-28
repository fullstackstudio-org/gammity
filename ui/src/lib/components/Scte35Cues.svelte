<script lang="ts">
  // The latest SCTE-35 cues of the outgoing stream (Analysis tab), newest first.
  import type { StreamEventInfo } from '../api-types';
  import { dateTime, int } from '../format';
  import { Scte35State, cueLabel, seconds } from '../scte35.svelte';

  let { streamId, events }: { streamId: string; events: StreamEventInfo[] } = $props();

  // svelte-ignore state_referenced_locally
  const st = new Scte35State(streamId);
  $effect(() => st.start());
  $effect(() => st.follow(events));

  const cues = $derived(st.data?.cues ?? []);
  const counts = $derived(Object.entries(st.data?.counts ?? {}));
</script>

<section class="panel cues" aria-label="SCTE-35 cues">
  <div class="panel-head">
    <span>SCTE-35 cues</span>
    {#if counts.length > 0}
      <span class="t-small num">
        {#each counts as [command, n], i (command)}{i > 0 ? ', ' : ''}{command} {int(n)}{/each}
      </span>
    {/if}
  </div>
  {#if st.failure}
    <p class="t-small bad pad">Could not load the cues: {st.failure}</p>
  {:else if cues.length === 0}
    <p class="t-small muted pad">No ad cues in the outgoing stream yet.</p>
  {:else}
    <div class="hscroll">
      <table class="tbl">
        <thead>
          <tr>
            <th>Time</th>
            <th>Cue</th>
            <th>Command</th>
            <th class="r">Event</th>
            <th class="r">Duration</th>
            <th class="r">PTS</th>
            <th>PID</th>
            <th>Segmentation</th>
          </tr>
        </thead>
        <tbody>
          {#each cues as c (c.seq)}
            <tr>
              <td class="num">{dateTime(c.at_ms)}</td>
              <td><span class="tag" class:out={c.kind === 'out'} class:in={c.kind === 'in'}>{cueLabel(c)}</span></td>
              <td class="mono">{c.command}{c.encrypted ? ' (encrypted)' : ''}</td>
              <td class="r num">{c.event_id ?? '-'}</td>
              <td class="r num">{c.duration_ms != null ? seconds(c.duration_ms) : '-'}</td>
              <td class="r num" title={c.pts_adjustment ? `pts_adjustment ${c.pts_adjustment}` : undefined}>
                {c.pts ?? (c.immediate ? 'immediate' : '-')}
              </td>
              <td class="num">{c.pid}</td>
              <td>
                {#each c.segmentations as s, i (i)}
                  <div>
                    {s.type_name} <span class="num muted">0x{s.type_id.toString(16).padStart(2, '0').toUpperCase()}</span>
                    {#if s.upid}<span class="t-small">{s.upid_type_name}: <span class="mono">{s.upid}</span></span>{/if}
                  </div>
                {:else}
                  <span class="muted">-</span>
                {/each}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</section>

<style>
  .cues {
    margin-top: 16px;
  }
  .pad {
    padding: 12px 16px;
  }
  .tag.out {
    color: var(--caution);
  }
  .tag.in {
    color: var(--ok, inherit);
  }
</style>
