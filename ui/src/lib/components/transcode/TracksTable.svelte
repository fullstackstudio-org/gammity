<script lang="ts">
  // The tracks of an inline transcode as one table: video tracks (renditions) and audio tracks,
  // each with where it comes from and what it becomes ("Copy", or the encode in one line). A row
  // opens its editor in a drawer; new tracks are added with the quiet buttons under the table.
  import type { FormContext } from '../../form/context.svelte';
  import type { SchemaModel } from '../../schema';
  import type { Caps } from '../../transcode/caps';
  import { copiesEverything } from '../../transcode/copy';
  import { audioOutput, audioSource, videoOutput } from '../../transcode/track';
  import { uniqueId } from '../../ids';
  import ConfirmButton from '../ConfirmButton.svelte';
  import Drawer from '../Drawer.svelte';
  import Icon from '../Icon.svelte';
  import Modal from '../Modal.svelte';
  import AudioTrackForm from './AudioTrackForm.svelte';
  import VideoTrackForm from './VideoTrackForm.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    entry,
    base,
    model,
    ctx,
    caps,
    hw,
    languages = [],
    disabled = false,
  }: {
    entry: Obj;
    base: string;
    model: SchemaModel;
    ctx: FormContext;
    caps: Caps;
    hw: string | undefined;
    /** Languages of the audio the input delivers now. */
    languages?: { value: string; detail?: string }[];
    disabled?: boolean;
  } = $props();

  const renditions = $derived<Obj[]>((entry.renditions as Obj[] | undefined) ?? []);
  const audioTracks = $derived<Obj[]>((entry.audio_tracks as Obj[] | undefined) ?? []);
  const allCopies = $derived(copiesEverything(entry));

  /** Which row's editor is open: `v3` is the fourth video track, `a0` the first audio track, `ad` the default audio. */
  let editing = $state<string | null>(null);
  let dialogOpen = $state(false);
  $effect(() => {
    if (!dialogOpen) editing = null;
  });
  function edit(key: string) {
    editing = key;
    dialogOpen = true;
  }
  const editIndex = $derived(editing ? Number(editing.slice(1)) : -1);

  function addVideo() {
    const list = [...renditions];
    const id = uniqueId('720p', list.map((r) => String(r.id)));
    list.push({ id, video: { codec: 'h264', width: 1280, height: 720, bitrate_kbps: 2800 } });
    entry.renditions = list;
    edit(`v${list.length - 1}`);
  }
  function addAudio() {
    const list = [...audioTracks];
    list.push({ index: list.length, audio: { codec: 'aac', bitrate_kbps: 128 } });
    entry.audio_tracks = list;
    edit(`a${list.length - 1}`);
  }
  function removeVideo(i: number) {
    entry.renditions = renditions.filter((_, n) => n !== i);
  }
  function removeAudio(i: number) {
    const next = audioTracks.filter((_, n) => n !== i);
    entry.audio_tracks = next.length > 0 ? next : undefined;
  }
  function moveVideo(i: number, by: -1 | 1) {
    const list = [...renditions];
    const j = i + by;
    if (j < 0 || j >= list.length) return;
    [list[i], list[j]] = [list[j], list[i]];
    entry.renditions = list;
  }

  // A row asks before it is removed.
  let removing = $state<{ kind: 'v' | 'a'; i: number; name: string } | null>(null);
  let removeOpen = $state(false);
  function ask(kind: 'v' | 'a', i: number, name: string) {
    removing = { kind, i, name };
    removeOpen = true;
  }
  function confirmRemove() {
    if (removing) (removing.kind === 'v' ? removeVideo : removeAudio)(removing.i);
    removeOpen = false;
  }

  /** A click on the row opens the editor; the buttons inside keep their own action. */
  function rowClick(e: MouseEvent, key: string) {
    if (disabled || (e.target as HTMLElement).closest('button, a, input, select')) return;
    edit(key);
  }

  const title = $derived(editing?.startsWith('v') ? 'Video track' : editing === 'ad' ? 'Audio of every track' : 'Audio track');
  const subtitle = $derived.by(() => {
    if (editing?.startsWith('v') && renditions[editIndex]) return videoOutput(renditions[editIndex]) ?? 'Copied from the source';
    if (editing === 'ad') return audioOutput(entry.audio) ?? 'Copied from the source';
    if (editing?.startsWith('a') && audioTracks[editIndex]) return audioOutput(audioTracks[editIndex].audio, entry.audio) ?? 'Copied from the source';
    return undefined;
  });
</script>

<div class="tracks">
  <table class="tbl" aria-label="Tracks">
    <thead>
      <tr>
        <th class="kind">Track</th>
        <th>Source</th>
        <th>Output</th>
        <th class="acts"><span class="sr">Actions</span></th>
      </tr>
    </thead>
    <tbody>
      {#each renditions as r, i (i)}
        {@const out = videoOutput(r)}
        <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
        <tr data-track="video" class:row={!disabled} onclick={(e) => rowClick(e, `v${i}`)}>
          <td class="kind"><span class="kw video">Video</span>{#if renditions.length > 1}<span class="t-meta"> {r.id}{i === 0 ? ', carried by the stream' : ''}</span>{/if}</td>
          <td class="t-meta">Source video</td>
          <td>{#if out}{out}{:else}<span class="copy">Copy</span>{/if}</td>
          <td class="acts">
            {#if !disabled}
              {#if renditions.length > 1}
                <button type="button" class="icon" aria-label="Move {r.id} up" disabled={i === 0} onclick={() => moveVideo(i, -1)}><Icon name="chevron-up" size={14} /></button>
                <button type="button" class="icon" aria-label="Move {r.id} down" disabled={i === renditions.length - 1} onclick={() => moveVideo(i, 1)}><Icon name="chevron-down" size={14} /></button>
              {/if}
              <button type="button" class="quiet" aria-label="Edit {r.id}" onclick={() => edit(`v${i}`)}>Edit</button>
              {#if renditions.length > 1}
                <button type="button" class="icon danger" aria-label="Remove {r.id}" onclick={() => ask('v', i, String(r.id))}><Icon name="trash" size={14} /></button>
              {/if}
            {/if}
          </td>
        </tr>
      {:else}
        <tr data-track="video">
          <td class="kind"><span class="kw video">Video</span></td>
          <td class="t-meta">Source video</td>
          <td><span class="copy">Copy</span></td>
          <td class="acts"></td>
        </tr>
      {/each}

      {#if audioTracks.length === 0}
        {@const out = audioOutput(entry.audio)}
        <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
        <tr data-track="audio" class:row={!disabled} onclick={(e) => rowClick(e, 'ad')}>
          <td class="kind"><span class="kw audio">Audio</span></td>
          <td class="t-meta">Every source audio track</td>
          <td>{#if out}{out}{:else}<span class="copy">Copy</span>{/if}</td>
          <td class="acts">{#if !disabled}<button type="button" class="quiet" aria-label="Edit the audio" onclick={() => edit('ad')}>Edit</button>{/if}</td>
        </tr>
      {:else}
        {#each audioTracks as t, i (i)}
          {@const out = audioOutput(t.audio, entry.audio)}
          <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
          <tr data-track="audio" class:row={!disabled} onclick={(e) => rowClick(e, `a${i}`)}>
            <td class="kind"><span class="kw audio">Audio</span>{#if t.out_language}<span class="t-meta"> {t.out_language}</span>{/if}</td>
            <td>{audioSource(t)}</td>
            <td>{#if out}{out}{:else}<span class="copy">Copy</span>{/if}</td>
            <td class="acts">
              {#if !disabled}
                <button type="button" class="quiet" aria-label="Edit audio track {i + 1}" onclick={() => edit(`a${i}`)}>Edit</button>
                <button type="button" class="icon danger" aria-label="Remove audio track {i + 1}" onclick={() => ask('a', i, `audio track ${i + 1}`)}><Icon name="trash" size={14} /></button>
              {/if}
            </td>
          </tr>
        {/each}
      {/if}
    </tbody>
  </table>

  {#if allCopies}
    <p class="t-small note">All tracks are copies: nothing is transcoded yet. Change a track to encode it.</p>
  {/if}

  {#if !disabled}
    <div class="add">
      <button type="button" class="btn" onclick={addVideo}><Icon name="plus" size={14} /> Add video track</button>
      <button type="button" class="btn" onclick={addAudio}><Icon name="plus" size={14} /> Add audio track</button>
    </div>
  {/if}
  <p class="t-meta">
    Audio tracks all go into the stream. With more than one video track, the first is what the stream carries and its HLS and DASH outputs offer all of them as an
    adaptive ladder.
  </p>
</div>

<Drawer {title} {subtitle} bind:open={dialogOpen} wide>
  {#if editing?.startsWith('v') && renditions[editIndex]}
    <VideoTrackForm
      bind:value={entry.renditions[editIndex]}
      path="{base}.renditions[{editIndex}]"
      {model}
      {ctx}
      {caps}
      {hw}
      siblings={renditions.filter((_, n) => n !== editIndex).map((r) => String(r.id))}
      {disabled}
    />
  {:else if editing === 'ad'}
    <AudioTrackForm bind:audio={entry.audio} path="{base}.audio" {model} {ctx} {caps} {languages} {disabled} />
  {:else if editing?.startsWith('a') && audioTracks[editIndex]}
    <AudioTrackForm
      track={entry.audio_tracks[editIndex]}
      bind:audio={entry.audio_tracks[editIndex].audio}
      path="{base}.audio_tracks[{editIndex}].audio"
      {model}
      {ctx}
      {caps}
      {languages}
      inheritable
      {disabled}
    />
  {/if}
  {#snippet footer()}
    {#if !disabled && editing && editing !== 'ad' && (editing.startsWith('a') || renditions.length > 1)}
      <span class="left">
        <ConfirmButton
          label="Remove track"
          confirmText="Remove this track?"
          danger
          small
          onconfirm={() => {
            if (editing?.startsWith('v')) removeVideo(editIndex);
            else removeAudio(editIndex);
            dialogOpen = false;
          }}
        />
      </span>
    {/if}
    <button type="button" class="btn primary" onclick={() => (dialogOpen = false)}>Done</button>
  {/snippet}
</Drawer>

<Modal title="Remove this track?" bind:open={removeOpen}>
  <p class="t-meta">{removing ? `The ${removing.name} is removed when you save the page.` : ''}</p>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (removeOpen = false)}>Cancel</button>
    <span class="sp"></span>
    <button type="button" class="btn danger solid" data-confirm-action onclick={confirmRemove}>Remove</button>
  {/snippet}
</Modal>

<style>
  .tracks {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .tbl {
    width: 100%;
    border-collapse: collapse;
  }
  .tbl th {
    text-align: left;
    font-weight: 500;
    color: var(--ink-3);
    font-size: var(--t-small);
    padding: var(--s-2) var(--s-3);
    border-bottom: 1px solid var(--line);
  }
  .tbl td {
    padding: var(--s-3);
    border-bottom: 1px solid var(--line);
    vertical-align: middle;
  }
  tr.row {
    cursor: pointer;
  }
  tr.row:hover {
    background: var(--sunk);
  }
  .kind {
    white-space: nowrap;
  }
  .kw {
    font-weight: 500;
  }
  .kw.video {
    color: var(--kind-video);
  }
  .kw.audio {
    color: var(--kind-audio);
  }
  .copy {
    color: var(--ink-3);
  }
  .acts {
    text-align: right;
    white-space: nowrap;
  }
  .acts > * + * {
    margin-left: var(--s-1);
  }
  .quiet {
    all: unset;
    cursor: pointer;
    padding: 2px 8px;
    border-radius: var(--r-control);
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--navy);
  }
  .quiet:hover {
    background: var(--sunk);
  }
  .quiet:focus-visible {
    outline: 2px solid var(--navy);
  }
  .icon {
    display: inline-grid;
    place-items: center;
    width: 28px;
    height: 28px;
    padding: 0;
    border: 0;
    border-radius: var(--r-control);
    background: none;
    color: var(--ink-3);
    cursor: pointer;
    vertical-align: middle;
  }
  .icon:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .icon:hover:not(:disabled) {
    background: var(--sunk);
    color: var(--ink);
  }
  .icon.danger:hover {
    color: var(--alarm);
  }
  .add {
    display: flex;
    gap: var(--s-2);
    flex-wrap: wrap;
  }
  .note {
    margin: 0;
    color: var(--ink-2);
  }
  p {
    margin: 0;
  }
  .left {
    margin-right: auto;
  }
  .sp {
    flex: 1;
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
</style>
