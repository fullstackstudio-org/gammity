<script lang="ts">
  // The `subtitles` setting of an HLS or DASH output: automatic, off, or a list of tracks
  // (teletext page, CEA-608 channel or DVB subtitles read with OCR), the text formats to offer
  // and, for HLS with TS segments, subtitle PIDs to insert. The short forms (`"auto"`, `"off"`,
  // a list of tracks) are kept whenever the value allows it, so existing configs round-trip
  // unchanged; the long form `{ tracks, formats, insert }` is used only when needed. Keys this
  // editor does not know stay in the object.
  import Icon from '../components/Icon.svelte';
  import SubtitleInsertList from './SubtitleInsertList.svelte';
  import SubtitleTrackPicker from './SubtitleTrackPicker.svelte';

  type Track = { source: string; language?: string | null; [key: string]: unknown };
  type Tracks = 'auto' | 'off' | Track[];
  const FORMATS = ['webvtt', 'ttml', 'srt'];
  const FORMAT_LABEL: Record<string, string> = { webvtt: 'WebVTT', ttml: 'TTML', srt: 'SRT' };

  let {
    value = $bindable(),
    id,
    disabled = false,
    describedby,
  }: {
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    value: any;
    id: string;
    disabled?: boolean;
    describedby?: string;
  } = $props();

  const isLong = $derived(value !== null && typeof value === 'object' && !Array.isArray(value));
  const tracksValue = $derived.by((): Tracks | 'other' => {
    const t = isLong ? value.tracks : value;
    if (t === undefined || t === null || t === 'auto') return 'auto';
    if (t === 'off') return 'off';
    return Array.isArray(t) ? t : 'other';
  });
  const formats = $derived<string[]>(isLong && Array.isArray(value.formats) ? value.formats : ['webvtt']);
  const insert = $derived(isLong && Array.isArray(value.insert) ? value.insert : undefined);
  const mode = $derived(tracksValue === 'other' ? 'custom' : Array.isArray(tracksValue) ? 'tracks' : tracksValue);
  const tracks = $derived<Track[]>(Array.isArray(tracksValue) ? tracksValue : []);

  const rawTracks = $derived(isLong ? value.tracks : value);

  /** Writes the three parts back, in the shortest form that holds them. */
  function commit(next: { tracks?: unknown; formats?: string[]; insert?: unknown[] | undefined }) {
    const t = 'tracks' in next ? next.tracks : rawTracks;
    const f = 'formats' in next ? next.formats! : formats;
    const ins = 'insert' in next ? next.insert : insert;
    const hasInsert = Array.isArray(ins) && ins.length > 0;
    const defaultFormats = f.length === 1 && f[0] === 'webvtt';
    const isAuto = t === undefined || t === null || t === 'auto';
    const { tracks: _t, formats: _f, insert: _i, ...extra } = isLong ? value : ({} as Record<string, unknown>);
    if (defaultFormats && !hasInsert && Object.keys(extra).length === 0) {
      value = isAuto ? undefined : t;
      return;
    }
    const out: Record<string, unknown> = { ...extra };
    if (!isAuto) out.tracks = t;
    if (!defaultFormats) out.formats = f;
    if (hasInsert) out.insert = ins;
    value = out;
  }

  function setMode(e: Event) {
    const m = (e.currentTarget as HTMLSelectElement).value;
    if (m === 'auto' || m === 'off') commit({ tracks: m });
    else if (m === 'tracks') commit({ tracks: [{ source: 'teletext', page: 888 }] });
  }

  function setTrack(i: number, t: Track) {
    commit({ tracks: tracks.map((x, n) => (n === i ? t : x)) });
  }

  function toggleFormat(f: string, on: boolean) {
    const set = new Set(formats);
    if (on) set.add(f);
    else set.delete(f);
    if (set.size === 0) return;
    commit({ formats: FORMATS.filter((x) => set.has(x)).concat([...set].filter((x) => !FORMATS.includes(x))) });
  }
</script>

<div class="sub">
  <select {id} class="field" {disabled} aria-describedby={describedby} onchange={setMode}>
    <option value="auto" selected={mode === 'auto'}>Automatic (teletext subtitle pages and CC1)</option>
    <option value="off" selected={mode === 'off'}>Off</option>
    <option value="tracks" selected={mode === 'tracks'}>Choose tracks</option>
    {#if mode === 'custom'}<option value="custom" selected>Custom (edit in the raw JSON editor)</option>{/if}
  </select>
  {#if mode === 'tracks'}
    {#each tracks as t, i (i)}
      <div class="row">
        <SubtitleTrackPicker track={t} onchange={(n) => setTrack(i, n)} label="track {i + 1}" {disabled} />
        <button type="button" class="ib danger" {disabled} aria-label="Remove track {i + 1}" onclick={() => commit({ tracks: tracks.filter((_, n) => n !== i) })}>
          <Icon name="close" size={16} />
        </button>
      </div>
    {/each}
    <div class="addrow">
      <button type="button" class="btn small" {disabled} onclick={() => commit({ tracks: [...tracks, { source: 'teletext', page: 888 }] })}>
        <Icon name="plus" size={14} /> Add track
      </button>
    </div>
  {/if}
  {#if mode !== 'off'}
    <fieldset class="formats" {disabled}>
      <legend>Text formats</legend>
      {#each FORMATS as f (f)}
        <label>
          <input type="checkbox" checked={formats.includes(f)} onchange={(e) => toggleFormat(f, e.currentTarget.checked)} />
          {FORMAT_LABEL[f]}
        </label>
      {/each}
    </fieldset>
  {/if}
  <div class="insert">
    <span class="t-label">Subtitle PIDs to insert</span>
    <SubtitleInsertList
      value={insert}
      onchange={(v) => commit({ insert: v })}
      {disabled}
      hint="Only HLS with TS segments can carry these; DASH and HLS with fMP4 segments cannot (the config check reports it)."
    />
  </div>
</div>

<style>
  .sub {
    display: grid;
    gap: 8px;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .formats {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 16px;
    border: 0;
    margin: 0;
    padding: 0;
  }
  .formats legend {
    font-size: var(--t-meta);
    padding: 0;
    margin-bottom: 4px;
  }
  .formats label {
    display: inline-flex;
    gap: 6px;
    align-items: center;
  }
  .insert {
    display: grid;
    gap: 6px;
  }
</style>
