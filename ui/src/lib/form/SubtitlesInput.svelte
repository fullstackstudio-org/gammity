<script lang="ts">
  // The `subtitles` setting of an HLS or DASH output: automatic, off, or a list of tracks
  // (teletext page or CEA-608 channel, with an optional language). The long form with
  // `formats` is kept as it is and only shown as a note.
  import Icon from '../components/Icon.svelte';

  type Track =
    | { source: 'teletext'; page: number; language?: string }
    | { source: 'cea608'; channel: number; language?: string };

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

  const mode = $derived(
    value === undefined || value === 'auto'
      ? 'auto'
      : value === 'off'
        ? 'off'
        : Array.isArray(value)
          ? 'tracks'
          : 'custom',
  );
  const tracks = $derived<Track[]>(Array.isArray(value) ? value : []);

  function setMode(e: Event) {
    const m = (e.currentTarget as HTMLSelectElement).value;
    if (m === 'auto') value = undefined;
    else if (m === 'off') value = 'off';
    else if (m === 'tracks') value = [{ source: 'teletext', page: 888 }];
  }

  function update(i: number, t: Track) {
    value = tracks.map((x, n) => (n === i ? t : x));
  }

  function setSource(i: number, source: string) {
    const lang = tracks[i].language;
    const t: Track =
      source === 'cea608' ? { source: 'cea608', channel: 1 } : { source: 'teletext', page: 888 };
    if (lang) t.language = lang;
    update(i, t);
  }

  function setNumber(i: number, raw: string) {
    const n = Number(raw);
    const t = tracks[i];
    update(i, t.source === 'cea608' ? { ...t, channel: n } : { ...t, page: n });
  }

  function setLanguage(i: number, raw: string) {
    const lang = raw.trim().toLowerCase();
    const { language: _old, ...rest } = tracks[i];
    update(i, (lang ? { ...rest, language: lang } : rest) as Track);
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
        <select class="field" aria-label="Source of track {i + 1}" {disabled} onchange={(e) => setSource(i, e.currentTarget.value)}>
          <option value="teletext" selected={t.source === 'teletext'}>Teletext page</option>
          <option value="cea608" selected={t.source === 'cea608'}>CEA-608 channel</option>
        </select>
        <input
          class="field num"
          type="number"
          min={t.source === 'cea608' ? 1 : 100}
          max={t.source === 'cea608' ? 4 : 899}
          aria-label={t.source === 'cea608' ? `Caption channel of track ${i + 1}` : `Teletext page of track ${i + 1}`}
          value={t.source === 'cea608' ? t.channel : t.page}
          {disabled}
          oninput={(e) => setNumber(i, e.currentTarget.value)}
        />
        <input
          class="field lang"
          type="text"
          maxlength="3"
          placeholder="nld"
          aria-label="Language of track {i + 1} (ISO 639-2)"
          value={t.language ?? ''}
          {disabled}
          oninput={(e) => setLanguage(i, e.currentTarget.value)}
        />
        <button type="button" class="ib danger" {disabled} aria-label="Remove track {i + 1}" onclick={() => (value = tracks.filter((_, n) => n !== i))}>
          <Icon name="close" size={16} />
        </button>
      </div>
    {/each}
    <div class="addrow">
      <button type="button" class="btn small" {disabled} onclick={() => (value = [...tracks, { source: 'teletext', page: 888 }])}>
        <Icon name="plus" size={14} /> Add track
      </button>
    </div>
  {/if}
</div>

<style>
  .sub {
    display: grid;
    gap: 8px;
  }
  .row {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .num {
    width: 7em;
  }
  .lang {
    width: 5em;
  }
</style>
