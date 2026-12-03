<script lang="ts">
  // The subtitle tracks of one analyzer: one hairline row per track, fixed columns, the kind dot
  // in the colour of the subtitle PIDs. The text conversion (OCR) is a plain word; it is amber
  // only when it does not work.
  import type { SubtitleTrackRow } from '../api-types';
  import { int } from '../format';
  import { languageName } from '../mediainfo';
  import { kindColor } from '../pidkind';
  import { copyText } from '../clipboard';
  import Icon from './Icon.svelte';

  let { tracks }: { tracks: SubtitleTrackRow[] } = $props();

  /** The OCR setup page of the documentation on gammity.com. */
  const OCR_DOCS = 'https://gammity.com/docs/subtitles#ocr-of-dvb-subtitles';
  /** Why OCR is not available, when a DVB subtitle track needs it: shown once under the table. */
  const ocrMissing = $derived.by((): string | null => {
    const t = tracks.find((x) => x.kind === 'dvb_subtitle' && x.ocr && x.ocr.status !== 'active' && x.ocr.status !== 'off');
    return t?.ocr ? t.ocr.status.replace(/^unavailable:?\s*/, '') : null;
  });

  function trackName(s: SubtitleTrackRow): string {
    switch (s.kind) {
      case 'teletext':
        return s.page != null ? `Teletext p. ${s.page}` : 'Teletext';
      case 'cea608':
        return s.channel != null ? `CC${s.channel}` : 'CEA-608';
      case 'cea708':
        return 'CEA-708';
      default:
        return 'DVB subtitles';
    }
  }

  /** What the text conversion of a track is doing, as a word, with the details for the tooltip. */
  function conversion(s: SubtitleTrackRow): { text: string; tone: 'ok' | 'muted' | 'warn' | ''; title: string; detail: string } {
    if (s.kind === 'dvb_subtitle' && s.ocr) {
      const o = s.ocr;
      if (o.status === 'active') {
        const avg = o.average_us != null ? `${(o.average_us / 1000).toFixed(1)} ms` : '-';
        const last = o.last_us != null ? `${(o.last_us / 1000).toFixed(1)} ms` : '-';
        return {
          text: 'OCR active',
          tone: 'ok',
          title: `${int(o.events)} recognised, ${int(o.reused)} reused (cache or repeat), ${int(o.skipped)} skipped (workers busy). Recognition time: average ${avg}, last ${last}.`,
          detail: o.last_text ?? '',
        };
      }
      if (o.status === 'off') return { text: 'OCR off', tone: 'muted', title: 'No output asks for text from this track.', detail: '' };
      const reason = o.status.replace(/^unavailable:?\s*/, '');
      return {
        text: 'OCR not available',
        tone: 'warn',
        title: `Reading the pictures needs the OCR models and ffmpeg on this server${reason ? ` (${reason})` : ''}. Run "gammity models fetch" and check that ffmpeg is installed.`,
        detail: '',
      };
    }
    if (s.convertible) return { text: 'Text', tone: '', title: 'HLS and DASH outputs can offer this track as text.', detail: '' };
    return { text: 'No text', tone: 'muted', title: 'Not converted to text.', detail: '' };
  }
</script>

<div class="scroll">
  <table class="subs">
    <colgroup>
      <col class="c-track" />
      <col class="c-lang" />
      <col class="c-type" />
      <col class="c-pid" />
      <col class="c-handling" />
      <col />
    </colgroup>
    <thead>
      <tr>
        <th>Track</th>
        <th>Language</th>
        <th>Type</th>
        <th>PID</th>
        <th>Handling</th>
        <th>Text conversion</th>
      </tr>
    </thead>
    <tbody>
      {#each tracks as sub (`${sub.kind}-${sub.pid}-${sub.page ?? ''}-${sub.channel ?? ''}`)}
        {@const conv = conversion(sub)}
        <tr>
          <td class="nowrap"><span class="kind"><span class="dot" style:background={kindColor.subtitle}></span>{trackName(sub)}</span></td>
          <td class="nowrap" class:muted={!sub.language}>{sub.language ? languageName(sub.language) : '-'}</td>
          <td class="nowrap" class:muted={!sub.hearing_impaired}>{sub.hearing_impaired ? 'Hard of hearing' : 'Normal'}</td>
          <td class="num nowrap">{sub.pid}</td>
          <td class="nowrap" title="Subtitles stay in the transport stream of TS outputs.">{sub.convertible ? 'Passed through, also as text' : 'Passed through'}</td>
          <td class="conv" title={conv.title}>
            <span class:ok={conv.tone === 'ok'} class:muted={conv.tone === 'muted'} class:warn={conv.tone === 'warn'}>{conv.text}</span>
            {#if conv.detail}<span class="last muted" title={conv.detail}>{conv.detail}</span>{/if}
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>

{#if ocrMissing !== null}
  <!-- Why DVB subtitles cannot become text here, and the one step that fixes it. -->
  <div class="ocr-note" role="note">
    <span class="ic" aria-hidden="true"><Icon name="info" size={16} /></span>
    <div class="txt">
      <p>
        DVB subtitles are pictures. To offer them as text in HLS and DASH, this server needs the OCR models and ffmpeg{ocrMissing ? ` (${ocrMissing})` : ''}.
      </p>
      <p class="fix">
        <code>gammity models fetch</code>
        <button type="button" class="btn ghost small" onclick={() => void copyText('gammity models fetch', 'Command copied.')}><Icon name="copy" size={13} /> Copy</button>
        <a href={OCR_DOCS} target="_blank" rel="noopener noreferrer">How to set up OCR <Icon name="external" size={13} /></a>
      </p>
    </div>
  </div>
{/if}

<style>
  .ocr-note {
    display: flex;
    gap: var(--s-3);
    margin-top: var(--s-4);
    padding-top: var(--s-4);
    border-top: 1px solid var(--line);
    color: var(--ink-2);
    font-size: var(--t-meta);
    max-width: 760px;
  }
  .ocr-note .ic {
    color: var(--warn);
    flex: none;
    padding-top: 1px;
  }
  .ocr-note p {
    margin: 0;
  }
  .ocr-note .fix {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3);
    margin-top: var(--s-2);
  }
  .ocr-note code {
    font-family: var(--font-mono);
    color: var(--ink);
  }
  .ocr-note a {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    color: var(--navy);
  }
  .scroll {
    overflow-x: auto;
  }
  .subs {
    width: 100%;
    min-width: 820px;
    table-layout: fixed;
    border-collapse: collapse;
    font-size: var(--t-body);
    font-variant-numeric: tabular-nums;
  }
  .c-track {
    width: 10.5rem;
  }
  .c-lang {
    width: 11rem;
  }
  .c-type {
    width: 8.5rem;
  }
  .c-pid {
    width: 5rem;
  }
  .c-handling {
    width: 13rem;
  }
  th {
    padding: 0 var(--s-3) var(--s-2);
    border-bottom: 1px solid var(--line-strong);
    color: var(--ink-3);
    font-size: var(--t-meta);
    font-weight: 500;
    text-align: left;
    white-space: nowrap;
  }
  th:first-child,
  td:first-child {
    padding-left: 0;
  }
  td {
    padding: 10px var(--s-3);
    border-bottom: 1px solid var(--line);
    vertical-align: middle;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  tr:last-child td {
    border-bottom: 0;
  }
  .nowrap {
    white-space: nowrap;
  }
  .kind {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex: none;
  }
  .conv {
    white-space: nowrap;
  }
  .last {
    margin-left: var(--s-2);
    font-style: italic;
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--warn);
  }
  .muted {
    color: var(--ink-3);
  }
</style>
