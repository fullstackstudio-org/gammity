<script lang="ts">
  // Processing of one stream: what happens to the transport stream between the input and the
  // outputs. Key settings are the program number, how PSI is made, the languages and the PIDs kept
  // or dropped; everything else (tables, service names, PID layout and mapping, SCTE-35,
  // timestamps, Simulcrypt scrambling) is the one Advanced section of the tab.
  import { labelOf } from '../../lib/schema';
  import { processingLines } from '../../lib/streamcfg';
  import { hasValue } from '../../lib/streamkeys';
  import Field from '../../lib/form/Field.svelte';
  import AdvancedSection from '../../lib/components/AdvancedSection.svelte';
  import KeySettings from '../../lib/components/KeySettings.svelte';
  import ScramblePanel from '../../lib/components/ScramblePanel.svelte';
  import SettingsBoundary from './SettingsBoundary.svelte';
  import type { StreamState } from './state.svelte';

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  const detail = $derived(st.detail);

  /** What the tab shows at once, in this order. */
  const KEY = ['set_pnr', 'languages'];
  $effect.pre(() => {
    if (!s.loaded || !s.draft) return;
    if (s.draft.processing === undefined || s.draft.processing === null) s.draft.processing = {};
    else if (s.draft.processing.psi === undefined || s.draft.processing.psi === null) s.draft.processing.psi = {};
  });
  const procProps = $derived(s.ctx && s.props.processing ? (s.ctx.model.shape(s.props.processing).node.properties ?? {}) : {});
  const psiNode = $derived(procProps.psi && s.ctx ? s.ctx.model.shape(procProps.psi).node : undefined);
  const advanced = $derived(Object.keys(procProps).filter((k) => !KEY.includes(k)));
  const changed = $derived(
    advanced.filter((k) => k !== 'psi' && hasValue(s.draft?.processing?.[k])).length + (hasValue(s.draft?.scramble) ? 1 : 0),
  );
  const matches = (key: string, q: string) => q === '' || key.includes(q) || labelOf(key).toLowerCase().includes(q);
  const summary = $derived(processingLines(st.cfg).join(' · '));
  const transcoded = $derived(
    ((s.draft?.inputs ?? []) as { type?: string; transcoder?: string }[]).filter((i) => i?.type === 'transcode' && i.transcoder).map((i) => i.transcoder as string),
  );
</script>

<SettingsBoundary {s}>
  {#if s.draft.processing?.psi}
  <section aria-label="Processing">
    <h2 class="t-section">Processing</h2>
    <p class="t-meta">What happens to the transport stream between the input and the outputs.{summary ? ` Now: ${summary}.` : ''}</p>
    {#if transcoded.length > 0}
      <p class="t-meta">
        Transcoded by
        {#each transcoded as t, i (t)}<a href="#/transcoders/{encodeURIComponent(t)}">{t}</a>{i < transcoded.length - 1 ? ', ' : ''}{/each}.
      </p>
    {/if}
  </section>

  <KeySettings columns={3}>
    <div data-setting="processing.set_pnr">
      <Field node={procProps.set_pnr} bind:value={s.draft.processing.set_pnr} path="processing.set_pnr" label="Program number" />
    </div>
    {#if psiNode?.properties?.mode}
      <div data-setting="processing.psi">
        <Field node={psiNode.properties.mode} bind:value={s.draft.processing.psi.mode} path="processing.psi.mode" label="PSI tables" />
      </div>
    {/if}
    <div class="wide" data-setting="processing.languages">
      <Field node={procProps.languages} bind:value={s.draft.processing.languages} path="processing.languages" label="Languages to keep" />
    </div>
  </KeySettings>

  <AdvancedSection storageKey="stream-processing" {changed} filterable>
    {#snippet children(q)}
      <div class="fgrid">
        {#each advanced as key (key)}
          {#if matches(key, q)}
            <div data-setting="processing.{key}" class:wide={['pid_map', 'service', 'scte35', 'psi', 'keep_pids', 'drop_pids'].includes(key)}>
              <Field node={procProps[key]} bind:value={s.draft.processing[key]} path="processing.{key}" skip={key === 'psi' ? ['mode'] : []} />
            </div>
          {/if}
        {/each}
      </div>
      {#if s.props.scramble && matches('scramble', q)}
        <div class="grp" data-setting="scramble">
          <h3>Scrambling</h3>
          <p class="t-meta">Scramble this stream with one or more CA systems. Every output of the stream is scrambled, so HLS, DASH and preview outputs are not possible while this is set.</p>
          {#if detail?.scramble}<ScramblePanel s={detail.scramble} title="Simulcrypt scrambling" />{/if}
          <Field node={s.props.scramble} bind:value={s.draft.scramble} path="scramble" label="Simulcrypt scrambling" />
        </div>
      {/if}
    {/snippet}
  </AdvancedSection>
  {/if}
</SettingsBoundary>

<style>
  h2 {
    margin: 0 0 var(--s-1);
  }
  p {
    margin: 0;
  }
  .fgrid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: var(--s-4);
    align-items: start;
  }
  .wide {
    grid-column: 1 / -1;
  }
  .grp {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    padding-top: var(--s-3);
    border-top: 1px solid var(--line);
  }
  .grp h3 {
    margin: 0;
    font-size: var(--t-body);
  }
</style>
