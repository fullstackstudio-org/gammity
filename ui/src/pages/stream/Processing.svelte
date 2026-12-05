<script lang="ts">
  import Toggle from '../../lib/components/Toggle.svelte';
  // Processing of one stream: what happens to the transport stream between the input and the
  // outputs, as form sections (form/FormSection.svelte): the service receivers see, the audio and
  // subtitle languages, the PIDs, the program tables, ad markers, the timeline across input
  // switches and encryption. Each section shows the settings people change and keeps the rest
  // under its own "More options".
  import { live } from '../../lib/live.svelte';
  import { settingsHref } from '../../lib/nav';
  import { externalLine } from '../../lib/hookview';
  import { refOptions } from '../../lib/form/refs';
  import { typeWord } from '../../lib/streamkeys';
  import { processingLines } from '../../lib/streamcfg';
  import { hasValue } from '../../lib/streamkeys';
  import Field from '../../lib/form/Field.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import ScramblePanel from '../../lib/components/ScramblePanel.svelte';
  import CustomTables from '../../lib/components/CustomTables.svelte';
  import { entryProblems } from '../../lib/customtables';
  import { audioLanguages, liveAnalyzer, pidSuggestions, subtitleLanguages } from '../../lib/pidlangs';
  import SettingsBoundary from './SettingsBoundary.svelte';
  import type { Node } from '../../lib/schema';
  import type { StreamState } from './state.svelte';

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  const detail = $derived(st.detail);

  // The objects the fields bind into exist in the draft (empty ones are pruned on save).
  $effect.pre(() => {
    if (!s.loaded || !s.draft) return;
    if (s.draft.processing === undefined || s.draft.processing === null) {
      s.draft.processing = {};
      return;
    }
    const p = s.draft.processing;
    if (p.psi === undefined || p.psi === null) p.psi = {};
    if (p.service === undefined || p.service === null) p.service = {};
    if (p.languages === undefined || p.languages === null) p.languages = {};
  });

  // Suggestions from what the input delivers now (none when it is off air).
  const live_ = $derived(liveAnalyzer(detail?.inputs));
  const audioChoices = $derived(audioLanguages(live_));
  const subtitleChoices = $derived(subtitleLanguages(live_));
  const pidChoices = $derived(pidSuggestions(live_));

  // The PID fields offer the selector builder against the live PIDs of this stream.
  $effect(() => {
    const ctx = s.ctx;
    if (!ctx) return;
    ctx.pidStream = st.id;
    ctx.pidRules = () => ((s.draft?.processing?.pid_map ?? []) as { from?: unknown }[]).map((r) => r?.from);
    return () => {
      ctx.pidStream = undefined;
    };
  });

  const model = $derived(s.ctx?.model);
  const propsOf = (node: Node | undefined): Record<string, Node> => (model && node ? (model.shape(node).node.properties ?? {}) : {});
  const proc = $derived(propsOf(s.props.processing));
  const psi = $derived(propsOf(proc.psi));
  const service = $derived(propsOf(proc.service));
  const languages = $derived(propsOf(proc.languages));
  const scte35 = $derived(propsOf(proc.scte35));

  const p = $derived(s.draft?.processing);
  /** How many of these settings hold a value other than their default. */
  function setCount(obj: Record<string, unknown> | undefined, props: Record<string, Node>, keys: string[]): number {
    if (!obj || !model) return 0;
    return keys.filter((k) => hasValue(obj[k]) && props[k] && JSON.stringify(obj[k]) !== JSON.stringify(model.shape(props[k]).node.default)).length;
  }
  const problems = (...paths: string[]) => paths.reduce((n, at) => n + (s.ctx?.under(at) ?? 0), 0);

  const PSI_MORE = ['nit', 'eit', 'cat', 'tdt', 'tot', 'pat_interval_ms', 'pmt_interval_ms', 'sdt_interval_ms'];
  const psiMore = $derived(PSI_MORE.filter((k) => psi[k]));
  const CUSTOM = 'processing.psi.custom_tables';
  const customCount = $derived(((p?.psi?.custom_tables ?? []) as unknown[]).length);
  const customProblems = $derived(entryProblems(s.ctx?.issues ?? [], CUSTOM, customCount));

  const summary = $derived(processingLines(st.cfg).join(' · '));
  const transcoded = $derived(
    ((s.draft?.inputs ?? []) as { type?: string; transcoder?: string }[]).filter((i) => i?.type === 'transcode' && i.transcoder).map((i) => i.transcoder as string),
  );
  const regenerate = $derived((p?.psi?.mode ?? 'regenerate') === 'regenerate');

  // Ad markers: on means "operators may insert cues on this stream" (`scte35.insert`).
  const inserting = $derived(p?.scte35?.insert === true);
  /** Writes the ad marker settings; an empty object is left out (the hook of the ad breaks lives in the same object). */
  function putScte35(next: Record<string, unknown>) {
    s.draft.processing.scte35 = Object.keys(next).length > 0 ? next : undefined;
  }
  function setInserting(on: boolean) {
    const { insert: _insert, pid: _pid, ...rest } = (p?.scte35 ?? {}) as Record<string, unknown>;
    putScte35(on ? { ...(p?.scte35 ?? {}), insert: true } : rest);
  }
  // Ad breaks: ask a hook what to do with each one (`scte35.decide`).
  const decide = $derived(p?.scte35?.decide as { hook?: string; slate?: string | null } | null | undefined);
  const decideProps = $derived(propsOf(scte35.decide));
  const decideHooks = $derived(refOptions('scte35-hooks', s.ctx?.draftConfig?.() ?? live.configRaw));
  const inputIds = $derived(((s.draft?.inputs ?? []) as { id?: string; type?: string }[]).filter((i) => typeof i?.id === 'string' && i.id !== ''));
  function setDecide(on: boolean) {
    const rest = { ...((p?.scte35 ?? {}) as Record<string, unknown>) };
    if (on) rest.decide = { hook: decideHooks.length === 1 ? decideHooks[0].value : '' };
    else delete rest.decide;
    putScte35(rest);
  }
  function setSlate(id: string) {
    const d = { ...((p?.scte35?.decide ?? {}) as Record<string, unknown>) };
    if (id === '') delete d.slate;
    else d.slate = id;
    putScte35({ ...(p?.scte35 ?? {}), decide: d });
  }
  const decideLine = $derived(detail?.backup.external?.source === 'scte35' ? externalLine(detail.backup.external, live.now) : '');
  const decideProblems = $derived(problems('processing.scte35.decide'));
  const adBreaksGlobal = $derived(((live.configRaw as { settings?: { manual_ad_breaks?: boolean } } | null)?.settings?.manual_ad_breaks ?? false) === true);
</script>

<SettingsBoundary {s}>
  {#if p?.psi && p.service && p.languages}
    <header class="tab-head">
      <h2 class="t-section">Processing</h2>
      <p class="t-meta">
        What happens to the stream between the input and the outputs.{summary ? ` Now: ${summary}.` : ''}
        {#if transcoded.length > 0}
          Transcoded by
          {#each transcoded as t, i (t)}<a href="#/transcoders/{encodeURIComponent(t)}">{t}</a>{i < transcoded.length - 1 ? ', ' : ''}{/each}.
        {/if}
      </p>
    </header>

    <div class="fs-list">
      <FormSection
        title="Service"
        intro="The channel as receivers and set-top boxes see it: its program number, name and provider."
        moreChanged={setCount(p, proc, ['set_tsid', 'set_onid']) + setCount(p.service, service, ['type'])}
        moreProblems={problems('processing.set_tsid', 'processing.set_onid', 'processing.service.type')}
        moreKey="proc-service"
      >
        <div class="fs-grid">
          <div data-setting="processing.set_pnr">
            <Field node={proc.set_pnr} bind:value={s.draft.processing.set_pnr} path="processing.set_pnr" />
          </div>
          <div data-setting="processing.service">
            <Field node={service.name} bind:value={s.draft.processing.service.name} path="processing.service.name" />
          </div>
          <div>
            <Field node={service.provider} bind:value={s.draft.processing.service.provider} path="processing.service.provider" />
          </div>
        </div>
        {#snippet more()}
          <div class="fs-grid">
            <div><Field node={service.type} bind:value={s.draft.processing.service.type} path="processing.service.type" /></div>
            <div data-setting="processing.set_tsid"><Field node={proc.set_tsid} bind:value={s.draft.processing.set_tsid} path="processing.set_tsid" /></div>
            <div data-setting="processing.set_onid"><Field node={proc.set_onid} bind:value={s.draft.processing.set_onid} path="processing.set_onid" /></div>
          </div>
        {/snippet}
      </FormSection>

      <FormSection title="Audio and subtitles" intro="Which languages the output keeps, and in which order players list them. Leave a list empty to keep everything.">
        <div class="fs-grid" data-setting="processing.languages">
          <div class="fs-wide"><Field node={languages.audio} suggest={audioChoices} bind:value={s.draft.processing.languages.audio} path="processing.languages.audio" /></div>
          <div class="fs-wide"><Field node={languages.subtitle} suggest={subtitleChoices} bind:value={s.draft.processing.languages.subtitle} path="processing.languages.subtitle" /></div>
        </div>
      </FormSection>

      <FormSection
        title="PIDs"
        intro="Which elementary streams (video, audio, subtitles, data) go out, and under which PID numbers."
        moreChanged={setCount(p, proc, ['pid_layout', 'pid_map'])}
        moreProblems={problems('processing.pid_layout', 'processing.pid_map')}
        moreKey="proc-pids"
      >
        <div class="fs-grid">
          <div class="fs-wide" data-setting="processing.keep_pids">
            <Field node={proc.keep_pids} suggest={pidChoices} bind:value={s.draft.processing.keep_pids} path="processing.keep_pids" />
          </div>
          <div class="fs-wide" data-setting="processing.drop_pids">
            <Field node={proc.drop_pids} suggest={pidChoices} bind:value={s.draft.processing.drop_pids} path="processing.drop_pids" />
          </div>
        </div>
        {#snippet more()}
          <div class="fs-grid">
            <div data-setting="processing.pid_layout"><Field node={proc.pid_layout} bind:value={s.draft.processing.pid_layout} path="processing.pid_layout" /></div>
            <div class="fs-wide" data-setting="processing.pid_map"><Field node={proc.pid_map} bind:value={s.draft.processing.pid_map} path="processing.pid_map" /></div>
          </div>
        {/snippet}
      </FormSection>

      <FormSection
        title="Program tables"
        intro="The tables (PSI) that tell a receiver what is in the stream: programs, channel names, guide and time."
        moreChanged={setCount(p.psi, psi, psiMore) + (customCount > 0 ? 1 : 0)}
        moreProblems={psiMore.reduce((n, k) => n + problems(`processing.psi.${k}`), 0) + problems(CUSTOM)}
        moreKey="proc-psi"
      >
        <div class="fs-grid" data-setting="processing.psi">
          <div><Field node={psi.mode} bind:value={s.draft.processing.psi.mode} path="processing.psi.mode" /></div>
        </div>
        {#snippet more()}
          <div class="fs-grid">
            {#each psiMore as key (key)}
              <div class:fs-wide={key === 'tot'}><Field node={psi[key]} bind:value={s.draft.processing.psi[key]} path="processing.psi.{key}" /></div>
            {/each}
          </div>
          {#if psi.custom_tables}
            <div class="custom" data-setting={CUSTOM}>
              <h4 class="t-label">Custom tables</h4>
              {#if !regenerate && customCount === 0}
                <p class="help">Needs the program tables rebuilt (above).</p>
              {:else}
                <CustomTables
                  bind:value={s.draft.processing.psi.custom_tables}
                  editable={s.editable}
                  problems={customProblems.entries}
                  listProblems={customProblems.list}
                />
              {/if}
            </div>
          {/if}
        {/snippet}
      </FormSection>

      <FormSection
        title="Ad markers (SCTE-35)"
        intro="Ad markers in the input always pass through to the outputs. Here you choose whether operators may also start their own ad breaks."
        moreChanged={decide ? 1 : 0}
        moreProblems={decideProblems}
        moreKey="proc-scte35"
      >
        <div class="fs-grid" data-setting="processing.scte35">
          <div class="fs-wide">
            <Toggle
              checked={inserting}
              disabled={!s.editable}
              onchange={setInserting}
              label="Let operators insert ad breaks"
              help={'Adds "Ad break now" and "Return now" to the stream page, which send SCTE-35 markers so a downstream system can insert or skip ads. Off: only the markers of the input go out.'}
            >
              {#snippet aside()}
                {#if inserting && !adBreaksGlobal}<br /><span class="warn">Manual ad breaks are off for this server: turn them on in <a href="#/settings/defaults">Stream defaults</a> as well.</span>{/if}
                {#if inserting && !regenerate}<br /><span class="warn">Needs the program tables rebuilt (Program tables, above).</span>{/if}
              {/snippet}
            </Toggle>
          </div>
          {#if inserting && scte35.pid}
            <div><Field node={scte35.pid} bind:value={s.draft.processing.scte35.pid} path="processing.scte35.pid" /></div>
          {/if}
        </div>
        {#snippet more()}
          <div class="decide" data-setting="processing.scte35.decide">
            {#if !decide && decideHooks.length === 0}
              <p class="t-small">To ask a hook what to do with each ad break, first add the hook in <a href={settingsHref('hooks')}>Settings, Hooks</a>.</p>
            {:else}
              <Toggle
                checked={!!decide}
                disabled={!s.editable}
                onchange={setDecide}
                label="Ad breaks: ask a hook"
                help="Asked once per ad break: let it pass, show a slate, or switch to another input for the length of the break. The marker itself passes through unchanged."
              >
                {#snippet children()}
                  {#if decide}
                    <div class="fs-grid">
                      {#if decideProps.hook}<div><Field node={decideProps.hook} bind:value={s.draft.processing.scte35.decide.hook} path="processing.scte35.decide.hook" /></div>{/if}
                      <div>
                        <label class="lbl" for="scte35-slate">Input to show during a break</label>
                        <select id="scte35-slate" class="field" disabled={!s.editable} value={decide.slate ?? ''} onchange={(e) => setSlate(e.currentTarget.value)} data-setting="processing.scte35.decide.slate">
                          <option value="">None</option>
                          {#each inputIds as i (i.id)}<option value={i.id}>{i.id} ({typeWord(i.type)})</option>{/each}
                        </select>
                        <p class="help2">The answer "slate" switches to this input and back when the break ends.</p>
                      </div>
                      {#if decideProps.max_break_s}<div><Field node={decideProps.max_break_s} bind:value={s.draft.processing.scte35.decide.max_break_s} path="processing.scte35.decide.max_break_s" /></div>{/if}
                      {#if decideProps.params}<div class="fs-wide"><Field node={decideProps.params} bind:value={s.draft.processing.scte35.decide.params} path="processing.scte35.decide.params" /></div>{/if}
                    </div>
                  {/if}
                {/snippet}
              </Toggle>
              {#if decideLine}<p class="t-small" data-external-line>{decideLine}</p>{/if}
            {/if}
          </div>
        {/snippet}
      </FormSection>

      <FormSection title="Timestamps" intro="What the clock of the output does when the stream fails over to another input.">
        <div class="fs-grid" data-setting="processing.timestamps">
          <div><Field node={proc.timestamps} bind:value={s.draft.processing.timestamps} path="processing.timestamps" /></div>
        </div>
      </FormSection>

      <FormSection
        title="Encryption"
        intro="Conditional access: what happens to the encryption information of the input, and whether gammity scrambles the output itself."
        moreLabel="Scrambling"
        moreChanged={hasValue(s.draft?.scramble) ? 1 : 0}
        moreProblems={problems('scramble')}
        moreKey="proc-scramble"
      >
        <div class="fs-grid" data-setting="processing.ca">
          <div><Field node={proc.ca} bind:value={s.draft.processing.ca} path="processing.ca" /></div>
        </div>
        {#snippet more()}
          {#if s.props.scramble}
            <div class="scramble" data-setting="scramble">
              <p class="help">Scramble this stream with one or more CA systems (DVB Simulcrypt). Every output is then scrambled, so HLS, DASH and preview outputs are not possible.</p>
              {#if detail?.scramble}<ScramblePanel s={detail.scramble} title="Simulcrypt scrambling" />{/if}
              <Field node={s.props.scramble} bind:value={s.draft.scramble} path="scramble" label="Scramble with Simulcrypt" />
            </div>
          {/if}
        {/snippet}
      </FormSection>
    </div>
  {/if}
</SettingsBoundary>

<style>
  .tab-head h2 {
    margin: 0 0 var(--s-1);
  }
  .tab-head p {
    margin: 0;
  }
  .help {
    margin: 0;
    padding-left: 23px;
    max-width: 62ch;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .scramble .help {
    padding-left: 0;
  }
  .warn {
    color: var(--warn);
  }
  .custom {
    margin-top: var(--s-5);
  }
  .custom h4 {
    margin: 0 0 var(--s-2);
  }
  .decide {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .decide p {
    margin: 0;
    color: var(--ink-2);
  }
  .help2 {
    margin: var(--s-1) 0 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .scramble {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
</style>
