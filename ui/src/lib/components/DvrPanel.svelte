<script lang="ts">
  // The DVR archive of a stream (DVR tab): the state of the recorder, what is recorded (ranges,
  // size, dropped segments), the limits and, for administrators, deleting the archive up to a
  // time. The settings themselves are the form below it.
  import { api, errorText } from '../api';
  import type { DvrDeleted, StreamDvrInfo } from '../api-types';
  import { auth } from '../auth.svelte';
  import { bytes, dateTime, duration, int } from '../format';
  import { toasts } from '../toast.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Icon from './Icon.svelte';

  let { stream, name }: { stream: string; name: string } = $props();

  let info = $state<StreamDvrInfo | null>(null);
  let failure = $state<string | null>(null);
  let before = $state('');
  let deleting = $state(false);

  const path = $derived(`/streams/${encodeURIComponent(stream)}/dvr`);

  async function load() {
    try {
      info = await api.get<StreamDvrInfo>(path);
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  $effect(() => {
    void path;
    info = null;
    void load();
    const timer = setInterval(() => void load(), 3000);
    return () => clearInterval(timer);
  });

  const states: Record<StreamDvrInfo['state'], { label: string; tone: string; advice?: string }> = {
    recording: { label: 'Recording', tone: 'ok' },
    disk_full: {
      label: 'Disk full',
      tone: 'bad',
      advice: 'Recording has stopped and is retried every 10 seconds. Free space on the archive disk, or let gammity delete the oldest recordings (settings.dvr.on_full).',
    },
    error: { label: 'Error', tone: 'bad', advice: 'The archive cannot be written. Recording is retried every 10 seconds.' },
    paused: { label: 'Paused', tone: 'warn', advice: 'Not recording: the stream is off air, or the disk is under pressure with on_full set to pause.' },
    disabled: { label: 'Not recording', tone: 'idle' },
    starting: { label: 'Starting', tone: 'idle', advice: 'The recorder is starting; the archives are being recovered.' },
  };
  const view = $derived(info ? states[info.state] : null);

  /** The time typed in the field as Unix seconds, or null. */
  const beforeSeconds = $derived.by(() => {
    if (!before) return null;
    const ms = new Date(before).getTime();
    return Number.isFinite(ms) ? Math.floor(ms / 1000) : null;
  });

  async function remove() {
    if (beforeSeconds === null) return;
    deleting = true;
    try {
      const done = await api.delete<DvrDeleted>(`${path}?before=${beforeSeconds}`);
      toasts.show(
        'ok',
        done.extents === 0
          ? `Nothing of ${name} to delete before that time.`
          : `Deleted ${int(done.extents)} ${done.extents === 1 ? 'recording file' : 'recording files'} of ${name} (${bytes(done.bytes)}).`,
      );
      await load();
    } catch (e) {
      toasts.show('bad', `The archive was not trimmed: ${errorText(e)}`);
    } finally {
      deleting = false;
    }
  }

  function untilNow() {
    const d = new Date();
    d.setSeconds(0, 0);
    const pad = (n: number) => String(n).padStart(2, '0');
    before = `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }
</script>

<section class="panel dvr" aria-label="DVR archive of {name}">
  <div class="panel-head">
    <span class="title"><Icon name="logs" size={15} /> Archive</span>
    {#if view}<span class="state {view.tone}" data-dvr-state={info?.state}>{view.label}</span>{/if}
  </div>
  <div class="body">
    {#if failure && !info}
      <p class="advice">The archive is not available: {failure}</p>
    {:else if !info}
      <p class="muted" aria-busy="true">Loading the archive.</p>
    {:else}
      {#if view?.advice}<p class="advice">{view.advice}</p>{/if}
      {#if info.last_error && (info.state === 'error' || info.state === 'disk_full')}
        <p class="advice bad">Last error: {info.last_error}</p>
      {/if}
      <dl class="facts">
        <div>
          <dt>Archive from</dt>
          <dd class="num">{info.from_ms ? dateTime(info.from_ms) : 'Nothing recorded yet'}</dd>
        </div>
        <div>
          <dt>Until</dt>
          <dd class="num">{info.to_ms ? dateTime(info.to_ms) : '-'}</dd>
        </div>
        <div>
          <dt>Recorded</dt>
          <dd class="num">{duration(info.seconds)}</dd>
        </div>
        <div>
          <dt>Size on disk</dt>
          <dd class="num">{bytes(info.bytes)} <span class="t-small">in {int(info.extents)} {info.extents === 1 ? 'file' : 'files'}</span></dd>
        </div>
        <div>
          <dt>Dropped segments</dt>
          <dd class="num" class:warn={info.dropped_segments > 0}>
            {int(info.dropped_segments)}
            <span class="t-small">{info.queue_depth > 0 ? `${info.queue_depth} waiting to be written` : 'lost since start'}</span>
          </dd>
        </div>
        <div>
          <dt>Keeps</dt>
          <dd>
            {#if info.retention_h || info.max_size_gb}
              {#if info.retention_h}{duration(info.retention_h * 3600)}{/if}{#if info.retention_h && info.max_size_gb},
              {/if}{#if info.max_size_gb}at most {int(info.max_size_gb)} GB{/if}
            {:else}
              <span class="muted">Only the disk limits apply</span>
            {/if}
          </dd>
        </div>
      </dl>

      {#if info.ranges.length > 0}
        <h3>Recorded ranges</h3>
        <table class="tbl ranges">
          <thead>
            <tr><th>From</th><th>To</th><th class="r">Length</th></tr>
          </thead>
          <tbody>
            {#each info.ranges as r (r.from_ms)}
              <tr>
                <td class="num">{dateTime(r.from_ms)}</td>
                <td class="num">{dateTime(r.to_ms)}</td>
                <td class="num r">{duration((r.to_ms - r.from_ms) / 1000)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
        {#if info.ranges.length > 1}
          <p class="t-small">Between two ranges nothing was recorded (the stream was off air, or gammity was stopped).</p>
        {/if}
      {/if}

      {#if auth.canAdmin && info.bytes > 0}
        <h3>Delete recordings</h3>
        <div class="del">
          <label>
            <span class="t-label">Delete everything before</span>
            <input type="datetime-local" class="field" bind:value={before} aria-label="Delete the archive before" />
          </label>
          <button type="button" class="btn small" onclick={untilNow}>Now</button>
          <ConfirmButton
            label="Delete before…"
            confirmText="Delete the archive of {name} before {before.replace('T', ' ')}?"
            danger
            small
            busy={deleting}
            disabled={beforeSeconds === null}
            title={beforeSeconds === null ? 'Pick a time first' : 'Deletes the recording files that end before that time. This cannot be undone.'}
            onconfirm={remove}
          />
        </div>
        <p class="t-small">
          Files hold up to 10 minutes each and go whole: a file that reaches past the time stays, and so does the file being recorded.
        </p>
      {/if}
    {/if}
  </div>
</section>

<style>
  .dvr {
    margin-bottom: 12px;
  }
  .title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .state {
    font-weight: 600;
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--caution);
  }
  .bad {
    color: var(--alarm);
  }
  .idle {
    color: var(--muted);
  }
  .body {
    padding: 12px 16px 16px;
  }
  .advice {
    margin: 0 0 12px;
    font-size: 13px;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
    gap: 10px 20px;
    margin: 0 0 12px;
  }
  .facts dt {
    font-size: 12px;
    color: var(--muted);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  h3 {
    margin: 14px 0 6px;
    font-size: 13px;
    font-weight: 600;
  }
  .ranges {
    max-width: 520px;
  }
  .del {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 8px;
  }
  .del label {
    display: grid;
    gap: 3px;
  }
</style>
