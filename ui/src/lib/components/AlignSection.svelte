<script lang="ts">
  // "Align across servers" on the Cluster tab of a stream (FormSection style): one switch, who to
  // align with, the shortest and the longest delay, the rest under More options. Under it the live
  // line of this server (state, delay, distance to the target, the reason in words) and a table of
  // every server that carries the channel, from the `align` topic. "Tighten" asks the decider for
  // the smallest delay that still fits everyone, after naming what it skips.
  import { onMount } from 'svelte';
  import { api, errorText } from '../api';
  import { liveLine, lagText, reasonText, secs, stateTone, stateWord, tightenText } from '../align';
  import { auth } from '../auth.svelte';
  import { hasValue } from '../streamkeys';
  import Field from '../form/Field.svelte';
  import FormSection from '../form/FormSection.svelte';
  import MoreOptions from '../form/MoreOptions.svelte';
  import { refOptions } from '../form/refs';
  import TagList from '../form/TagList.svelte';
  import { live } from '../live.svelte';
  import { toasts } from '../toast.svelte';
  import type { Node } from '../schema';
  import type { AlignRetargetResult } from '../api-types';
  import ConfirmButton from './ConfirmButton.svelte';
  import Toggle from './Toggle.svelte';
  import type { StreamState } from '../../pages/stream/state.svelte';

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  const detail = $derived(st.detail);

  onMount(() => {
    live.watchAlign();
    return () => live.unwatchAlign();
  });

  const nodes = $derived<Record<string, Node>>(s.ctx && s.props.align ? (s.ctx.model.shape(s.props.align).node.properties ?? {}) : {});
  const on = $derived(!!s.draft?.align);
  const align = $derived(s.draft?.align as Record<string, unknown> | undefined);

  /** The defaults a stream falls back on: `settings.align`, then the built-in ones. */
  const defaults = $derived.by(() => {
    const d = ((live.configRaw as { settings?: { align?: Record<string, unknown> } } | null)?.settings?.align ?? {}) as Record<string, unknown>;
    return { min_s: Number(d.min_s ?? 2), max_s: Number(d.max_s ?? 30) };
  });

  function setOn(next: boolean) {
    if (!s.loaded || !s.editable || next === on) return;
    s.draft.align = next ? {} : undefined;
  }

  // ---- who to align with ----
  const peers = $derived(refOptions('align-peers', live.configRaw));
  const withList = $derived(Array.isArray(align?.with) ? (align?.with as string[]) : []);
  /** The picker is open while names are chosen, or while the operator asked for it. */
  let picking = $state(false);
  const pick = $derived(picking || withList.length > 0);
  function chooseWith(list: boolean) {
    picking = list;
    if (!list && align) align.with = undefined;
  }

  const MORE = ['retarget', 'raise_after_s', 'tolerance_ms', 'slew_ppm', 'max_bitrate_mbps', 'cover_backups', 'key'];
  const moreChanged = $derived(MORE.filter((k) => hasValue(align?.[k])).length);
  const moreProblems = $derived(MORE.reduce((n, k) => n + (s.ctx?.under(`align.${k}`) ?? 0), 0) + (s.ctx?.under('align.with') ?? 0));

  // ---- the live part ----
  const a = $derived(detail?.align ?? null);
  const set = $derived(a ? (live.align?.sets.find((x) => x.key === a.key) ?? null) : null);
  const me = $derived(live.align?.node ?? null);
  const members = $derived(set?.members ?? []);
  const reason = $derived(a ? reasonText(a.reason, a.reason_ms) : '');
  const tighten = $derived(tightenText(set?.target_ms, members));
  const saved = $derived(!!st.cfg?.align);

  let busy = $state(false);
  async function doTighten() {
    busy = true;
    try {
      await api.post<AlignRetargetResult>(`/streams/${encodeURIComponent(st.id)}/align/retarget`, { action: 'tighten' });
      toasts.show('ok', 'Tightening the group. It takes effect within a few seconds.');
    } catch (e) {
      toasts.show('warn', errorText(e));
    } finally {
      busy = false;
    }
  }
</script>

{#snippet alignMore()}
  {#if align}
    <div class="fs-grid">
      {#if nodes.retarget}
        <div data-setting="align.retarget">
          <Field
            node={nodes.retarget}
            bind:value={align.retarget}
            path="align.retarget"
            label="When a server stays behind"
            help="Automatic: the group may move to a longer delay so that server can join. It never gets shorter by itself. Manual: only when you ask."
          />
        </div>
      {/if}
      {#if nodes.raise_after_s}
        <div data-setting="align.raise_after_s"><Field node={nodes.raise_after_s} bind:value={align.raise_after_s} path="align.raise_after_s" label="Raise the delay after a server was behind for" /></div>
      {/if}
      {#if nodes.tolerance_ms}
        <div data-setting="align.tolerance_ms"><Field node={nodes.tolerance_ms} bind:value={align.tolerance_ms} path="align.tolerance_ms" label="Counts as aligned within" /></div>
      {/if}
      {#if nodes.slew_ppm}
        <div data-setting="align.slew_ppm"><Field node={nodes.slew_ppm} bind:value={align.slew_ppm} path="align.slew_ppm" label="Largest clock correction" /></div>
      {/if}
      {#if nodes.max_bitrate_mbps}
        <div data-setting="align.max_bitrate_mbps"><Field node={nodes.max_bitrate_mbps} bind:value={align.max_bitrate_mbps} path="align.max_bitrate_mbps" label="Bit-rate cap of the buffer" /></div>
      {/if}
      {#if nodes.cover_backups}
        <div data-setting="align.cover_backups">
          <Field
            node={nodes.cover_backups}
            bind:value={align.cover_backups}
            path="align.cover_backups"
            label="Cover the delay of backup inputs"
            help="Holds the channel as much longer as the slowest input of this stream lags, so switching to it neither pauses nor skips. Costs that much more delay."
          />
        </div>
      {/if}
      {#if nodes.key}
        <div data-setting="align.key">
          <Field node={nodes.key} bind:value={align.key} path="align.key" label="Name of the channel in the group" help="Channels with the same name are the same channel on every server. Leave it empty to use the stream id." />
        </div>
      {/if}
    </div>
  {/if}
{/snippet}

{#if s.props.align}
  <FormSection
    title="Align across servers"
    intro="Servers that carry the same channel receive it at slightly different moments. Aligned servers hold it back, each by what it needs, and send the same picture at the same moment."
  >
    <div class="fs-grid" data-setting="align">
      <div class="fs-wide f-toggle">
        <Toggle
          checked={on}
          disabled={!s.editable}
          label="Play this channel at the same moment on every server"
          help="Each server buffers a little, so viewers on any server see the same picture at the same time."
          onchange={setOn}
        />
      </div>

      {#if on && align}
        <div class="fs-wide" data-setting="align.with">
          <span class="t-label" id="align-with-l">Align with</span>
          <div class="with" role="radiogroup" aria-labelledby="align-with-l">
            <label class="opt">
              <input type="radio" name="align-with" checked={!pick} disabled={!s.editable} onchange={() => chooseWith(false)} />
              <span>All servers that run this channel</span>
            </label>
            <label class="opt">
              <input type="radio" name="align-with" checked={pick} disabled={!s.editable} onchange={() => chooseWith(true)} />
              <span>Only these servers and groups</span>
            </label>
          </div>
          {#if pick}
            <div class="picker">
              <TagList
                bind:items={() => withList, (v) => (align.with = (v ?? []).map(String))}
                id="align-with"
                label="Servers and groups to align with"
                options={peers}
                free={false}
                placeholder="Pick a server or a group"
                disabled={!s.editable}
              />
            </div>
            {#if peers.length === 0}<p class="help">This server has no cluster yet, so there is nobody to pick.</p>{/if}
          {/if}
        </div>

        {#if nodes.min_s}
          <div data-setting="align.min_s">
            <Field
              node={nodes.min_s}
              bind:value={align.min_s}
              path="align.min_s"
              label="Shortest delay"
              help="The server that receives the channel last plays it with this delay (seconds). Every other server holds it back a little longer."
              placeholder={String(defaults.min_s)}
            />
          </div>
        {/if}
        {#if nodes.max_s}
          <div data-setting="align.max_s">
            <Field
              node={nodes.max_s}
              bind:value={align.max_s}
              path="align.max_s"
              label="Longest delay"
              help="The most any server holds the channel to wait for the others (seconds). A server that would need more plays ahead of the group instead."
              placeholder={String(defaults.max_s)}
            />
          </div>
        {/if}
      {/if}
    </div>


    {#if on}
      <MoreOptions changed={moreChanged} problems={moreProblems} storageKey="stream-align">{@render alignMore()}</MoreOptions>
    {/if}

    {#if on && !saved}
      <p class="help" data-align="unsaved">Save to start aligning. The state of every server shows here afterwards.</p>
    {:else if on && a}
      <div class="live" data-align="live">
        <p class="line">
          <span class="state {stateTone(a.state)}" data-align="state">{stateWord(a.state)}</span>
          <span data-align="line">{liveLine(a)}</span>
        </p>
        {#if reason && a.state !== 'aligned'}<p class="help" data-align="reason">{reason}</p>{/if}

        {#if set}
          <p class="t-meta set" data-align="set">
            {#if set.target_ms != null}The group sends {secs(set.target_ms)} after the earliest server.{/if}
            {#if set.spread_ms != null} The servers differ by {Math.round(Math.abs(set.spread_ms))} ms.{/if}
          </p>
          <table class="tbl stack members" aria-label="Servers in this group">
            <thead>
              <tr>
                <th scope="col">Server</th>
                <th scope="col" class="r">Delay</th>
                <th scope="col" class="r">Lag</th>
                <th scope="col">State</th>
              </tr>
            </thead>
            <tbody>
              {#each members as m (m.node)}
                <tr data-member={m.node} data-state={m.present ? m.state : 'absent'}>
                  <td data-label="Server" class="first">{m.node}{#if m.node === me}<span class="t-meta me">(this server)</span>{/if}</td>
                  {#if m.present}
                    <td data-label="Delay" class="r">{secs(m.delay_ms)}</td>
                    <td data-label="Lag" class="r">{lagText(m.lag_ms)}</td>
                    <td data-label="State">
                      <span class="state {stateTone(m.state)}">{stateWord(m.state)}</span>
                      {#if m.reason}<span class="t-meta"> {reasonText(m.reason)}</span>{/if}
                    </td>
                  {:else}
                    <td data-label="Delay" class="r">-</td>
                    <td data-label="Lag" class="r">{m.lag_ms != null ? lagText(m.lag_ms) : '-'}</td>
                    <td data-label="State"><span class="state muted">{stateWord('absent')}</span></td>
                  {/if}
                </tr>
              {/each}
            </tbody>
          </table>
          {#if auth.canOperate}
            <div class="actions">
              <ConfirmButton
                label="Tighten"
                confirmText={tighten.title}
                detail={tighten.detail}
                actionLabel="Tighten"
                {busy}
                disabled={!s.editable}
                onconfirm={doTighten}
              />
              <span class="t-meta">Moves the group to the smallest delay that fits the servers that are here.</span>
            </div>
          {/if}
        {/if}
      </div>
    {/if}
  </FormSection>
{/if}

<style>
  .f-toggle {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .help {
    margin: 0;
    max-width: 62ch;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .with {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-top: 4px;
  }
  .opt {
    display: flex;
    align-items: center;
    gap: 8px;
    cursor: pointer;
  }
  .opt input {
    accent-color: var(--navy);
    margin: 0;
  }
  .picker {
    margin-top: var(--s-2);
    max-width: 520px;
  }
  .live {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    margin-top: var(--s-4);
    padding-top: var(--s-4);
    border-top: 1px solid var(--line);
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--s-3);
    margin: 0;
  }
  .set {
    margin: 0;
  }
  .state {
    font-weight: 600;
    white-space: nowrap;
  }
  .state.ok {
    color: var(--onair);
  }
  .state.warn {
    color: var(--warn);
  }
  .state.bad {
    color: var(--alarm);
  }
  .state.muted {
    color: var(--ink-2);
  }
  .me {
    margin-left: 6px;
    font-weight: 400;
  }
  .members {
    max-width: 720px;
  }
  .actions {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
</style>
