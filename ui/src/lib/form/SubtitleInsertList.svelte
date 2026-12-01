<script lang="ts">
  // Subtitle PIDs added to a TS output (`insert`): teletext or DVB subtitles re-encoded from a
  // subtitle track of the stream. Used by the HLS/DASH subtitle setting and the TS outputs.
  import Icon from '../components/Icon.svelte';
  import SubtitleTrackPicker from './SubtitleTrackPicker.svelte';

  type Insert = { as: string; from: { source: string; [key: string]: unknown }; language?: string | null; pid?: number | null; page?: number; [key: string]: unknown };

  let {
    value,
    onchange,
    disabled = false,
    hint,
  }: {
    value: Insert[] | undefined;
    onchange: (v: Insert[] | undefined) => void;
    disabled?: boolean;
    hint?: string;
  } = $props();

  const items = $derived<Insert[]>(Array.isArray(value) ? value : []);

  function commit(next: Insert[]) {
    onchange(next.length > 0 ? next : undefined);
  }
  function update(i: number, it: Insert) {
    commit(items.map((x, n) => (n === i ? it : x)));
  }

  function setAs(i: number, as: string) {
    const { page: _page, ...rest } = items[i];
    update(i, as === 'teletext' ? { ...rest, as, page: 888 } : { ...rest, as });
  }
  function setNumber(i: number, key: 'page' | 'pid', raw: string) {
    const next = { ...items[i] };
    if (raw === '' && key === 'pid') delete next.pid;
    else next[key] = Number(raw);
    update(i, next);
  }
  function setLanguage(i: number, raw: string) {
    const lang = raw.trim().toLowerCase();
    const next = { ...items[i] };
    if (lang) next.language = lang;
    else delete next.language;
    update(i, next);
  }
  function setFrom(i: number, from: Insert['from']) {
    update(i, { ...items[i], from });
  }
  /** An insert cannot re-encode a track into its own format. */
  function sameFormat(it: Insert): boolean {
    return (it.as === 'teletext' && it.from.source === 'teletext') || (it.as === 'dvb' && it.from.source === 'dvb');
  }
</script>

<div class="ins">
  {#if hint}<p class="hint">{hint}</p>{/if}
  {#each items as it, i (i)}
    <div class="item">
      <div class="row">
        <select class="field" aria-label="Insert {i + 1} as" {disabled} onchange={(e) => setAs(i, e.currentTarget.value)}>
          <option value="teletext" selected={it.as === 'teletext'}>Add as teletext</option>
          <option value="dvb" selected={it.as === 'dvb'}>Add as DVB subtitles</option>
        </select>
        {#if it.as === 'teletext'}
          <input
            class="field num"
            type="number"
            min="100"
            max="899"
            aria-label="Teletext page of insert {i + 1}"
            value={it.page ?? ''}
            placeholder="888"
            {disabled}
            oninput={(e) => setNumber(i, 'page', e.currentTarget.value)}
          />
        {/if}
        <input
          class="field num"
          type="number"
          min="32"
          max="8190"
          placeholder="PID"
          aria-label="PID of insert {i + 1} (empty: first free PID)"
          value={it.pid ?? ''}
          {disabled}
          oninput={(e) => setNumber(i, 'pid', e.currentTarget.value)}
        />
        <input
          class="field lang"
          type="text"
          maxlength="3"
          placeholder="nld"
          aria-label="Language of insert {i + 1} (ISO 639-2)"
          value={it.language ?? ''}
          {disabled}
          oninput={(e) => setLanguage(i, e.currentTarget.value)}
        />
        <button type="button" class="ib danger" {disabled} aria-label="Remove insert {i + 1}" onclick={() => commit(items.filter((_, n) => n !== i))}>
          <Icon name="close" size={16} />
        </button>
      </div>
      <div class="row">
        <span class="from">from</span>
        <SubtitleTrackPicker
          track={it.from}
          onchange={(t) => setFrom(i, t)}
          label="the source of insert {i + 1}"
          showLanguage={false}
          {disabled}
          sources={it.as === 'teletext' ? ['cea608', 'dvb'] : ['teletext', 'cea608']}
        />
      </div>
      {#if sameFormat(it)}
        <p class="warn">An insert cannot re-encode a track into its own format; pick another source.</p>
      {/if}
    </div>
  {/each}
  <div class="addrow">
    <button
      type="button"
      class="btn small"
      {disabled}
      onclick={() => commit([...items, { as: 'teletext', page: 888, from: { source: 'cea608', channel: 1 } }])}
    >
      <Icon name="plus" size={14} /> Add subtitle PID
    </button>
  </div>
</div>

<style>
  .ins {
    display: grid;
    gap: 8px;
  }
  .item {
    display: grid;
    gap: 6px;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .num {
    width: 7em;
  }
  .lang {
    width: 5em;
  }
  .from,
  .hint {
    color: var(--ink-2);
    font-size: var(--t-meta);
    margin: 0;
  }
  .warn {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--warn);
  }
</style>
