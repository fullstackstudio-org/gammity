<script lang="ts">
  // Component stories for the design system: not in the menu, shown to administrators only at
  // #/dev/components. One small usage example per shared component, used to review the visual
  // system in the browser (and for the screenshots of each design package).
  import AdvancedSection from '../lib/components/AdvancedSection.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import CopyField from '../lib/components/CopyField.svelte';
  import DateRange from '../lib/components/DateRange.svelte';
  import Drawer from '../lib/components/Drawer.svelte';
  import EmptyState, { type Art } from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import InlineEdit from '../lib/components/InlineEdit.svelte';
  import KeySettings from '../lib/components/KeySettings.svelte';
  import Modal from '../lib/components/Modal.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import SaveButtons from '../lib/components/SaveButtons.svelte';
  import StatusMark, { type MarkState } from '../lib/components/StatusMark.svelte';
  import StatusPill from '../lib/components/StatusPill.svelte';
  import Switch from '../lib/components/Switch.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import TestResult, { type TestOutcome } from '../lib/components/TestResult.svelte';
  import Toolbar from '../lib/components/Toolbar.svelte';
  import WizardDialog from '../lib/components/WizardDialog.svelte';
  import Autocomplete from '../lib/form/Autocomplete.svelte';
  import SearchableSelect, { type Choice } from '../lib/form/SearchableSelect.svelte';
  import { presetRange } from '../lib/components/DateRange.svelte';
  import { toasts } from '../lib/toast.svelte';

  const states: MarkState[] = ['onair', 'degraded', 'starting', 'idle', 'error', 'off'];
  const arts: { art: Art; title: string; text?: string; action?: string }[] = [
    { art: 'streams', title: 'No streams yet.', text: 'A stream takes one source and publishes it as HLS, UDP or SRT.', action: 'New stream' },
    { art: 'adapters', title: 'No DVB adapters.', action: 'Add adapter' },
    { art: 'softcams', title: 'No softcams.', action: 'Add softcam' },
    { art: 'epg', title: 'No EPG source.', action: 'Add EPG source' },
    { art: 'sessions', title: 'Nobody is watching.' },
    { art: 'all-clear', title: 'All 412 streams on air.' },
    { art: 'not-found', title: 'This page does not exist.' },
    { art: 'transcoded', title: 'No transcoded streams yet.' },
    { art: 'link', title: 'No link or cluster yet.' },
    { art: 'drm', title: 'No key providers yet.' },
    { art: 'users', title: 'No users yet.' },
    { art: 'peers', title: 'No peers.' },
    { art: 'upstreams', title: 'No upstreams.' },
    { art: 'mirrors', title: 'No rules.' },
    { art: 'media', title: 'No pictures yet.' },
    { art: 'profiles', title: 'No profiles yet.' },
    { art: 'multiplexes', title: 'No multiplexes.' },
    { art: 'cluster', title: 'This server is not part of a cluster.' },
    { art: 'archive', title: 'Nothing is recorded yet.' },
    { art: 'outputs', title: 'This stream has no outputs.' },
    { art: 'history', title: 'Nothing has been recorded yet.' },
    { art: 'logs', title: 'No log lines received yet.' },
    { art: 'capture', title: 'No capture device found.' },
  ];

  // Tabs.
  let tab = $state<'a' | 'b' | 'c'>('a');
  const tabItems = [
    { key: 'a' as const, label: 'Overview' },
    { key: 'b' as const, label: 'Inputs', count: 3 },
    { key: 'c' as const, label: 'Outputs', problems: 1 },
  ];

  // Form controls.
  let seg = $state('list');
  let chip = $state(true);
  let on = $state(true);

  // Select and autocomplete.
  const adapters: Choice[] = [
    { value: 'a1', title: 'Adapter 1', detail: 'DVB-S2 · Astra 19.2E · locked', status: 'onair' },
    { value: 'a2', title: 'Adapter 2', detail: 'DVB-S2 · no lock since 21:40', status: 'error' },
    { value: 'a3', title: 'Adapter 3', detail: 'DVB-T2 · tuning', status: 'starting' },
  ];
  let adapter = $state<string | undefined>('a1');
  const channels = ['npo1.nl', 'npo2.nl', 'npo3.nl', 'rtl4.nl', 'rtl5.nl', 'sbs6.nl', 'veronica.nl', 'net5.nl'];
  let channel = $state<string | undefined>('');
  async function suggest(q: string): Promise<Choice[]> {
    await new Promise((r) => setTimeout(r, 120));
    return channels.filter((c) => c.includes(q.toLowerCase())).map((value) => ({ value, detail: 'EPG channel' }));
  }

  // Key settings, advanced, inline edit.
  let name = $state('NPO 1 HD');
  let category = $state('News');
  let advOpen = $state(false);
  let editing = $state(false);
  let freq = $state('11778');

  // Save and test.
  let testing = $state(false);
  let result = $state<TestOutcome | null>(null);
  function runTest(ok: boolean) {
    testing = true;
    result = null;
    window.setTimeout(() => {
      testing = false;
      result = ok
        ? { ok: true, title: 'Test passed', numbers: [{ label: 'ECM answered', value: '3' }, { label: 'Latency', value: '42 ms' }], raw: '{"ecm":3,"ms":42}' }
        : { ok: false, title: 'Test failed: no answer from cam.example.net:15050 within 5 s', numbers: [{ label: 'Latency', value: '-' }], raw: 'connect: timed out' };
    }, 700);
  }

  // Dialogs.
  let dialog = $state(false);
  let drawer = $state(false);
  let wizard = $state(false);
  let step = $state(0);
  const steps = [
    { key: 'source', title: 'Source' },
    { key: 'name', title: 'Name' },
    { key: 'outputs', title: 'Outputs' },
    { key: 'review', title: 'Review' },
  ];
  let wizName = $state('');

  // Toolbar and date range.
  let query = $state('');
  let from = $state(presetRange('7d').from);
  let to = $state(presetRange('7d').to);
</script>

<PageHeader title="Components" plain />

<div class="pg dev">
  <section class="s">
    <h2>Type and colour</h2>
    <div class="type">
      <h1>Page title, 22 px</h1>
      <h2>Section heading, 16 px</h2>
      <p>Body text in Archivo at 14 px. The quick brown fox jumps over the lazy dog, 0123456789.</p>
      <p class="narrow">Semi-condensed for rows: NPO 1 HD, RTL 4, Veronica, 239.10.20.30:5000</p>
      <p class="t-meta">Meta line, 12.5 px: since 21:40, H.264, id npo1</p>
      <p><span class="num">1111</span> and <span>1111</span>: tabular digits on the left.</p>
      <p class="mono">PID 0x0100 · 239.1.1.1:5000 · {'{ "json": true }'}</p>
    </div>
    <div class="swatches">
      {#each ['--ink', '--ink-2', '--ink-3', '--navy', '--onair', '--warn', '--wait', '--alarm', '--off'] as v (v)}
        <span class="sw"><i style:background="var({v})"></i><span class="t-caption">{v.slice(2)}</span></span>
      {/each}
    </div>
  </section>

  <section class="s">
    <h2>Status</h2>
    <div class="row">
      {#each states as st (st)}<StatusMark status={st} />{/each}
    </div>
    <div class="row">
      <StatusPill state="onair" since="2 h 14 min" />
      <StatusPill state="error" since="since 21:40" />
      <StatusPill state="degraded" size="sm" since="CC 12/min" />
      <StatusPill state="starting" size="sm" />
    </div>
    <div class="row"><StatusPill /></div>
  </section>

  <section class="s">
    <h2>Buttons and controls</h2>
    <div class="row">
      <button type="button" class="btn primary">Primary</button>
      <button type="button" class="btn">Secondary</button>
      <button type="button" class="btn ghost">Ghost</button>
      <button type="button" class="btn danger">Danger</button>
      <button type="button" class="btn primary" disabled>Disabled</button>
      <button type="button" class="btn small"><Icon name="plus" size={14} /> Small</button>
      <button type="button" class="btn icon" aria-label="Restart"><Icon name="restart" size={16} /></button>
      <ConfirmButton label="Delete" danger onconfirm={() => toasts.show('warn', 'Deleted (story only).')} />
    </div>
    <div class="row">
      <input class="field" placeholder="Text field" aria-label="Text field" />
      <input class="field" value="Invalid value" aria-invalid="true" aria-label="Invalid field" />
      <input class="field" value="Disabled" disabled aria-label="Disabled field" />
      <select class="field" aria-label="Native select"><option>Native select</option><option>Second</option></select>
      <div class="seg">
        {#each ['list', 'compact', 'grid'] as v (v)}
          <button type="button" aria-pressed={seg === v} onclick={() => (seg = v)}>{v[0].toUpperCase() + v.slice(1)}</button>
        {/each}
      </div>
      <button type="button" class="chip" aria-pressed={chip} onclick={() => (chip = !chip)}>Degraded <span class="n">3</span></button>
      <span class="tag">news</span><span class="tag kind">UDP</span>
      <Switch checked={on} label="Always on" onchange={(v) => (on = v)} />
    </div>
    <Tabs items={tabItems} current={tab} href={(k) => `#/dev/components?t=${k}`} label="Story tabs" />
    <div class="row">
      <button type="button" class="btn" onclick={() => toasts.show('ok', 'Saved. Test passed: 3 ECM answered in 42 ms.')}>Toast: ok</button>
      <button type="button" class="btn" onclick={() => toasts.show('warn', 'The softcam answered slowly.')}>warn</button>
      <button type="button" class="btn" onclick={() => toasts.show('bad', 'No signal on input sat.')}>bad</button>
      <button type="button" class="btn" onclick={() => toasts.show('info', 'Config reloaded.')}>info</button>
    </div>
  </section>

  <section class="s wide">
    <h2>Table</h2>
    <div class="scrollx"><table class="tbl narrow">
      <thead><tr><th>Stream</th><th>Input</th><th class="r">Bit rate</th><th class="r">CC/min</th><th>State</th></tr></thead>
      <tbody>
        <tr><td><strong>NPO 1 HD</strong></td><td>DVB a1 · pnr 101</td><td class="r num">8.2 Mbit/s</td><td class="r num"></td><td><StatusMark status="onair" /></td></tr>
        <tr><td><strong>RTL 4</strong></td><td>UDP 239.10.1.4:5000</td><td class="r num">5.9 Mbit/s</td><td class="r num">12</td><td><StatusMark status="degraded" /></td></tr>
        <tr><td><strong>Veronica</strong></td><td>DVB a2 · pnr 305</td><td class="r num">0</td><td class="r num"></td><td><StatusMark status="error" /></td></tr>
      </tbody>
    </table></div>
  </section>

  <section class="s wide">
    <h2>Empty states and illustrations</h2>
    <div class="arts">
      {#each arts as a (a.art)}
        <EmptyState art={a.art} title={a.title} text={a.text}>
          {#if a.action}<button type="button" class="btn primary">{a.action}</button>{/if}
        </EmptyState>
      {/each}
    </div>
  </section>

  <section class="s">
    <h2>Select and autocomplete</h2>
    <label class="lbl" for="dev-ad">Adapter (rich rows: title, meta, status lamp)</label>
    <SearchableSelect id="dev-ad" options={adapters} bind:value={adapter} placeholder="Pick an adapter" creatable createLabel={(q) => `Create adapter “${q}”`} />
    <label class="lbl" for="dev-ch">EPG channel (autocomplete, async source)</label>
    <Autocomplete id="dev-ch" bind:value={channel} source={suggest} placeholder="Type to search" />
    <p class="t-meta">The lists are popovers: this paragraph does not move while they are open.</p>
  </section>

  <section class="s">
    <h2>Key settings, Advanced</h2>
    <KeySettings title="Stream">
      <div class="fld"><label for="k-name">Name</label><input id="k-name" class="field" bind:value={name} /></div>
      <div class="fld"><label for="k-cat">Category</label><input id="k-cat" class="field" bind:value={category} /></div>
      <div class="fld"><span class="lbl">Mode</span>
        <div class="seg"><button type="button" aria-pressed="true">Always on</button><button type="button" aria-pressed="false">On demand</button></div>
      </div>
      {#snippet actions()}<SaveButtons onsave={() => toasts.show('ok', 'Saved.')} />{/snippet}
    </KeySettings>
    <AdvancedSection bind:open={advOpen} changed={2} filterable storageKey="dev-components">
      {#snippet children(q)}
        {#each ['Description', 'DVR retention', 'Packages', 'Access override', 'Timeout (s)', 'Buffer (ms)'] as f (f)}
          {#if q === '' || f.toLowerCase().includes(q)}
            <div class="fld"><label for="adv-{f}">{f}</label><input id="adv-{f}" class="field" /></div>
          {/if}
        {/each}
      {/snippet}
    </AdvancedSection>
  </section>

  <section class="s">
    <h2>Save, test, result</h2>
    <div class="row">
      <SaveButtons onsave={() => toasts.show('ok', 'Saved.')} ontest={() => runTest(true)} {testing} />
      <SaveButtons onsave={() => toasts.show('ok', 'Saved.')} />
      <span class="t-meta">Without a test handler Save is the primary button.</span>
    </div>
    <TestResult {result} running={testing} />
    <div class="row"><button type="button" class="btn small" onclick={() => runTest(false)}>Show a failing test</button></div>
  </section>

  <section class="s">
    <h2>Copy field, inline edit</h2>
    <CopyField label="HLS address" value="https://tv.example.net/play/npo1/index.m3u8" />
    <InlineEdit label="Edit tuning" bind:editing onsave={() => ((editing = false), toasts.show('ok', 'Tuning saved.'))}>
      {#snippet summary()}<strong class="num">{freq} V 27500</strong> <span class="t-meta">DVB-S2 · 8PSK</span>{/snippet}
      <div class="fld"><label for="ie-f">Frequency (MHz)</label><input id="ie-f" class="field num" bind:value={freq} /></div>
      <div class="fld"><label for="ie-s">Symbol rate (kBd)</label><input id="ie-s" class="field num" value="27500" /></div>
    </InlineEdit>
  </section>

  <section class="s wide">
    <h2>Toolbar, date range</h2>
    <Toolbar bind:query placeholder="Search streams" searchLabel="Search streams" activeFilters={1}>
      {#snippet filters()}
        <label class="inl"><input type="checkbox" checked /> Only problems</label>
        <label class="inl"><input type="checkbox" /> Always on only</label>
      {/snippet}
      {#snippet trailing()}
        <div class="seg"><button type="button" aria-pressed="true">List</button><button type="button" aria-pressed="false">Grid</button></div>
      {/snippet}
      {#snippet primary()}<button type="button" class="btn primary"><Icon name="plus" size={16} /> New stream</button>{/snippet}
    </Toolbar>
    <DateRange bind:from bind:to />
    <p class="t-meta num">{from} to {to}</p>
  </section>

  <section class="s">
    <h2>Dialog, drawer, wizard</h2>
    <div class="row">
      <button type="button" class="btn" onclick={() => (dialog = true)}>Dialog</button>
      <button type="button" class="btn" onclick={() => (drawer = true)}>Drawer</button>
      <button type="button" class="btn" onclick={() => ((step = 0), (wizard = true))}>Wizard</button>
    </div>
  </section>
</div>

<Modal title="Delete stream npo1" bind:open={dialog}>
  <p>The stream and its outputs stop at once. Viewers are disconnected.</p>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (dialog = false)}>Cancel</button>
    <button type="button" class="btn danger solid" onclick={() => (dialog = false)}>Delete</button>
  {/snippet}
</Modal>

<Drawer title="Input 1" subtitle="DVB adapter a1" bind:open={drawer}>
  <KeySettings columns={2}>
    <div class="fld"><label for="dr-a">Adapter</label><input id="dr-a" class="field" value="a1" /></div>
    <div class="fld"><label for="dr-p">Service (pnr)</label><input id="dr-p" class="field num" value="101" /></div>
  </KeySettings>
  <AdvancedSection changed={0}>
    {#snippet children()}<div class="fld"><label for="dr-t">Timeout (s)</label><input id="dr-t" class="field num" value="10" /></div>{/snippet}
  </AdvancedSection>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (drawer = false)}>Cancel</button>
    <button type="button" class="btn primary" onclick={() => (drawer = false)}>Apply</button>
  {/snippet}
</Drawer>

<WizardDialog title="New stream" {steps} bind:step bind:open={wizard} onfinish={() => ((wizard = false), toasts.show('info', 'Review dialog would open here.'))} canNext={(i) => i !== 1 || wizName.trim() !== ''}>
  {#snippet children(i)}
    {#if i === 0}<p>Pick a source: DVB service, network address or file.</p>
    {:else if i === 1}
      <div class="fld"><label for="wz-n">Name</label><input id="wz-n" class="field" bind:value={wizName} placeholder="Next needs a name" /></div>
    {:else if i === 2}<p>Pick the outputs.</p>
    {:else}<p>Check what will be created, then review.</p>{/if}
  {/snippet}
</WizardDialog>

<style>
  .dev {
    padding-bottom: var(--s-7);
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--s-6) var(--s-7);
    align-items: start;
    max-width: 1280px;
  }
  .s {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    min-width: 0;
  }
  .s.wide {
    grid-column: 1 / -1;
  }
  .scrollx {
    overflow-x: auto;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3);
  }
  .type p,
  .type h1,
  .type h2 {
    margin: 0 0 var(--s-2);
  }
  .swatches {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-3);
  }
  .sw {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .sw i {
    display: block;
    width: 14px;
    height: 14px;
    border-radius: 4px;
  }
  .arts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
    gap: var(--s-4);
  }
  .fld {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
  }
  .fld label,
  .lbl {
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--ink-2);
  }
  .inl {
    display: inline-flex;
    align-items: center;
    gap: 7px;
  }
  @media (max-width: 900px) {
    .dev {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
