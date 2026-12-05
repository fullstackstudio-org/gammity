<script lang="ts">
  import Toggle from '../../lib/components/Toggle.svelte';
  // The DVR tab of one stream: its recording settings as form sections (form/FormSection.svelte),
  // then the archive itself (Archive.svelte: state, timeline, player, clip export, catch-up
  // addresses). The settings are the stream's own `dvr` section; where the archives are written
  // and how much disk they may use together are server settings (Settings, Storage & DVR), shown
  // here as the value this stream inherits.
  import type { Node } from '../../lib/schema';
  import { live } from '../../lib/live.svelte';
  import { settingsHref } from '../../lib/router.svelte';
  import { hasValue } from '../../lib/streamkeys';
  import Field from '../../lib/form/Field.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import OwnFieldNote from './OwnFieldNote.svelte';
  import SettingsBoundary from './SettingsBoundary.svelte';
  import Archive from './Archive.svelte';
  import type { StreamState } from './state.svelte';

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);

  const model = $derived(s.ctx?.model);
  const dvrProps = $derived<Record<string, Node>>(model && s.props.dvr ? (model.shape(s.props.dvr).node.properties ?? {}) : {});
  const problems = (...paths: string[]) => paths.reduce((n, at) => n + (s.ctx?.under(at) ?? 0), 0);
  const dvr = $derived(s.draft?.dvr);
  /** The stream records: it has a `dvr` section that is not switched off. */
  const recording = $derived(!!dvr && dvr.enabled !== false);

  /** Recording on keeps what is set; on a stream without a section it starts one with a day of archive. */
  function setRecording(on: boolean) {
    if (!s.loaded || !s.editable || on === recording) return;
    if (on) {
      if (dvr) s.draft.dvr.enabled = undefined;
      else s.draft.dvr = { retention_h: 24 };
    } else if (st.cfg?.dvr) {
      // A stored archive stays on disk until its retention removes it; only the recorder stops.
      s.draft.dvr.enabled = false;
    } else {
      s.draft.dvr = undefined;
    }
  }

  /** How many of these settings hold a value. */
  const setCount = (keys: string[]) => keys.filter((k) => hasValue(dvr?.[k])).length;

  // What the server settings say (`settings.dvr`), with the defaults of the server.
  const global = $derived(((live.configRaw as { settings?: { dvr?: Record<string, unknown> } } | null)?.settings?.dvr ?? {}) as Record<string, unknown>);
  const globalDir = $derived(typeof global.dir === 'string' && global.dir !== '' ? global.dir : '<data dir>/dvr');
  const globalMinFree = $derived(typeof global.min_free_gb === 'number' ? global.min_free_gb : 5);
  const globalMaxSize = $derived(typeof global.max_size_gb === 'number' ? global.max_size_gb : null);
  const globalOnFull = $derived(global.on_full === 'pause' ? 'pause the recording' : 'delete the oldest recordings');
  const unbounded = $derived(recording && !hasValue(dvr?.retention_h) && !hasValue(dvr?.max_size_gb) && globalMaxSize === null);
  const guideOn = $derived(!!s.draft?.epg);

  // ---- programme files ----
  const filesProps = $derived<Record<string, Node>>(model && dvrProps.programme_files ? (model.shape(dvrProps.programme_files).node.properties ?? {}) : {});
  const files = $derived(dvr?.programme_files as Record<string, unknown> | undefined);
  const filesOn = $derived(!!files && files.enabled !== false);
  /** On starts a section with the defaults (TS, a week); off keeps a stored section but switches it off. */
  function setFiles(on: boolean) {
    if (!s.loaded || !s.editable || !dvr || on === filesOn) return;
    if (on) {
      if (files) s.draft.dvr.programme_files.enabled = undefined;
      else s.draft.dvr.programme_files = {};
    } else if ((st.cfg?.dvr as Record<string, unknown> | undefined)?.programme_files) {
      s.draft.dvr.programme_files.enabled = false;
    } else {
      s.draft.dvr.programme_files = undefined;
    }
  }
  const filesSet = (keys: string[]) => keys.filter((k) => hasValue(files?.[k])).length;
</script>

<SettingsBoundary {s}>
  <OwnFieldNote field="dvr" />
  <header class="tab-head">
    <h2 class="t-section">DVR</h2>
    <p class="t-meta">Records what this stream sends, so viewers can watch a programme again (catch-up) or from a moment ago (timeshift).</p>
  </header>

  {#if s.props.dvr}
    <div class="fs-list">
      <FormSection
        title="Recording"
        intro="Whether this stream is recorded into an archive on disk. Turning it off stops the recorder; what is already recorded stays until its depth runs out."
      >
        <div class="fs-grid" data-setting="dvr">
          <div class="fs-wide">
            <Toggle
              checked={recording}
              disabled={!s.editable}
              onchange={setRecording}
              label="Record this stream (DVR)"
              help={s.draft?.on_demand ? 'This stream starts on demand, so it is recorded only while it runs.' : undefined}
            />
          </div>
        </div>
      </FormSection>

      {#if dvr}
        <FormSection
          title="Archive depth"
          intro="How long recordings are kept and how big this stream's archive may grow. The oldest recordings are deleted first, in pieces of ten minutes."
          moreChanged={setCount(['segment_s'])}
          moreProblems={problems('dvr.segment_s')}
          moreKey="dvr-depth"
        >
          <div class="fs-grid">
            <div><Field node={dvrProps.retention_h} bind:value={s.draft.dvr.retention_h} path="dvr.retention_h" /></div>
            <div><Field node={dvrProps.max_size_gb} bind:value={s.draft.dvr.max_size_gb} path="dvr.max_size_gb" /></div>
          </div>
          {#if unbounded}
            <p class="help warn" role="note">Set the depth or a size limit: without one (and without a total size limit in the server settings) the config is refused.</p>
          {/if}
          {#snippet more()}
            {#if dvrProps.segment_s}
              <div class="fs-grid">
                <div><Field node={dvrProps.segment_s} bind:value={s.draft.dvr.segment_s} path="dvr.segment_s" /></div>
              </div>
            {/if}
          {/snippet}
        </FormSection>

        <FormSection
          title="Catch-up"
          intro="How far back viewers may go and how long a stretch they may play or export in one go. Applies from the next request; the recorder keeps running."
          moreChanged={setCount(['epg_padding_s', 'epg_padding_after_s', 'play'])}
          moreProblems={problems('dvr.epg_padding_s', 'dvr.epg_padding_after_s', 'dvr.play')}
          moreKey="dvr-catchup"
        >
          <div class="fs-grid">
            <div><Field node={dvrProps.max_event_h} bind:value={s.draft.dvr.max_event_h} path="dvr.max_event_h" /></div>
            <div><Field node={dvrProps.max_clip_h} bind:value={s.draft.dvr.max_clip_h} path="dvr.max_clip_h" /></div>
          </div>
          {#snippet more()}
            <div class="fs-grid">
              <div>
                <Field node={dvrProps.epg_padding_s} bind:value={s.draft.dvr.epg_padding_s} path="dvr.epg_padding_s" />
                {#if !guideOn}<p class="help">Needs the programme guide of this stream (Settings, Guide).</p>{/if}
              </div>
              {#if dvrProps.epg_padding_after_s}
                <div><Field node={dvrProps.epg_padding_after_s} bind:value={s.draft.dvr.epg_padding_after_s} path="dvr.epg_padding_after_s" /></div>
              {/if}
              <div class="fs-wide"><Field node={dvrProps.play} bind:value={s.draft.dvr.play} path="dvr.play" /></div>
            </div>
          {/snippet}
        </FormSection>

        {#if dvrProps.programme_files}
          <FormSection
            title="Programme files"
            intro="Writes every finished programme of the guide to a file of its own, cut from the archive with the padding set under Catch-up. Each new file is announced to the record.done hooks."
            moreChanged={filesSet(['dir', 'retention_h'])}
            moreProblems={problems('dvr.programme_files.dir', 'dvr.programme_files.retention_h')}
            moreKey="dvr-programme-files"
          >
            <div class="fs-grid" data-setting="programme_files">
              <div class="fs-wide">
                <Toggle
                  checked={filesOn}
                  disabled={!s.editable}
                  onchange={setFiles}
                  label="Write a file per programme"
                  help={guideOn ? undefined : 'Needs the programme guide of this stream (Settings, Guide).'}
                />
              </div>
              {#if filesOn && filesProps.format}
                <div><Field node={filesProps.format} bind:value={s.draft.dvr.programme_files.format} path="dvr.programme_files.format" /></div>
              {/if}
            </div>
            {#snippet more()}
              {#if files}
                <div class="fs-grid">
                  <div><Field node={filesProps.retention_h} bind:value={s.draft.dvr.programme_files.retention_h} path="dvr.programme_files.retention_h" /></div>
                  <div class="fs-wide"><Field node={filesProps.dir} bind:value={s.draft.dvr.programme_files.dir} path="dvr.programme_files.dir" /></div>
                </div>
              {:else}
                <p class="help">Turn on the programme files first.</p>
              {/if}
            {/snippet}
          </FormSection>
        {/if}

        <FormSection
          title="Protection"
          intro="Encrypts the recordings when they are played over HLS. The archive on disk stays clear."
          moreChanged={setCount(['allow_clear'])}
          moreProblems={problems('dvr.allow_clear')}
          moreKey="dvr-protection"
        >
          <div class="fs-grid">
            <div class="fs-wide"><Field node={dvrProps.encryption} bind:value={s.draft.dvr.encryption} path="dvr.encryption" /></div>
          </div>
          {#snippet more()}
            <div class="fs-grid">
              <div class="fs-wide"><Field node={dvrProps.allow_clear} bind:value={s.draft.dvr.allow_clear} path="dvr.allow_clear" /></div>
            </div>
          {/snippet}
        </FormSection>

        <FormSection
          title="Storage"
          intro="Where the archives are written and how much disk they may use together. These belong to the whole server, so every stream with a recording shares them."
        >
          <dl class="inherited" data-setting="dvr_storage">
            <div><dt>Folder</dt><dd class="mono">{globalDir}</dd></div>
            <div><dt>Free space kept</dt><dd>{globalMinFree} GB</dd></div>
            <div><dt>All archives together</dt><dd>{globalMaxSize === null ? 'No limit' : `At most ${globalMaxSize} GB`}</dd></div>
            <div><dt>When the disk is full</dt><dd>{globalOnFull[0].toUpperCase() + globalOnFull.slice(1)}</dd></div>
          </dl>
          <p class="help">This stream uses the server's values. Change them in <a href={settingsHref('storage')}>Settings › Storage &amp; DVR</a>; a new folder applies after a restart.</p>
        </FormSection>

        <FormSection
          title="Replication"
          intro="Takes recordings from another gammity over the link, so this server can answer catch-up for time it did not record itself. Leave empty to use only what this server records."
        >
          <div class="fs-grid">
            <div class="fs-wide"><Field node={dvrProps.sync} bind:value={s.draft.dvr.sync} path="dvr.sync" /></div>
          </div>
        </FormSection>
      {/if}
    </div>
  {/if}
</SettingsBoundary>

<section class="archive" aria-label="Archive">
  <h3 class="t-section">Archive</h3>
  <Archive {st} />
</section>

<style>
  .tab-head h2 {
    margin: 0 0 var(--s-1);
  }
  .tab-head p {
    margin: 0;
  }
  .archive {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    padding-top: var(--s-6);
    border-top: 1px solid var(--line);
  }
  .archive h3 {
    margin: 0;
  }
  .help {
    margin: 0;
    max-width: 62ch;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .warn {
    color: var(--warn);
  }
  .inherited {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: var(--s-3) var(--s-5);
    margin: 0;
  }
  .inherited dt {
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .inherited dd {
    margin: 2px 0 0;
    overflow-wrap: anywhere;
  }
</style>
