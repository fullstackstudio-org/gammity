<script lang="ts">
  // One subtitle track of the config: teletext page, CEA-608 channel or DVB subtitle PID
  // (read with OCR). Fields it does not know stay in the object.
  type Track = { source: string; language?: string | null; [key: string]: unknown };

  let {
    track,
    onchange,
    label,
    disabled = false,
    showLanguage = true,
    sources = ['teletext', 'cea608', 'dvb'],
  }: {
    track: Track;
    onchange: (t: Track) => void;
    /** Used in the accessible names, e.g. `track 1`. */
    label: string;
    disabled?: boolean;
    showLanguage?: boolean;
    sources?: string[];
  } = $props();

  const NAMES: Record<string, string> = { teletext: 'Teletext page', cea608: 'CEA-608 channel', dvb: 'DVB subtitles (OCR)' };

  function setSource(source: string) {
    if (source === track.source) return;
    const next: Track = source === 'cea608' ? { source, channel: 1 } : source === 'teletext' ? { source, page: 888 } : { source };
    if (track.language) next.language = track.language;
    onchange(next);
  }

  const numberKey = $derived(track.source === 'cea608' ? 'channel' : track.source === 'dvb' ? 'pid' : 'page');
  const numberValue = $derived((track[numberKey] as number | null | undefined) ?? '');

  function setNumber(raw: string) {
    const next = { ...track };
    if (raw === '' && track.source === 'dvb') delete next[numberKey];
    else next[numberKey] = Number(raw);
    onchange(next);
  }

  function setLanguage(raw: string) {
    const lang = raw.trim().toLowerCase();
    const next = { ...track };
    if (lang) next.language = lang;
    else delete next.language;
    onchange(next);
  }
</script>

<select class="field" aria-label="Source of {label}" {disabled} onchange={(e) => setSource(e.currentTarget.value)}>
  {#each sources as s (s)}
    <option value={s} selected={track.source === s}>{NAMES[s] ?? s}</option>
  {/each}
  {#if !sources.includes(track.source)}<option value={track.source} selected>{track.source}</option>{/if}
</select>
<input
  class="field num"
  type="number"
  min={track.source === 'cea608' ? 1 : track.source === 'dvb' ? 32 : 100}
  max={track.source === 'cea608' ? 4 : track.source === 'dvb' ? 8190 : 899}
  placeholder={track.source === 'dvb' ? 'PID' : ''}
  aria-label={track.source === 'cea608' ? `Caption channel of ${label}` : track.source === 'dvb' ? `PID of ${label} (empty: first DVB subtitle PID)` : `Teletext page of ${label}`}
  value={numberValue}
  {disabled}
  oninput={(e) => setNumber(e.currentTarget.value)}
/>
{#if showLanguage}
  <input
    class="field lang"
    type="text"
    maxlength="3"
    placeholder="nld"
    aria-label="Language of {label} (ISO 639-2)"
    value={track.language ?? ''}
    {disabled}
    oninput={(e) => setLanguage(e.currentTarget.value)}
  />
{/if}

<style>
  .num {
    width: 7em;
  }
  .lang {
    width: 5em;
  }
</style>
