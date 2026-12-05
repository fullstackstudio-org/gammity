<script lang="ts">
  // The failover settings, for every stream (`settings.failover`, the defaults) and for one stream
  // (`backup`, the overrides), in plain words: one sentence that says how failover works, then
  // "When does an input fail?" as switch rows with the number inline, how switching goes, the
  // backups, the start-up times and what happens when everything has failed. The part few people
  // touch sits under "More options".
  //
  // On a stream every value that is left empty follows the server default; the default shows as
  // the placeholder (or as the state of the switch). Changing a row writes the override, and
  // "Use the server default" on that row removes it again. Values equal to the default are not
  // stored, so the saved config only holds what the operator changed. The component edits `value`
  // in place; the page owns the draft and the save flow.
  import { getContext, type Snippet } from 'svelte';
  import { FORM, type FormContext } from '../form/context.svelte';
  import FallbackField from '../form/FallbackField.svelte';
  import MoreOptions from '../form/MoreOptions.svelte';
  import NumberField from './NumberField.svelte';
  import SettingRow from './SettingRow.svelte';
  import WhenFailedRows from './WhenFailedRows.svelte';
  import { fallbackMode, withMode } from '../fallback';

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  type F = Record<string, any>;

  let {
    value = $bindable(),
    path,
    scope,
    inherited,
    readonly = false,
    extra,
    extraChanged = 0,
    extraProblems = 0,
  }: {
    /** `settings.failover` or `backup` of a stream; undefined while nothing is set. */
    value: F | null | undefined;
    /** Where the object sits in the config (`settings.failover`, `backup`): the base of the data-setting and error paths. */
    path: string;
    scope: 'stream' | 'global';
    /** `settings.failover` as configured (on a stream: what an empty value follows). */
    inherited?: F | null;
    readonly?: boolean;
    /** More settings of the same group for "More options" (a stream: the hook that advises the input). */
    extra?: Snippet;
    extraChanged?: number;
    extraProblems?: number;
  } = $props();

  const ctx = getContext<FormContext>(FORM);
  const stream = $derived(scope === 'stream');
  const reason = $derived(readonly ? 'Settings cannot be changed right now' : undefined);

  /** The built-in defaults (crates/gammity-config/src/model/defaults.rs). */
  const DEF: Record<string, number> = {
    down_after_s: 5,
    return_after_s: 10,
    start_delay_s: 5,
    warm_grace_s: 10,
    low_bitrate_percent: 50,
    low_bitrate_s: 3,
    switch_settle_ms: 300,
    switch_max_wait_s: 10,
  };
  const DEF_FAIL_ON = ['no_data', 'no_psi'];
  /** Stored value = shown value × scale (`no_data_after_ms` is stored in ms and shown in seconds). */
  const SCALE: Record<string, number> = { no_data_after_ms: 1000 };
  /** What an empty field follows when the default depends on the input type (the help line lists the rest). */
  const TYPED: Record<string, number> = { no_data_after_ms: 2 };

  const CONDITIONS = ['no_data', 'no_psi', 'scrambled', 'cc_errors', 'low_bitrate'] as const;
  type Cond = (typeof CONDITIONS)[number];
  const COND_KEYS: Record<Cond, string[]> = {
    no_data: ['no_data_after_ms'],
    no_psi: [],
    scrambled: [],
    cc_errors: [],
    low_bitrate: ['low_bitrate_percent', 'low_bitrate_s'],
  };

  const COND_TITLE: Record<Cond, string> = {
    no_data: 'No data',
    no_psi: 'No program tables (PAT/PMT)',
    scrambled: 'Scrambled',
    cc_errors: 'Continuity errors',
    low_bitrate: 'Low bit rate',
  };
  const COND_HELP: Record<Cond, string> = {
    no_data: 'Nothing arrives. Default: 2 s for network inputs (HTTP, HLS, SRT, RTSP, RTMP), 1 s for UDP, DVB and files.',
    no_psi: 'The tables that say which video and audio the program has are missing, so a receiver cannot start it.',
    scrambled: 'The program is encrypted and cannot be descrambled, so viewers would see nothing.',
    cc_errors: '10 or more per second: packets are being lost on the way, so the picture breaks up.',
    low_bitrate: 'The bit rate drops below a share of its average over the last half minute: the source is struggling.',
  };
  const MODES = [
    { v: 'active', title: 'Automatic, with return', help: 'Switches when the input on air fails, and goes back to the best input once it is healthy again.' },
    { v: 'passive', title: 'Automatic, in turn', help: 'Moves on to the next input when the input on air fails, and stays there. It never goes back by itself.' },
    { v: 'disabled', title: 'Manual only', help: 'Never switches by itself: an operator picks the input on the stream page.' },
  ];
  const KEEP = { v: 'keep_last', title: 'Keep sending the last input', help: 'The outputs stay up and send whatever that input still delivers; the stream recovers by itself.' };
  const STOP = { v: 'stop', title: 'Stop the outputs', help: 'The outputs stop sending until an input is healthy again, so receivers see a clear loss of signal.' };
  // One question, one answer: the fallback is appended as the last input, so keep or stop only
  // matters once that fails too (docs/failover.md).
  const ON_FAILED = [
    { ...KEEP, tag: 'Default' },
    STOP,
    { v: 'picture', title: 'Show a picture', help: 'A still picture from the media library, sent after the last input of every stream.' },
    { v: 'video', title: 'Play a video', help: 'A clip from the media library, played in a loop.' },
    { v: 'stream', title: 'Switch to another stream', help: 'Another stream, sent after the last input of every stream.' },
  ];
  /** Keep or stop, for when the fallback itself fails as well (under More options). */
  const FALLBACK_FAILS = [KEEP, STOP];

  // ---- reading ----
  const own = (key: string): number | undefined => {
    const v = value?.[key];
    return typeof v === 'number' ? v / (SCALE[key] ?? 1) : undefined;
  };
  const inh = (key: string): unknown => (stream ? inherited?.[key] : undefined);
  /** What an empty number follows, as shown (undefined when there is no single number). */
  const followed = (key: string): number | undefined => {
    const v = inh(key);
    if (typeof v === 'number') return v / (SCALE[key] ?? 1);
    if (key in DEF) return DEF[key] / (SCALE[key] ?? 1);
    return key in TYPED ? TYPED[key] : undefined;
  };
  const inheritedFailOn = $derived<string[]>(Array.isArray(inh('fail_on')) ? (inh('fail_on') as string[]) : DEF_FAIL_ON);
  const failOn = $derived<string[]>(Array.isArray(value?.fail_on) ? value.fail_on : inheritedFailOn);
  const inhBool = (key: string): boolean => (typeof inh(key) === 'boolean' ? (inh(key) as boolean) : false);
  const boolOf = (key: string): boolean => (typeof value?.[key] === 'boolean' ? value[key] : inhBool(key));
  const mode = $derived<string>(value?.mode ?? 'active');
  const onFailed = $derived<string>(value?.on_all_failed ?? 'keep_last');
  const fbMode = $derived(fallbackMode(value?.fallback));
  const hasFallback = $derived(fbMode === 'picture' || fbMode === 'video' || fbMode === 'stream');
  /** The picked answer of "When every input has failed": the fallback when there is one, else keep or stop. */
  const failedChoice = $derived<string>(hasFallback ? fbMode : onFailed);
  const warmStandby = $derived(boolOf('warm_standby'));
  const warmDegraded = $derived(boolOf('warm_on_degraded'));
  const returnDim = $derived(stream && mode !== 'active');

  // ---- writing ----
  function put(key: string, v: unknown) {
    if (readonly) return;
    if (value === null || typeof value !== 'object') value = {};
    const f = value as F;
    if (v === undefined || v === null) delete f[key];
    else f[key] = v;
  }
  function putNumber(key: string, raw: string) {
    const text = raw.trim();
    if (text === '') return put(key, undefined);
    const n = Number(text);
    if (Number.isFinite(n)) put(key, Math.round(n * (SCALE[key] ?? 1)));
  }
  function setBool(key: string, next: boolean) {
    put(key, next === inhBool(key) ? undefined : next);
  }
  /** Stores the list of conditions, or nothing when it equals what is inherited. */
  function putFailOn(set: Set<string>) {
    const next = CONDITIONS.filter((x) => set.has(x));
    const same = next.length === inheritedFailOn.length && next.every((x) => inheritedFailOn.includes(x));
    put('fail_on', same || next.length === 0 ? undefined : next);
  }
  function setCond(c: Cond, on: boolean) {
    const set = new Set(failOn);
    if (on) set.add(c);
    else set.delete(c);
    if (set.size > 0) putFailOn(set);
  }
  const pickMode = (v: string) => put('mode', v === 'active' ? undefined : v);
  const pickOnFailed = (v: string) => put('on_all_failed', v === 'keep_last' ? undefined : v);
  /** Keep or stop clear the fallback; the other answers set it (and leave keep or stop for when it fails too). */
  function pickFailed(v: string) {
    if (v === 'keep_last' || v === 'stop') {
      put('fallback', undefined);
      pickOnFailed(v);
    } else {
      put('fallback', withMode(value?.fallback, v as 'picture' | 'video' | 'stream'));
    }
  }

  // ---- what differs from the default (to offer a reset per row) ----
  const condChanged = (c: Cond) =>
    (Array.isArray(value?.fail_on) && failOn.includes(c) !== inheritedFailOn.includes(c)) || COND_KEYS[c].some((k) => own(k) !== undefined);
  function resetCond(c: Cond) {
    for (const k of COND_KEYS[c]) put(k, undefined);
    if (!Array.isArray(value?.fail_on)) return;
    const set = new Set(failOn);
    if (inheritedFailOn.includes(c)) set.add(c);
    else set.delete(c);
    putFailOn(set);
  }
  const keysEdited = (keys: string[]) => keys.some((k) => value?.[k] !== undefined && value?.[k] !== null);
  const reset = (keys: string[]) => keys.forEach((k) => put(k, undefined));

  const messages = (key: string) => ctx?.at(`${path}.${key}`) ?? [];
  const problems = (...keys: string[]) => keys.reduce((n, k) => n + (ctx?.under(`${path}.${k}`) ?? 0), 0);

  const MORE = ['warm_on_degraded', 'warm_grace_s'];
  const moreChanged = $derived(
    MORE.filter((k) => value?.[k] !== undefined && value?.[k] !== null).length + (hasFallback && !stream && value?.on_all_failed != null ? 1 : 0) + extraChanged,
  );
  const moreProblems = $derived(problems(...MORE) + (hasFallback && !stream ? problems('on_all_failed') : 0) + extraProblems);
</script>

{#snippet errors(keys: string[])}
  {#each keys.flatMap((k) => messages(k)) as m (m)}
    <p class="err" role="alert">{m}</p>
  {/each}
{/snippet}

{#snippet nf(key: string, label: string, aria: string, step: string, unit: string, min: number, max?: number, off: boolean = false)}
  <NumberField
    {label}
    {aria}
    {unit}
    {step}
    {min}
    {max}
    value={own(key)}
    placeholder={followed(key) === undefined ? undefined : String(followed(key))}
    disabled={readonly || off}
    invalid={messages(key).length > 0}
    dataSetting="{path}.{key}"
    oninput={(raw) => putNumber(key, raw)}
  />
{/snippet}

<div class="fo">
  <p class="lead">A stream plays its first healthy input. When that input fails, it switches to the next one, and goes back when the higher one is healthy again.</p>

  <!-- When does an input fail? -->
  <section class="group" aria-label="When does an input fail?" data-setting="{path}.fail_on">
    <div>
      <h4 class="gtitle">When does an input fail?</h4>
      <div class="sub">An input counts as failed as soon as one of the switched-on conditions holds.</div>
    </div>
    <div class="rows">
      {#each CONDITIONS as c (c)}
        {@const on = failOn.includes(c)}
        {@const last = on && failOn.length === 1}
        <SettingRow
          dataSetting="{path}.cond.{c}"
          defaultOn={inheritedFailOn.includes(c)}
          title={COND_TITLE[c]}
          help={COND_HELP[c]}
          checked={on}
          disabledReason={reason ?? (last ? 'At least one condition must stay on' : undefined)}
          onchange={(next) => setCond(c, next)}
          changed={condChanged(c)}
          undo={() => resetCond(c)}
          {stream}
          {readonly}
          errors={COND_KEYS[c].flatMap((k) => messages(k))}
        >
          {#if c === 'no_data'}
            {@render nf('no_data_after_ms', 'Counts as failed after', 'No data: seconds before the input counts as failed', '0.1', 's', 0.2, 30)}
          {:else if c === 'low_bitrate'}
            {@render nf('low_bitrate_percent', 'Drops below', 'Low bit rate: percentage of the normal bit rate', '1', '%', 1, 99)}
            {@render nf('low_bitrate_s', 'For at least', 'Low bit rate: seconds below that share', '1', 's', 1)}
          {/if}
        </SettingRow>
      {/each}
    </div>
    {@render errors(['fail_on'])}
  </section>

  <!-- Switching -->
  <section class="group" aria-label="Switching">
    <div>
      <h4 class="gtitle">Switching</h4>
      <div class="sub">How long to wait, and how a switch is made without a break in the picture.</div>
    </div>
    <div class="rows">
      <SettingRow dataSetting="{path}.down_after_s" title="Switch to a backup after" help="The input on air must have failed for this long without a break. A blip that is shorter does not cause a switch." changed={keysEdited(['down_after_s'])} undo={() => reset(['down_after_s'])} {stream} {readonly} errors={messages('down_after_s')}>
        {@render nf('down_after_s', '', 'Switch to a backup: seconds the input must have failed', '1', 's', 1)}
      </SettingRow>
      <SettingRow dataSetting="{path}.return_after_s" title="Go back to a higher input after it is healthy for" help={`A higher input must be healthy for this long first. 0 goes back at once.${returnDim ? ' Only used by "Automatic, with return".' : ''}`} dim={returnDim} changed={keysEdited(['return_after_s'])} undo={() => reset(['return_after_s'])} {stream} {readonly} errors={messages('return_after_s')}>
        {@render nf('return_after_s', '', 'Go back to a higher input: seconds it must be healthy', '1', 's', 0)}
      </SettingRow>
      <SettingRow dataSetting="{path}.switch_settle_ms" title="New input must deliver data for" help="The new input must deliver data for this long before it goes on air, so one that stutters right after it starts is not switched to." changed={keysEdited(['switch_settle_ms'])} undo={() => reset(['switch_settle_ms'])} {stream} {readonly} errors={messages('switch_settle_ms')}>
        {@render nf('switch_settle_ms', '', 'Check the new input: milliseconds of data before it goes on air', '50', 'ms', 0, 10000)}
      </SettingRow>
      <SettingRow dataSetting="{path}.switch_max_wait_s" title="Wait for a keyframe at most" help="A switch happens on a keyframe so the picture stays clean. After this time it switches anyway." changed={keysEdited(['switch_max_wait_s'])} undo={() => reset(['switch_max_wait_s'])} {stream} {readonly} errors={messages('switch_max_wait_s')}>
        {@render nf('switch_max_wait_s', '', 'Wait for a keyframe: seconds', '1', 's', 1, 60)}
      </SettingRow>
    </div>
  </section>

  <!-- Backups -->
  <section class="group" aria-label="Backups">
    <div>
      <h4 class="gtitle">Backups</h4>
      <div class="sub">How the input on air is chosen, and whether the backups wait cold or run along.</div>
    </div>
    {#if stream}
      <div class="opts" role="radiogroup" aria-label="How the input on air is chosen" data-setting="{path}.mode">
        {#each MODES as m (m.v)}
          <button type="button" class="opt" class:sel={mode === m.v} role="radio" aria-checked={mode === m.v} disabled={readonly} onclick={() => pickMode(m.v)}>
            <span class="dot" aria-hidden="true"></span>
            <span class="otext">
              <span class="otitle">{m.title}{#if m.v === 'active'}<span class="tag" data-default>Default</span>{/if}</span>
              <span class="help">{m.help}</span>
            </span>
          </button>
        {/each}
      </div>
      {@render errors(['mode'])}
    {/if}
    <div class="rows">
      <SettingRow dataSetting="{path}.warm_standby" defaultOn={inhBool('warm_standby')} title="Keep every backup running (warm standby)" help="A switch is instant, but every backup receives its full stream all the time: its bandwidth and a little CPU. Off, a backup only starts when it is needed." checked={warmStandby} disabledReason={reason} onchange={(next) => setBool('warm_standby', next)} changed={keysEdited(['warm_standby'])} undo={() => reset(['warm_standby'])} {stream} {readonly} errors={messages('warm_standby')} />
    </div>
  </section>

  <!-- Starting -->
  <section class="group" aria-label="Starting">
    <div>
      <h4 class="gtitle">Starting</h4>
      <div class="sub">An input that has only just started is given time before it can count as failed.</div>
    </div>
    <div class="rows">
      <SettingRow dataSetting="{path}.initial_delay_s" title="Grace time after an input starts" help="Default by input type: UDP, SRT and files 5 s · HTTP and HLS 10 s · DVB 120 s." changed={keysEdited(['initial_delay_s'])} undo={() => reset(['initial_delay_s'])} {stream} {readonly} errors={messages('initial_delay_s')}>
        {@render nf('initial_delay_s', '', 'Grace time after an input starts: seconds', '1', 's', 0)}
      </SettingRow>
      <SettingRow dataSetting="{path}.start_delay_s" title="Start the backups after the input on air failed for" help={warmStandby ? 'Not used while every backup keeps running.' : 'A backup opens its source only after the input on air has failed this long, so a source that is paid for or rate limited stays untouched until it is needed.'} dim={warmStandby} changed={keysEdited(['start_delay_s'])} undo={() => reset(['start_delay_s'])} {stream} {readonly} errors={messages('start_delay_s')}>
        {@render nf('start_delay_s', '', 'Start the backups: seconds the input on air must have failed', '1', 's', 0)}
      </SettingRow>
    </div>
  </section>

  <!-- When every input has failed (a stream has its own section for it next to its inputs) -->
  {#if !stream}
  <section class="group" aria-label="When every input has failed">
    <div>
      <h4 class="gtitle">When every input has failed</h4>
      <div class="sub">What every stream does when no input works, unless it has a fallback of its own.</div>
    </div>
    <WhenFailedRows
      options={ON_FAILED}
      selected={failedChoice}
      onpick={pickFailed}
      label="When every input has failed"
      disabled={readonly}
      dataSetting="{path}.fallback"
    >
      {#snippet detail(v)}
        {#if v === 'picture' || v === 'video' || v === 'stream'}
          <FallbackField detailOnly bind:value={() => value?.fallback, (nv) => put('fallback', nv)} disabled={readonly} unsetLabel="None" modes={['unset', 'picture', 'video', 'stream']} />
        {/if}
      {/snippet}
    </WhenFailedRows>
    {@render errors(['fallback'])}
    {#if !hasFallback}{@render errors(['on_all_failed'])}{/if}
  </section>
  {/if}

  <MoreOptions changed={moreChanged} problems={moreProblems} storageKey="failover-{scope}">
    {#if hasFallback && !stream}
      <div class="group" data-setting="{path}.on_all_failed">
        <div>
          <h4 class="gtitle">If the fallback fails too</h4>
          <div class="sub">The fallback is the last input; this is what the outputs do when it fails as well.</div>
        </div>
        <WhenFailedRows options={FALLBACK_FAILS} selected={onFailed} onpick={pickOnFailed} label="If the fallback fails too" disabled={readonly} />
        {@render errors(['on_all_failed'])}
      </div>
    {/if}
    <div class="rows">
      <SettingRow dataSetting="{path}.warm_on_degraded" defaultOn={inhBool('warm_on_degraded')} title="Start a backup when the input on air degrades" help="Continuity errors or a low bit rate start the backup without switching, so a failure that follows is switched seamlessly. It costs one more input while it runs." checked={warmDegraded} disabledReason={reason} onchange={(next) => setBool('warm_on_degraded', next)} changed={keysEdited(['warm_on_degraded', 'warm_grace_s'])} undo={() => reset(['warm_on_degraded', 'warm_grace_s'])} {stream} {readonly} errors={[...messages('warm_on_degraded'), ...messages('warm_grace_s')]}>
        {@render nf('warm_grace_s', 'Keep it running for', 'Seconds a backup keeps running after the input on air recovered', '1', 's', 0)}
      </SettingRow>
    </div>
    {#if extra}{@render extra()}{/if}
  </MoreOptions>
</div>

<style>
  .fo {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
    min-width: 0;
  }
  .lead {
    margin: 0;
    color: var(--ink-2);
    line-height: 21px;
  }
  .group {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .gtitle {
    margin: 0;
    font-size: var(--t-body);
    line-height: 22px;
    font-weight: 600;
    color: var(--ink);
  }
  .sub,
  .help {
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .rows {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .opts {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .opt {
    all: unset;
    box-sizing: border-box;
    display: flex;
    align-items: flex-start;
    gap: var(--s-3);
    padding: var(--s-3);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    cursor: pointer;
  }
  .opt.sel {
    border-color: var(--navy);
  }
  .opt:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
  }
  .opt:disabled {
    cursor: default;
    opacity: 0.7;
  }
  .dot {
    flex: none;
    width: 16px;
    height: 16px;
    margin-top: 2px;
    box-sizing: border-box;
    border: 1.5px solid var(--ink-3);
    border-radius: 50%;
  }
  .opt.sel .dot {
    border: 5px solid var(--navy);
  }
  .otext {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .otitle {
    font-weight: 500;
    color: var(--ink);
  }
  .tag {
    margin-left: 8px;
    font-weight: 400;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .err {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--alarm);
  }
</style>
