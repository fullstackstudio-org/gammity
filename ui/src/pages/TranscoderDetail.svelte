<script lang="ts">
  // One transcoder: its live state (pipeline, decoder, progress, renditions with their readers,
  // counters, the ffmpeg command), its settings, its logo and live text, and the ffmpeg log.
  import { auth } from '../lib/auth.svelte';
  import { errorText } from '../lib/api';
  import { bytes, clock, duration, int } from '../lib/format';
  import { reviewChangesOn } from '../lib/directsave';
  import { live } from '../lib/live.svelte';
  import { streamHref, transcoderHref, transcoderTabs, transcodersHref, type TranscoderTab } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import type { Caps } from '../lib/transcode/caps';
  import type { TranscodeEdit } from '../lib/transcode/edit.svelte';
  import { transcodeLive } from '../lib/transcode/live.svelte';
  import { SEPARATE_CREATES } from '../lib/transcode/overview';
  import { consumersOf, fpsText, idleHint, pipelineText, speedText } from '../lib/transcode/types';
  import FormScope from '../lib/form/FormScope.svelte';
  import FormSection from '../lib/form/FormSection.svelte';
  import AdvancedSection from '../lib/components/AdvancedSection.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import TranscodeBar from '../lib/components/transcode/TranscodeBar.svelte';
  import BurnLive from '../lib/components/transcode/BurnLive.svelte';
  import OverlaysSection from '../lib/components/transcode/OverlaysSection.svelte';
  import StateBadge from '../lib/components/transcode/StateBadge.svelte';
  import TranscoderForm from '../lib/components/transcode/TranscoderForm.svelte';

  let {
    s,
    id,
    tab,
    caps,
    onconvert,
  }: {
    s: TranscodeEdit;
    id: string;
    tab: TranscoderTab;
    caps: Caps;
    /** Offers "Convert to stream transcoding" (set when the config is clean and the person is an admin). */
    onconvert?: (id: string) => void;
  } = $props();

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  const status = $derived(transcodeLive.status(id));
  const index = $derived(s.indexOf('transcoders', id));
  const stored = $derived(((s.baseObj.transcoders as Obj[] | undefined) ?? []).some((t) => t.id === id));
  const entry = $derived(index >= 0 ? (s.draft.transcoders[index] as Obj) : null);
  const itemNode = $derived(s.nodeOf('transcoders'));
  const nodes = $derived<Record<string, any>>(s.model && itemNode ? (s.model.shape(itemNode).node.properties ?? {}) : {}); // eslint-disable-line @typescript-eslint/no-explicit-any
  const running = $derived(status?.state === 'running');

  let busy = $state(false);
  async function restart() {
    busy = true;
    try {
      await transcodeLive.restart(id);
      toasts.show('ok', `Transcoded stream ${id} restarting.`);
    } catch (e) {
      toasts.show('bad', `Transcoded stream ${id} not restarted: ${errorText(e)}`);
    } finally {
      busy = false;
    }
  }

  function remove() {
    s.remove('transcoders', id);
    window.location.hash = transcodersHref();
  }

  const tabItems = $derived(transcoderTabs.map((t) => ({ ...t, dirty: t.key === 'settings' && s.dirty })));
  const age = (ms: number | null | undefined) => (ms ? `${duration(Math.max(0, (Date.now() - ms) / 1000))} ago` : '-');
</script>

{#snippet tabsRow()}
  <Tabs items={tabItems} current={tab} href={(k) => transcoderHref(id, k)} label="Transcoded stream sections" />
{/snippet}

<PageHeader crumbs={[{ label: 'Transcoded streams', href: transcodersHref() }, { label: `Transcoded stream ${id}` }]} tabs={tabsRow}>
  {#snippet lead()}
    <div class="lead">
      <StateBadge state={status ? status.state : stored ? 'idle' : 'unsaved'} />
      {#if status?.reason}<span class="t-small">{status.reason}</span>{/if}
      <span class="sp"></span>
      {#if status && auth.canOperate}
        <ConfirmButton label="Restart" confirmText="Restart {id}?" {busy} onconfirm={restart}>
          {#snippet icon()}<Icon name="restart" size={14} />{/snippet}
        </ConfirmButton>
      {/if}
      {#if onconvert && stored}
        <button type="button" class="btn" onclick={() => onconvert(id)}>Convert to stream transcoding</button>
      {/if}
      {#if s.editable && entry}
        <ConfirmButton label="Delete" confirmText="Remove {id} from the config?" danger onconfirm={remove} />
      {/if}
    </div>
  {/snippet}
</PageHeader>

<div class="pg" class:stale={live.stale}>
  {#if !s.loaded}
    <div class="panel pad muted">{s.failure ? `Could not load the config: ${s.failure}` : 'Loading.'}</div>
  {:else if !entry && !status}
    <div class="panel pad">
      <p>There is no transcoded stream <span class="mono">{id}</span>.</p>
      <p class="t-small"><a href={transcodersHref()}>Back to the transcoded streams</a></p>
    </div>
  {:else}
    {#if tab === 'overview'}
      {#if !status}
        <div class="panel pad">
          {stored ? 'This server has not started the transcoded stream (no status yet).' : `This transcoded stream is not saved yet. ${reviewChangesOn() ? 'Review and save' : 'Save'} the changes to start it.`}
          {#if !stored}<p class="t-small">{SEPARATE_CREATES}</p>{/if}
        </div>
      {:else}
        {@const t = status}
        <dl class="figs" aria-label="State of the transcoded stream">
          <div>
            <dt>Pipeline</dt>
            <dd class="mono">{pipelineText(t)}</dd>
            <dd class="t-small">Decoder {t.decoder ?? '-'}</dd>
          </div>
          <div>
            <dt>Speed</dt>
            <dd class="fig num" class:warn={t.state === 'running' && (t.progress?.speed ?? 1) < 0.97}>{speedText(t.progress?.speed)}</dd>
            <dd class="t-small num">{fpsText(t.progress?.fps)} fps{t.progress?.bitrate_kbps != null ? `, ${Math.round(t.progress.bitrate_kbps)} kbit/s` : ''}</dd>
          </div>
          <div>
            <dt>Restarts</dt>
            <dd class="fig num" class:warn={t.restarts > 0}>{t.restarts}</dd>
            <dd class="t-small">{t.started_ms ? `Up ${duration((Date.now() - t.started_ms) / 1000)}` : `Since ${age(t.since_ms)}`}</dd>
          </div>
          <div>
            <dt>Frames</dt>
            <dd class="fig num">{t.progress?.frame != null ? int(t.progress.frame) : '-'}</dd>
            <dd class="t-small num">{t.progress?.drop_frames ?? 0} dropped, {t.progress?.dup_frames ?? 0} duplicated</dd>
          </div>
        </dl>

        {#if idleHint(t.state)}<div class="panel pad t-small">{idleHint(t.state)}</div>{/if}
        {#if t.retry_at_ms}<div class="panel pad t-small">Next start {clock(t.retry_at_ms)}.</div>{/if}
        {#if t.notes.length > 0 || t.sw_hops.length > 0}
          <div class="panel pad notes">
            {#each t.notes as n (n)}<p>{n}</p>{/each}
            {#if t.sw_hops.length > 0}<p><strong>Software hops:</strong> frames go through system memory at {t.sw_hops.join(', ')}.</p>{/if}
          </div>
        {/if}

        <section class="panel" aria-label="Renditions">
          <div class="panel-head">Renditions</div>
          <div class="scroll">
            <table class="tbl">
              <thead>
                <tr><th>Rendition</th><th>Encoder</th><th>Readers</th><th>Streams</th><th class="r">Output</th><th>Last output</th><th>Notes</th></tr>
              </thead>
              <tbody>
                {#each t.renditions as r (r.id)}
                  {@const users = consumersOf(live.configRaw, t.id, r.id)}
                  <tr>
                    <td><span class="tag kind">{r.id}</span></td>
                    <td class="mono">{r.encoder ?? '-'}</td>
                    <td class="num">{r.subscribers}</td>
                    <td>{#each users as u (u)}<a href={streamHref(u)}>{u}</a>{' '}{:else}<span class="muted">none</span>{/each}</td>
                    <td class="r num">{bytes(r.bytes)}{r.dropped_bytes > 0 ? `, ${bytes(r.dropped_bytes)} dropped` : ''}</td>
                    <td class="num">{r.last_output_ms ? age(r.last_output_ms) : '-'}</td>
                    <td class="t-small">{r.notes.join('; ') || '-'}</td>
                  </tr>
                {:else}
                  <tr><td colspan="7" class="empty">No renditions.</td></tr>
                {/each}
              </tbody>
            </table>
          </div>
        </section>

        <AdvancedSection title="Counters and command" storageKey="transcoder-overview">
          {#snippet children()}
            <h3>Counters</h3>
            <dl class="counters">
              {#each Object.entries(t.stats) as [k, v] (k)}<dt>{k.replaceAll('_', ' ')}</dt><dd class="num">{int(v)}</dd>{/each}
            </dl>
            <h3>ffmpeg command</h3>
            <pre class="cmd mono">{t.command.length > 0 ? `ffmpeg ${t.command.join(' ')}` : 'No command yet.'}</pre>
          {/snippet}
        </AdvancedSection>
      {/if}
    {:else if tab === 'settings'}
      {#if entry && index >= 0}
        <TranscoderForm {s} list="transcoders" {index} {caps} locked={stored} showOverlays={false} />
      {:else}
        <div class="panel pad">This transcoded stream is not in the config.</div>
      {/if}
    {:else if tab === 'overlays'}
      <div class="stack">
        <BurnLive {id} {running} />
        {#if entry && s.ctx}
          <FormScope ctx={s.ctx}>
            <div class="fs-list">
              <FormSection title="Logo and texts" intro="A logo and burned-in text, clocks and subtitles on the picture.">
                <OverlaysSection {s} base="transcoders[{index}]" {entry} {nodes} />
              </FormSection>
            </div>
          </FormScope>
        {:else}
          <div class="panel pad">This transcoded stream is not in the config, so its logo and texts cannot be edited.</div>
        {/if}
      </div>
    {:else if tab === 'logs'}
      <section class="panel" aria-label="ffmpeg log">
        <div class="panel-head">The last lines of ffmpeg</div>
        <div class="logbox mono" role="log" aria-live="off">
          {#each status?.log ?? [] as l (`${l.at_ms}/${l.text}`)}
            <div class="line"><span class="at">{clock(l.at_ms)}</span> {l.text}</div>
          {:else}
            <div class="empty">ffmpeg has printed nothing: {status ? 'warnings and errors show here.' : 'the transcoder has not started.'}</div>
          {/each}
        </div>
        <p class="t-small foot">Progress lines are left out; the last 50 other lines are kept. The server log has the rest.</p>
      </section>
    {/if}
  {/if}
  <TranscodeBar {s} />
</div>

<style>
  .lead {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px;
  }
  .sp {
    flex: 1;
  }
  .pad {
    padding: 14px 16px;
  }
  .pad p {
    margin: 0 0 4px;
  }
  .muted {
    color: var(--muted);
  }
  .warn {
    color: var(--caution);
  }
  .figs {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-4) var(--s-7);
    margin: 0;
  }
  .figs dt {
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--ink-2);
  }
  .figs dd {
    margin: 0;
  }
  .fig {
    font-size: var(--t-figure);
    line-height: 24px;
    font-weight: 600;
  }
  .scroll {
    overflow-x: auto;
  }
  .empty {
    padding: 20px 16px !important;
    color: var(--muted);
    text-align: center;
  }
  .notes p {
    margin: 2px 0;
    font-size: 13.5px;
  }
  h3 {
    margin: var(--s-2) 0 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .counters {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
    gap: 6px 20px;
    margin: 0;
    font-size: var(--t-body);
  }
  .counters dt {
    color: var(--ink-2);
    text-transform: capitalize;
  }
  .counters dd {
    margin: 0;
    text-align: right;
  }
  .cmd {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 1.5;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .logbox {
    max-height: 60vh;
    overflow: auto;
    padding: 10px 16px;
    font-size: 12.5px;
    line-height: 1.55;
  }
  .line {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .at {
    color: var(--muted);
    margin-right: 8px;
  }
  .foot {
    margin: 0;
    padding: 0 16px 12px;
  }
</style>
