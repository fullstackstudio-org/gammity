<script lang="ts">
  // The explicit mapping of audio tracks: which source track becomes which output track, and for
  // each one whether it is transcoded or copied from the source. Without entries every source
  // track is taken with the default audio.
  import type { Caps } from '../../transcode/caps';
  import Field from '../../form/Field.svelte';
  import AudioEditor from './AudioEditor.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    value = $bindable(),
    path,
    caps,
    disabled = false,
  }: {
    value: Obj[] | undefined;
    path: string;
    caps: Caps;
    disabled?: boolean;
  } = $props();

  const trackNode = { $ref: '#/$defs/AudioTrack' };
  const list = $derived(value ?? []);

  function add() {
    value = [...list, { index: list.length }];
  }
  function remove(i: number) {
    const next = list.filter((_, n) => n !== i);
    value = next.length > 0 ? next : undefined;
  }
</script>

<div class="tracks">
  <p class="t-small intro">Without a mapping every source audio track is taken with the default audio. Map tracks to pick them by position, language or PID, and to copy some of them from the source while others are transcoded.</p>
  {#each list as _, i (i)}
    <div class="track" role="group" aria-label="Audio track {i + 1}">
      <div class="head">
        <strong>Track {i + 1}</strong>
        {#if !disabled}<button type="button" class="btn small danger" onclick={() => remove(i)}>Remove</button>{/if}
      </div>
      <Field node={trackNode} bind:value={value![i]} path="{path}[{i}]" skip={['audio']} bare />
      <AudioEditor bind:value={value![i].audio} path="{path}[{i}].audio" label="Audio of this track" inheritable {caps} {disabled} />
    </div>
  {/each}
  {#if !disabled}<div><button type="button" class="btn" onclick={add}>Map an audio track</button></div>{/if}
</div>

<style>
  .tracks {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .intro {
    margin: 0;
    color: var(--muted);
  }
  .track {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 12px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--surface);
  }
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
</style>
