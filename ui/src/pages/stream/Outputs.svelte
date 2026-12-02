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
  import { OFFERED, TYPE_LABEL, newItem } from '../../lib/form/layout';
  import { describeItem, outputState, typeWord } from '../../lib/streamkeys';
  import Field from '../../lib/form/Field.svelte';
  import AdvancedSection from '../../lib/components/AdvancedSection.svelte';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import Drawer from '../../lib/components/Drawer.svelte';
  import EmptyState from '../../lib/components/EmptyState.svelte';
  import ForwardPanel from '../../lib/components/ForwardPanel.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import ItemEditor from '../../lib/components/ItemEditor.svelte';
  import KeySettings from '../../lib/components/KeySettings.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import OutputStatus from '../../lib/components/OutputStatus.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import { live } from '../../lib/live.svelte';
  import { streamHref } from '../../lib/router.svelte';
  import { sectionState } from '../../lib/transcode/inline';
  import { labelOf, type Node } from '../../lib/schema';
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
  const protocols = OFFERED.Output;
  function add(type: string) {
    if (!s.ctx) return;
    const node = s.ctx.model.shape(s.props.outputs).item as Node;
    const item = newItem(s.ctx.model, node, type, items.map((o) => String(o.id ?? '')));
    s.draft.outputs = [...items, item];
    adding = false;
    openDrawer(s.draft.outputs.length - 1);
  }

  // Advanced.
  const sub = $derived(
    s.ctx && s.props.cluster ? s.ctx.model.shape(s.props.cluster).node : undefined,
  );
  const advancedChanged = $derived(['cluster'].filter((k) => s.draft?.[k] != null).length);
  const matches = (key: string, q: string) => q === '' || key.includes(q) || labelOf(key).toLowerCase().includes(q);
</script>

<SettingsBoundary {s}>
  <section aria-label="Outputs">
    <div class="head">
      <h2 class="t-section">Outputs</h2>
      <span class="t-meta">Where the stream is delivered. Addresses are the ones viewers and receivers use.</span>
      <span class="sp"></span>
      {#if s.editable}<button type="button" class="btn primary" onclick={() => (adding = true)}><Icon name="plus" size={15} /> Add output</button>{/if}
    </div>

    {#if items.length === 0}
      <EmptyState title="This stream has no outputs." text="Add one to deliver it over HTTP, HLS, UDP or SRT.">
        {#if s.editable}<button type="button" class="btn primary" onclick={() => (adding = true)}>Add output</button>{/if}
      </EmptyState>
    {:else}
      <ul class="rows">
        {#each items as item, i (i)}
          {@const lo = liveOf(item)}
          {@const state = lo ? outputState(lo) : { mark: 'off' as const, word: 'Not saved yet' }}
          {@const urls = urlsOf(item)}
          {@const problems = s.ctx?.under(`outputs[${i}]`) ?? 0}
          <li class="row" class:off={item.enabled === false}>
            <button type="button" class="main" onclick={() => openDrawer(i)} aria-label="Edit output {String(item.id)}">
              <StatusMark status={state.mark} word={false} />
              <span class="what"><b>{typeWord(String(item.type))}</b> <span class="id t-meta">{String(item.id)}</span>{#if fromLink(item)}<span class="tag from" title="Comes from the gammity link: read-only">from link</span>{/if}{#if transcoded}<span class="tag tc" class:src={item.rendition === 'source'} title="Which part of the stream this output carries. Change it in the output's settings.">{carries(item)}</span>{/if}</span>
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
            </div>
          </li>
        {/each}
      </ul>
    {/if}
  </section>

  <KeySettings title="Who may watch" columns={2}>
    <div class="wide" data-setting="play">
      <p class="t-meta">Without an override the <a href="#/settings/access">global access policy</a> applies.</p>
      <Field node={s.props.play} bind:value={s.draft.play} path="play" label="Override the access policy for this stream" />
    </div>
  </KeySettings>

  <AdvancedSection storageKey="stream-outputs" changed={advancedChanged}>
    {#snippet children(q)}
      {#if s.props.cluster && matches('cluster', q)}
        <div class="grp" data-setting="cluster">
          <h3>Cluster</h3>
          <Field node={s.props.cluster} bind:value={s.draft.cluster} path="cluster" label={sub ? 'Replicate this stream over the cluster' : 'Cluster'} />
        </div>
      {/if}
      {#if q === '' || 'forward downstream filter component'.includes(q)}
        <div class="grp">
          <h3>Forward downstream</h3>
          <ForwardPanel {s} pids={detail?.output_analyzer.pids ?? []} config={live.configRaw} />
        </div>
      {/if}
      {#if detail && q === ''}
        <p class="t-meta num">
          {int(detail.counters.input_packets)} packets in, {int(detail.counters.output_packets)} out,
          {int(detail.counters.input_lagged_chunks)} chunks missed, {int(detail.counters.starts)} starts, {int(detail.counters.panics)} panics.
        </p>
      {/if}
    {/snippet}
  </AdvancedSection>

  <Drawer title={current ? `${typeWord(String(current.type))} output ${String(current.id)}` : 'Output'} subtitle={current ? describeItem(current) : undefined} bind:open={drawerOpen}>
    {#if current && openAt !== null}
      {@const lo = liveOf(current)}
      {#key openAt}
        <ItemEditor {s} list="outputs" index={openAt}>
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

  <Modal title="Add output" bind:open={adding}>
    <p class="t-meta">Choose the protocol; its key fields open next.</p>
    <div class="protos">
      {#each protocols as type (type)}
        <button type="button" class="proto" onclick={() => add(type)}>
          <b>{typeWord(type)}</b>
          <span class="t-meta">{TYPE_LABEL[type] ?? type}</span>
        </button>
      {/each}
    </div>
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
  .id {
    margin-left: 6px;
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
  .wide {
    grid-column: 1 / -1;
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .grp {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    padding-top: var(--s-3);
    border-top: 1px solid var(--line);
  }
  .grp:first-child {
    border-top: 0;
    padding-top: 0;
  }
  .grp h3 {
    margin: 0;
    font-size: var(--t-body);
  }
  .protos {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--s-2);
    margin-top: var(--s-3);
  }
  .proto {
    all: unset;
    box-sizing: border-box;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: var(--s-3);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    cursor: pointer;
  }
  .proto:hover {
    border-color: var(--navy-edge);
    background: var(--navy-tint);
  }
  .proto:focus-visible {
    outline: 2px solid var(--navy);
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
    .protos {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
