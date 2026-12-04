<script lang="ts">
  // Outputs of one stream: one row per output (lamp, type, address or playback URL with a copy
  // button, viewers, bit rate); a click opens its drawer with the key fields and the one Advanced
  // section. "Add output" is a protocol picker. "Who may watch" (the play policy override of the
  // stream) sits under the list because it acts on the outputs; the rest (cluster replication,
  // forwarding per component, counters) is the Advanced section of the tab.
  import type { OutputInfo } from '../../lib/api-types';
  import { auth } from '../../lib/auth.svelte';
  import { copyText } from '../../lib/clipboard';
  import { bitrate, int } from '../../lib/format';
  import { OFFERED, TYPE_LABEL, newItem, nextOutputId } from '../../lib/form/layout';
  import { describeItem, outputState, typeWord } from '../../lib/streamkeys';
  import { outputHookLine } from '../../lib/hookview';
  import { art } from '../../lib/illustrations/art';
  import Field from '../../lib/form/Field.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import ChoiceCards, { type Card } from '../../lib/components/ChoiceCards.svelte';
  import CaptureDialog from '../../lib/components/CaptureDialog.svelte';
  import CaptureList from '../../lib/components/CaptureList.svelte';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import Drawer from '../../lib/components/Drawer.svelte';
  import EmptyState from '../../lib/components/EmptyState.svelte';
  import ForwardPanel from '../../lib/components/ForwardPanel.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import ItemEditor from '../../lib/components/ItemEditor.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import OutputStatus from '../../lib/components/OutputStatus.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import { live } from '../../lib/live.svelte';
  import { clusterPresent } from '../../lib/nav';
  import { streamHref } from '../../lib/router.svelte';
  import { sectionState } from '../../lib/transcode/inline';
  import type { Node } from '../../lib/schema';
  import OwnFieldNote from './OwnFieldNote.svelte';
  import SettingsBoundary from './SettingsBoundary.svelte';
  import type { StreamState } from './state.svelte';

  type Obj = Record<string, unknown>;

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  const detail = $derived(st.detail);
  const items = $derived((s.draft?.outputs ?? []) as Obj[]);
  const liveOf = (item: Obj): OutputInfo | undefined => detail?.outputs.find((o) => o.id === item?.id);
  /** The output is derived by the gammity link (a mirror rule, or taken over from an input's upstream). */
  const fromLink = (item: Obj) => !!st.row?.origin || !!st.row?.derived?.some((p) => p.kind === 'output' && p.id === item?.id);
  const urlsOf = (item: Obj) => st.urls.filter((u) => u.output === item.id);
  /** The stream is transcoded: its outputs say which part of it they carry. */
  const transcoded = $derived(sectionState(s.draft?.transcode) === 'on');
  /** `transcoded`, `rendition sd` or `source`: what the output carries on a stream that is transcoded. */
  const carries = (item: Obj): string =>
    item.rendition === 'source' ? 'source, not transcoded' : typeof item.rendition === 'string' && item.rendition !== '' ? `transcoded, rendition ${item.rendition}` : 'transcoded';

  let capturing = $state(false);
  let captureCount = $state(0);

  let openAt = $state<number | null>(null);
  let drawerOpen = $state(false);
  function openDrawer(i: number) {
    openAt = i;
    drawerOpen = true;
  }
  $effect(() => {
    const r = st.openRequest;
    if (r?.tab !== 'outputs' || !s.loaded) return;
    const at = items.findIndex((x) => x.id === r.id);
    st.openRequest = null;
    if (at >= 0) openDrawer(at);
  });
  const current = $derived(openAt === null ? undefined : items[openAt]);

  function removeAt(i: number) {
    s.draft.outputs = items.filter((_, n) => n !== i);
    drawerOpen = false;
    openAt = null;
  }

  // Add: a protocol picker.
  let adding = $state(false);
  /** The kinds of output as illustrated choices: a name and one line each, never the same word twice. */
  const OUTPUT_TEXT: Record<string, { title: string; text: string; art: string }> = {
    udp: { title: 'UDP or RTP', text: 'Send the stream to a multicast or unicast address on the network.', art: art.udp },
    http_ts: { title: 'HTTP-TS', text: 'Players and receivers pull the transport stream over HTTP.', art: art.http },
    hls: { title: 'HLS', text: 'A playlist with segments, for browsers, phones and set-top boxes.', art: art.http },
    dash: { title: 'DASH', text: 'Segmented streaming for players that speak MPEG-DASH.', art: art.http },
    icecast: { title: 'Internet radio', text: 'The audio of the stream for Icecast and SHOUTcast players.', art: art.stream },
    srt: { title: 'SRT', text: 'A reliable feed over the internet, as caller or listener.', art: art.srt },
    rist: { title: 'RIST', text: 'A reliable feed over the internet (VSF TR-06), as caller or listener.', art: art.srt },
    rtmp: { title: 'RTMP push', text: 'Publish the stream to a server such as YouTube or Twitch.', art: art.rtsp },
    rtsp: { title: 'RTSP', text: 'Let players pull the stream from the RTSP server of gammity.', art: art.rtsp },
    http_push: { title: 'HTTP push', text: 'Send the transport stream to a server with one long POST or PUT.', art: art.file },
    preview: { title: 'Preview pictures', text: 'JPEG pictures of the stream, for thumbnails and the mosaic.', art: art.picture },
    link: { title: 'Gammity link', text: 'Offer the stream to the other gammity servers you linked.', art: art.gammity },
    modulator: { title: 'DVB modulator', text: 'Play the stream out of a modulator card. Experimental.', art: art.dvb },
  };
  const OUTPUT_CARDS: Card[] = OFFERED.Output.map((type) => ({
    value: type,
    title: OUTPUT_TEXT[type]?.title ?? typeWord(type),
    text: OUTPUT_TEXT[type]?.text ?? TYPE_LABEL[type] ?? type,
    art: OUTPUT_TEXT[type]?.art,
  }));
  function add(type: string) {
    if (!s.ctx) return;
    const node = s.ctx.model.shape(s.props.outputs).item as Node;
    const taken = items.map((o) => String(o.id ?? ''));
    const item = newItem(s.ctx.model, node, type, taken);
    item.id = nextOutputId(taken);
    s.draft.outputs = [...items, item];
    adding = false;
    openDrawer(s.draft.outputs.length - 1);
  }

  // Cluster replication, under More options of Forward downstream.
  const sub = $derived(
    s.ctx && s.props.cluster ? s.ctx.model.shape(s.props.cluster).node : undefined,
  );
  /** With a cluster or link peers the Forward downstream section lives in the Cluster tab. */
  const clustered = $derived(clusterPresent(live.configRaw));
  const clusterChanged = $derived(s.draft?.cluster != null ? 1 : 0);
</script>

<SettingsBoundary {s}>
  <OwnFieldNote field="outputs" />
  <section aria-label="Outputs">
    <div class="head">
      <h2 class="t-section">Outputs</h2>
      <span class="t-meta">Where the stream is delivered. Addresses are the ones viewers and receivers use.</span>
      <span class="sp"></span>
      {#if auth.canOperate && items.length > 0}<button type="button" class="btn" onclick={() => (capturing = true)}>Capture…</button>{/if}
      {#if s.editable}<button type="button" class="btn primary" onclick={() => (adding = true)}><Icon name="plus" size={15} /> Add output</button>{/if}
    </div>

    {#if items.length === 0}
      <EmptyState art="outputs" title="This stream has no outputs." text="Add one to deliver it over HTTP, HLS, UDP or SRT.">
        {#if s.editable}<button type="button" class="btn primary" onclick={() => (adding = true)}>Add output</button>{/if}
      </EmptyState>
    {:else}
      <ul class="rows">
        {#each items as item, i (i)}
          {@const lo = liveOf(item)}
          {@const state = lo ? outputState(lo) : { mark: 'off' as const, word: 'Not saved yet' }}
          {@const urls = urlsOf(item)}
          {@const problems = s.ctx?.under(`outputs[${i}]`) ?? 0}
          {@const hookLine = outputHookLine(item, lo?.resolve)}
          <li class="row" class:off={item.enabled === false}>
            <button type="button" class="main" onclick={() => openDrawer(i)} aria-label="Edit output {String(item.id)}">
              <StatusMark status={state.mark} word={false} />
              <span class="what"><b>{typeWord(String(item.type))}</b> {#if fromLink(item)}<span class="tag from" title="Comes from the gammity link: read-only">from link</span>{/if}{#if transcoded}<span class="tag tc" class:src={item.rendition === 'source'} title="Which part of the stream this output carries. Change it in the output's settings.">{carries(item)}</span>{/if}</span>
              <span class="state t-meta">{state.word}</span>
              <span class="viewers num t-meta">{lo ? `${int(lo.sessions)} ${lo.sessions === 1 ? 'viewer' : 'viewers'}` : ''}</span>
              <span class="rate num t-meta">{lo && lo.state === 'running' && st.outputRates[String(item.id)] !== undefined ? bitrate(st.outputRates[String(item.id)]) : ''}</span>
              {#if problems > 0}<span class="badge bad" role="status">{problems} {problems === 1 ? 'problem' : 'problems'}</span>{/if}
            </button>
            <Icon name="chevron" size={16} />
            <div class="addr">
              {#each urls.length > 0 ? urls : [{ url: describeItem(item), protocol: typeWord(String(item.type)), copy: false }] as u (u.url)}
                <span class="line">
                  <code class="mono" title={u.url}>{u.url}</code>
                  {#if urls.length > 0}
                    <button type="button" class="copy" aria-label="Copy the {u.protocol} address of output {String(item.id)}" title="Copy" onclick={() => void copyText(u.url, `${u.protocol} address copied.`)}>
                      <Icon name="copy" size={14} />
                    </button>
                  {/if}
                </span>
              {/each}
              {#if hookLine}
                <span class="hookline t-small" class:bad={hookLine.bad} data-hook-line={hookLine.hook}>
                  From hook <span class="mono">{hookLine.hook}</span>{#if hookLine.state}: {hookLine.state}{/if}{#if hookLine.reason}. {hookLine.reason}{/if}
                </span>
              {/if}
            </div>
          </li>
        {/each}
      </ul>
    {/if}
    <CaptureList stream={st.id} side="output" refresh={captureCount} />
  </section>

  <div class="fs-list after">
    <FormSection title="Who may watch" intro="Who may play this stream. Without an override the global access policy of Settings, Access applies.">
      <div data-setting="play">
        <Field node={s.props.play} bind:value={s.draft.play} path="play" label="Override the access policy for this stream" />
      </div>
    </FormSection>

    {#if !clustered}
      <!-- Without a cluster or link peers there is no Cluster tab; the per-output filters still control these outputs, so they stay here. -->
      <FormSection
        title="Forward downstream"
        intro="Which parts of the stream (video, audio, subtitles, data) travel on through each output."
        moreChanged={clusterChanged}
        moreProblems={s.ctx?.under('cluster') ?? 0}
        moreKey="stream-outputs-cluster"
        more={s.props.cluster ? clusterMore : undefined}
      >
        <ForwardPanel {s} pids={detail?.output_analyzer.pids ?? []} config={live.configRaw} />
      </FormSection>
      {#snippet clusterMore()}
        <div data-setting="cluster">
          <Field node={s.props.cluster} bind:value={s.draft.cluster} path="cluster" label={sub ? 'Replicate this stream over the cluster' : 'Cluster'} />
        </div>
      {/snippet}
    {/if}
  </div>

  <Drawer title={current ? `${typeWord(String(current.type))} output` : 'Output'} subtitle={current ? describeItem(current) : undefined} bind:open={drawerOpen} wide>
    {#if current && openAt !== null}
      {@const lo = liveOf(current)}
      {#key openAt}
        <ItemEditor {s} list="outputs" index={openAt} sections>
          {#snippet status()}
            <OutputStatus output={lo} rate={st.outputRates[String(current.id)]} sessionsHref={streamHref(st.id, 'sessions')} />
          {/snippet}
        </ItemEditor>
      {/key}
    {/if}
    {#snippet footer()}
      {#if s.editable && openAt !== null}
        <span class="left">
          <ConfirmButton label="Remove output" confirmText="Remove this output?" danger small onconfirm={() => removeAt(openAt as number)} />
        </span>
      {/if}
      <button type="button" class="btn primary" onclick={() => (drawerOpen = false)}>Done</button>
    {/snippet}
  </Drawer>

  <CaptureDialog bind:open={capturing} stream={st.id} side="output" {items} onstarted={() => captureCount++} />

  <Modal title="Add output" bind:open={adding} wide>
    <p class="lead">Where should the stream go?</p>
    <ChoiceCards label="Kind of output" cards={OUTPUT_CARDS} onpick={add} />
    <p class="t-meta after-cards">Its address and other options open next. Nothing is saved until you press Save.</p>
    {#snippet footer()}
      <button type="button" class="btn ghost" onclick={() => (adding = false)}>Cancel</button>
    {/snippet}
  </Modal>
</SettingsBoundary>

<style>
  .head {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: var(--s-1) var(--s-3);
    margin-bottom: var(--s-3);
  }
  .head h2 {
    margin: 0;
  }
  .sp {
    flex: 1;
  }
  .rows {
    margin: 0;
    padding: 0;
    list-style: none;
    border-top: 1px solid var(--line);
  }
  .row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    column-gap: var(--s-3);
    align-items: center;
    padding: 0 var(--s-2);
    border-bottom: 1px solid var(--line);
    color: var(--ink-3);
  }
  .row:hover {
    background: var(--sunk);
  }
  .row.off .what {
    color: var(--ink-3);
  }
  .main {
    all: unset;
    box-sizing: border-box;
    display: grid;
    grid-template-columns: auto minmax(0, 1.2fr) minmax(0, 10rem) 6.5rem 6.5rem auto;
    align-items: center;
    gap: var(--s-3);
    min-height: 46px;
    cursor: pointer;
    color: var(--ink);
  }
  .main:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .tag.tc {
    margin-left: 8px;
    background: var(--sunk);
    color: var(--ink-2);
  }
  .tag.tc.src {
    background: var(--warn-tint);
    color: var(--caution);
  }
  .tag.from {
    margin-left: 8px;
    background: var(--navy-tint);
    color: var(--navy);
  }
  .state,
  .what {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .viewers,
  .rate {
    text-align: right;
  }
  .addr {
    grid-column: 1 / -1;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 0 0 var(--s-2) 22px;
    min-width: 0;
  }
  .hookline {
    color: var(--ink-3);
    overflow-wrap: anywhere;
  }
  .hookline.bad {
    color: var(--alarm);
  }
  .line {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    min-width: 0;
  }
  code {
    font-size: 12.5px;
    color: var(--ink-2);
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .copy {
    all: unset;
    cursor: pointer;
    display: grid;
    place-items: center;
    width: 24px;
    height: 24px;
    border-radius: 4px;
    color: var(--ink-3);
    flex: none;
  }
  .copy:hover {
    background: var(--frame-bg);
    color: var(--ink);
  }
  .copy:focus-visible {
    outline: 2px solid var(--navy);
  }
  .badge.bad {
    padding: 1px 8px;
    border-radius: var(--r-pill);
    background: var(--alarm-tint);
    color: var(--alarm);
    font-size: var(--t-meta);
  }
  /* The settings under the list: form sections, with room above them. */
  .after {
    margin-top: var(--s-6);
  }
  .lead {
    margin: 0 0 var(--s-4);
    font-weight: 500;
  }
  .after-cards {
    margin: var(--s-4) 0 0;
  }
  .left {
    margin-right: auto;
  }
  @media (max-width: 760px) {
    .main {
      grid-template-columns: auto minmax(0, 1fr) auto;
    }
    .main .state,
    .main .viewers,
    .main .rate {
      grid-column: 2 / -1;
      text-align: left;
    }
  }
</style>
