<script lang="ts">
  // The tracks of an inline transcode as one table: video tracks (renditions), audio tracks,
  // and how subtitles and data tracks are handled. Each row opens an editor in a dialog.
  import type { FormContext } from '../../form/context.svelte';
  import type { SchemaModel } from '../../schema';
  import type { Caps } from '../../transcode/caps';
  import { uniqueId } from '../../ids';
  import Icon from '../Icon.svelte';
  import Modal from '../Modal.svelte';
  import AudioEditor from './AudioEditor.svelte';
  import RenditionEditor from './RenditionEditor.svelte';
  import Segmented from './Segmented.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    entry,
    base,
    model,
    ctx,
    caps,
    hw,
    disabled = false,
  }: {
    entry: Obj;
    base: string;
    model: SchemaModel;
    ctx: FormContext;
    caps: Caps;
    hw: string | undefined;
    disabled?: boolean;
  } = $props();

  const renditions = $derived<Obj[]>((entry.renditions as Obj[] | undefined) ?? []);
  const audioTracks = $derived<Obj[]>((entry.audio_tracks as Obj[] | undefined) ?? []);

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

  function videoSummary(r: Obj): string {
    const v = r.video;
    if (v === 'copy' || v == null) return 'Copy';
    const size = v.width && v.height ? `${v.width}×${v.height}` : v.height ? `${v.height}p` : 'source size';
    const rate = v.bitrate_kbps ? ` · ${v.bitrate_kbps} kbit/s` : '';
    return `${String(v.codec ?? 'h264').toUpperCase()} · ${size}${rate}`;
  }
  function audioSummary(a: Obj | undefined, fallback: Obj | undefined): string {
    const p = a ?? fallback ?? {};
    if (p.codec === 'copy') return 'Copy';
    const ch = p.channels ? ` · ${p.channels} ch` : p.layout ? ` · ${p.layout}` : '';
    return `${String(p.codec ?? 'aac').toUpperCase()} · ${p.bitrate_kbps ?? 128} kbit/s${ch}`;
  }
  function audioSource(t: Obj): string {
    if (t.pid != null) return `PID ${t.pid}`;
    const parts: string[] = [];
    if (t.index != null) parts.push(`${ordinal(Number(t.index) + 1)} audio track`);
    if (t.language) parts.push(String(t.language));
    return parts.length > 0 ? parts.join(' · ') : 'Any audio track';
  }
  function ordinal(n: number): string {
    const s = ['th', 'st', 'nd', 'rd'];
    const v = n % 100;
    return `${n}${s[(v - 20) % 10] ?? s[v] ?? s[0]}`;
  }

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

  // Source selection of an audio track: by position, by language, or by PID.
  type SourceMode = 'index' | 'language' | 'pid';
  function sourceMode(t: Obj): SourceMode {
    return t.pid != null ? 'pid' : t.language && t.index == null ? 'language' : 'index';
  }
  function setSourceMode(t: Obj, m: SourceMode) {
    if (m === 'pid') {
      t.pid = t.pid ?? 256;
      delete t.index;
      delete t.language;
    } else if (m === 'language') {
      t.language = t.language ?? 'nld';
      delete t.index;
      delete t.pid;
    } else {
      t.index = t.index ?? 0;
      delete t.language;
      delete t.pid;
    }
  }
  const copyDrop = [
    { value: 'copy', label: 'Copy' },
    { value: 'drop', label: 'Drop' },
  ];
  const editIndex = $derived(editing ? Number(editing.slice(1)) : -1);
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
        <tr data-track="video">
          <td class="kind"><span class="chip video">Video</span> <span class="mono id">{r.id}</span>{#if i === 0 && renditions.length > 1}<span class="t-meta"> carried by the stream</span>{/if}</td>
          <td class="t-meta">Source video</td>
          <td>{videoSummary(r)}</td>
          <td class="acts">
            {#if !disabled}
              {#if renditions.length > 1}
                <button type="button" class="icon" aria-label="Move {r.id} up" disabled={i === 0} onclick={() => moveVideo(i, -1)}><Icon name="chevron-up" size={14} /></button>
              {/if}
              <button type="button" class="btn small" onclick={() => edit(`v${i}`)}>Edit</button>
              <button type="button" class="icon danger" aria-label="Remove {r.id}" onclick={() => removeVideo(i)}><Icon name="trash" size={14} /></button>
            {/if}
          </td>
        </tr>
      {:else}
        <tr data-track="video">
          <td class="kind"><span class="chip video">Video</span></td>
          <td class="t-meta">Source video</td>
          <td>Copy</td>
          <td class="acts"></td>
        </tr>
      {/each}

      {#if audioTracks.length === 0}
        <tr data-track="audio">
          <td class="kind"><span class="chip audio">Audio</span></td>
          <td class="t-meta">Every source audio track</td>
          <td>{audioSummary(entry.audio, undefined)}</td>
          <td class="acts">{#if !disabled}<button type="button" class="btn small" onclick={() => edit('ad')}>Edit</button>{/if}</td>
        </tr>
      {:else}
        {#each audioTracks as t, i (i)}
          <tr data-track="audio">
            <td class="kind"><span class="chip audio">Audio</span>{#if t.out_language}<span class="t-meta"> {t.out_language}</span>{/if}</td>
            <td>{audioSource(t)}</td>
            <td>{audioSummary(t.audio, entry.audio)}</td>
            <td class="acts">
              {#if !disabled}
                <button type="button" class="btn small" onclick={() => edit(`a${i}`)}>Edit</button>
                <button type="button" class="icon danger" aria-label="Remove audio track {i + 1}" onclick={() => removeAudio(i)}><Icon name="trash" size={14} /></button>
              {/if}
            </td>
          </tr>
        {/each}
      {/if}

      <tr data-track="subtitles">
        <td class="kind"><span class="chip data">Subtitles</span></td>
        <td class="t-meta">Teletext and DVB subtitles</td>
        <td colspan="2" class="segcell">
          <Segmented label="Subtitles" value={entry.subtitles ?? 'copy'} options={copyDrop} {disabled} onchange={(v) => (entry.subtitles = v === 'copy' ? undefined : v)} />
        </td>
      </tr>
      <tr data-track="data">
        <td class="kind"><span class="chip data">Data</span></td>
        <td class="t-meta">SCTE-35 and other data</td>
        <td colspan="2" class="segcell">
          <Segmented label="Data" value={entry.data ?? 'copy'} options={copyDrop} {disabled} onchange={(v) => (entry.data = v === 'copy' ? undefined : v)} />
        </td>
      </tr>
    </tbody>
  </table>

  {#if !disabled}
    <div class="add">
      <button type="button" class="btn primary" onclick={addVideo}><Icon name="plus" size={14} /> Add video track</button>
      <button type="button" class="btn primary" onclick={addAudio}><Icon name="plus" size={14} /> Add audio track</button>
    </div>
  {/if}
  <p class="t-meta note">
    Audio tracks all go into the stream. With more than one video track, the first is what the stream carries and its HLS and DASH outputs offer all of them as an
    adaptive ladder.
  </p>
</div>

<Modal
  title={editing?.startsWith('v') ? 'Video track' : editing === 'ad' ? 'Audio of every track' : 'Audio track'}
  bind:open={dialogOpen}
  wide
>
  {#if editing?.startsWith('v') && renditions[editIndex]}
    <RenditionEditor
      bind:value={entry.renditions[editIndex]}
      path="{base}.renditions[{editIndex}]"
      {model}
      {ctx}
      {caps}
      {hw}
      index={editIndex}
      count={renditions.length}
      onmove={(by) => moveVideo(editIndex, by)}
      onremove={() => {
        removeVideo(editIndex);
        dialogOpen = false;
      }}
      open
      {disabled}
    />
  {:else if editing === 'ad'}
    <AudioEditor bind:value={entry.audio} path="{base}.audio" label="How the audio is made" {caps} {disabled} />
  {:else if editing?.startsWith('a') && audioTracks[editIndex]}
    {@const t = entry.audio_tracks[editIndex]}
    <div class="stack">
      <Segmented
        label="Source track"
        value={sourceMode(t)}
        options={[
          { value: 'index', label: 'By position' },
          { value: 'language', label: 'By language' },
          { value: 'pid', label: 'By PID' },
        ]}
        {disabled}
        onchange={(v) => setSourceMode(t, v as SourceMode)}
      />
      {#if sourceMode(t) === 'index'}
        <label class="fld">
          <span class="t-label">Position among the audio tracks</span>
          <select class="field" bind:value={t.index} {disabled}>
            {#each [0, 1, 2, 3, 4, 5, 6, 7] as n (n)}<option value={n}>{ordinal(n + 1)} audio track</option>{/each}
          </select>
        </label>
      {:else if sourceMode(t) === 'language'}
        <label class="fld">
          <span class="t-label">Language of the source track</span>
          <input class="field" bind:value={t.language} placeholder="nld" maxlength="3" {disabled} />
          <span class="t-meta">Three letters (ISO 639-2), for example nld, eng, deu.</span>
        </label>
      {:else}
        <label class="fld">
          <span class="t-label">PID of the source track</span>
          <input class="field" type="number" min="16" max="8190" bind:value={t.pid} {disabled} />
        </label>
      {/if}
      <label class="fld">
        <span class="t-label">Language written on the output track</span>
        <input class="field" bind:value={t.out_language} placeholder="Same as the source" maxlength="3" {disabled} />
      </label>
      <AudioEditor bind:value={t.audio} path="{base}.audio_tracks[{editIndex}].audio" label="How this track is made" inheritable {caps} {disabled} />
    </div>
  {/if}
  {#snippet footer()}
    <button type="button" class="btn primary" onclick={() => (dialogOpen = false)}>Done</button>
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
  .kind {
    white-space: nowrap;
  }
  .acts {
    text-align: right;
    white-space: nowrap;
  }
  .acts > * + * {
    margin-left: var(--s-1);
  }
  .chip {
    display: inline-block;
    min-width: 64px;
    padding: 2px 8px;
    border-radius: var(--r-pill);
    font-size: var(--t-small);
    font-weight: 600;
    text-align: center;
  }
  .chip.video {
    background: #e6effa;
    color: #1f4f8a;
  }
  .chip.audio {
    background: #e7f4ec;
    color: #1d6b40;
  }
  .chip.data {
    background: var(--sunk);
    color: var(--ink);
  }
  .id {
    margin-left: 6px;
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
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .fld {
    display: flex;
    flex-direction: column;
    gap: 6px;
    max-width: 360px;
  }
  .segcell :global(.lab) {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
  .icon.danger {
    color: var(--ink-2);
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
</style>
