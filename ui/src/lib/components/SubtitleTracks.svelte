<script lang="ts">
  // The subtitle tracks of one analyzer: one hairline row per track, fixed columns, the kind dot
  // in the colour of the subtitle PIDs. The text conversion (OCR) is a plain word; it is amber
  // only when it does not work.
  import type { SubtitleTrackRow } from '../api-types';
  import { int } from '../format';
  import { languageName } from '../mediainfo';
  import { kindColor } from '../pidkind';

  let { tracks }: { tracks: SubtitleTrackRow[] } = $props();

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
        text: 'OCR not available on this server',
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

<style>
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
