<script lang="ts">
  // The settings of quality monitoring, for one stream (`quality`, overrides) and for every
  // stream (`settings.quality`, the defaults), in plain words: one switch for the whole check,
  // then the picture and the sound with a sentence per check and its main number inline. How
  // the checks run (modes, intervals, PIDs, languages) sits under "More options".
  //
  // On a stream every value that is left empty follows the server default; the default shows as
  // the placeholder. Typing writes the override. Empty values are not stored, so the saved config
  // only holds what the operator changed. The component edits `value` in place; the page owns the
  // draft and the save flow.
  import { getContext } from 'svelte';
  import type { Node } from '../schema';
  import { FORM, type FormContext } from '../form/context.svelte';
  import Field from '../form/Field.svelte';
  import MoreOptions from '../form/MoreOptions.svelte';
  import type { Choice } from '../form/SearchableSelect.svelte';
  import { hasValue } from '../streamkeys';
  import Switch from './Switch.svelte';

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  type Q = Record<string, any>;

  let {
    value = $bindable(),
    path,
    scope,
    inherited,
    props,
    readonly = false,
    languageChoices = [],
  }: {
    /** `quality` of a stream or `settings.quality`; undefined while nothing is set. */
    value: Q | null | undefined;
    /** Where the object sits in the config (`quality`, `settings.quality`): the base of the data-setting and error paths. */
    path: string;
    scope: 'stream' | 'global';
    /** `settings.quality` as configured (on a stream: what an empty value follows). */
    inherited?: Q | null;
    /** The schema nodes of the properties of the object (for the PID and language lists). */
    props: Record<string, Node>;
    readonly?: boolean;
    /** The languages of the audio tracks in the input, to pick from. */
    languageChoices?: Choice[];
  } = $props();

  const ctx = getContext<FormContext>(FORM);
  const stream = $derived(scope === 'stream');
  const reason = $derived(readonly ? 'Settings cannot be changed right now' : undefined);

  /** The built-in defaults (crates/gammity-config/src/model/quality.rs). */
  const DEF = {
    video: 'keyframes',
    audio: 'loudness',
    keyframe_interval_s: 2,
    black: { threshold: 0.1, min_duration_s: 2 },
    freeze: { min_duration_s: 5 },
    silence: { threshold_db: -60, min_duration_s: 5 },
    loudness: { target_lufs: -23, tolerance_lu: 5, min_duration_s: 10 },
  } as const;

  type Group = 'black' | 'freeze' | 'silence' | 'loudness';

  const own = (group: Group, key: string): number | undefined => {
    const v = value?.[group]?.[key];
    return typeof v === 'number' ? v : undefined;
  };
  /** What an empty value follows: the server default on a stream, the built-in default otherwise. */
  const fallback = (group: Group, key: string): number => {
    const inh = stream ? inherited?.[group]?.[key] : undefined;
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    return typeof inh === 'number' ? inh : (DEF[group] as any)[key];
  };

  /** Writes a value into the object (undefined removes it and drops a group that became empty). */
  function put(group: Group | null, key: string, v: unknown) {
    if (readonly) return;
    if (value === null || typeof value !== 'object') value = {};
    const q = value as Q;
    if (group) {
      if (v === undefined) {
        if (q[group]) delete q[group][key];
        if (q[group] && Object.keys(q[group]).length === 0) delete q[group];
        return;
      }
      if (!q[group] || typeof q[group] !== 'object') q[group] = {};
      q[group][key] = v;
    } else if (v === undefined) delete q[key];
    else q[key] = v;
  }

  function putNumber(group: Group, key: string, raw: string) {
    const text = raw.trim();
    if (text === '') return put(group, key, undefined);
    const n = Number(text);
    if (Number.isFinite(n)) put(group, key, n);
  }

  // ---- the state in force ----
  const defaultOn = $derived(Boolean(inherited?.enabled));
  const on = $derived(stream ? (value?.enabled ?? defaultOn) : Boolean(value?.enabled));
  const inhVideo = $derived<string>((stream ? inherited?.video : undefined) ?? DEF.video);
  const inhAudio = $derived<string>((stream ? inherited?.audio : undefined) ?? DEF.audio);
  const video = $derived<string>(value?.video ?? inhVideo);
  const audio = $derived<string>(value?.audio ?? inhAudio);
  const pictureOn = $derived(video !== 'off');
  const soundOn = $derived(audio !== 'off');
  const loudnessOn = $derived(audio === 'loudness');

  function setEnabled(v: boolean | undefined) {
    put(null, 'enabled', stream ? v : v ? true : undefined);
  }
  function setPicture(next: boolean) {
    put(null, 'video', next ? (inhVideo === 'off' ? 'keyframes' : undefined) : 'off');
  }
  function setSound(next: boolean) {
    put(null, 'audio', next ? (inhAudio === 'off' ? 'loudness' : undefined) : 'off');
  }
  function setLoudness(next: boolean) {
    put(null, 'audio', next ? (inhAudio === 'loudness' ? undefined : 'loudness') : inhAudio === 'silence' ? undefined : 'silence');
  }

  const defaultWord = $derived(defaultOn ? 'on' : 'off');
  const intro = $derived(
    stream
      ? value?.enabled === undefined || value?.enabled === null
        ? `Uses the server default: ${defaultWord}.`
        : value.enabled
          ? 'Checked, whatever the server default is.'
          : 'Not checked, whatever the server default is.'
      : 'Applies to every stream, unless a stream turns it on or off itself.',
  );

  /** Whether a group has a value of its own (to offer "Reset"). */
  const edited = (group: Group, keys: string[]) => keys.some((k) => own(group, k) !== undefined);
  function reset(group: Group, keys: string[]) {
    for (const k of keys) put(group, k, undefined);
  }

  const problems = (...paths: string[]) => paths.reduce((n, p) => n + (ctx?.under(`${path}.${p}`) ?? 0), 0);
  const messages = (p: string) => ctx?.at(`${path}.${p}`) ?? [];

  const MORE = ['video', 'audio', 'keyframe_interval_s', 'video_pid', 'audio_pids', 'audio_languages'];
  const moreChanged = $derived(
    MORE.filter((k) => hasValue(value?.[k])).length + (own('black', 'threshold') !== undefined ? 1 : 0),
  );
  const moreProblems = $derived(problems(...MORE, 'black.threshold'));

  function pick(e: Event & { currentTarget: HTMLSelectElement }, key: 'video' | 'audio') {
    put(null, key, e.currentTarget.value === '' ? undefined : e.currentTarget.value);
  }
</script>

{#snippet num(group: Group, key: string, label: string, step: string, unit: string, off: boolean)}
  <span class="num" data-setting="{path}.{group}.{key}">
    <input
      class="field compact in"
      type="number"
      inputmode="decimal"
      {step}
      aria-label={label}
      aria-invalid={messages(`${group}.${key}`).length > 0 ? 'true' : undefined}
      placeholder={String(fallback(group, key))}
      value={own(group, key) ?? ''}
      disabled={readonly || off}
      oninput={(e) => putNumber(group, key, e.currentTarget.value)}
    />
    <span class="unit">{unit}</span>
  </span>
{/snippet}

{#snippet note(group: Group, keys: string[])}
  <span class="meta">
    {#if edited(group, keys)}
      {stream ? 'Set for this stream' : 'Changed'}
      {#if !readonly}<button type="button" class="link" onclick={() => reset(group, keys)}>{stream ? 'Use the server default' : 'Use the default'}</button>{/if}
    {:else}
      {stream ? 'Server default' : 'Default'}
    {/if}
  </span>
{/snippet}

{#snippet errors(group: Group, keys: string[])}
  {#each keys.flatMap((k) => messages(`${group}.${k}`)) as m (m)}
    <p class="err" role="alert">{m}</p>
  {/each}
{/snippet}

<div class="q">
  <div class="top" data-setting="{path}.enabled">
    <div class="top-text">
      <div class="title">Check picture and sound</div>
      <div class="sub">{intro}</div>
    </div>
    {#if stream}
      <div class="seg" role="group" aria-label="Check picture and sound">
        {#each [[undefined, 'Follow default'], [true, 'On'], [false, 'Off']] as [v, text] (text)}
          <button type="button" aria-pressed={(value?.enabled ?? undefined) === v} disabled={readonly} onclick={() => setEnabled(v as boolean | undefined)}>{text}</button>
        {/each}
      </div>
    {:else}
      <Switch checked={on} label="Check picture and sound" disabledReason={reason} onchange={(next) => setEnabled(next)} />
    {/if}
  </div>

  <div class="fold" class:open={on} inert={!on}>
    <div class="clip">
      <section class="group" aria-label="Picture" data-setting="{path}.video">
        <div class="ghead">
          <div>
            <div class="gtitle">Picture</div>
            <div class="sub">Looks at the video for a black or a frozen picture.</div>
          </div>
          <Switch checked={pictureOn} label="Check the picture" disabledReason={reason} onchange={setPicture} />
        </div>
        <div class="fold" class:open={pictureOn} inert={!pictureOn}>
          <div class="clip">
            <div class="rows">
              <div class="row" data-setting="{path}.black">
                <div class="rtitle">Black picture</div>
                <div class="sentence">
                  Report when the picture is black for {@render num('black', 'min_duration_s', 'Black picture: seconds before it is reported', '0.5', 's', !pictureOn)}
                </div>
                {@render note('black', ['min_duration_s'])}
                {@render errors('black', ['min_duration_s', 'threshold'])}
              </div>
              <div class="row" data-setting="{path}.freeze">
                <div class="rtitle">Frozen picture</div>
                <div class="sentence">
                  Report when the picture does not change for {@render num('freeze', 'min_duration_s', 'Frozen picture: seconds before it is reported', '0.5', 's', !pictureOn)}
                </div>
                {@render note('freeze', ['min_duration_s'])}
                {@render errors('freeze', ['min_duration_s'])}
              </div>
            </div>
          </div>
        </div>
      </section>

      <section class="group" aria-label="Sound" data-setting="{path}.audio">
        <div class="ghead">
          <div>
            <div class="gtitle">Sound</div>
            <div class="sub">Listens to the audio for silence and for a level that is too loud or too quiet.</div>
          </div>
          <Switch checked={soundOn} label="Check the sound" disabledReason={reason} onchange={setSound} />
        </div>
        <div class="fold" class:open={soundOn} inert={!soundOn}>
          <div class="clip">
            <div class="rows">
              <div class="row" data-setting="{path}.silence">
                <div class="rtitle">Silence</div>
                <div class="sentence">
                  Report when the sound is below {@render num('silence', 'threshold_db', 'Silence: level in dB', '1', 'dB', !soundOn)}
                  for {@render num('silence', 'min_duration_s', 'Silence: seconds before it is reported', '0.5', 's', !soundOn)}
                </div>
                {@render note('silence', ['threshold_db', 'min_duration_s'])}
                {@render errors('silence', ['threshold_db', 'min_duration_s'])}
              </div>
              <div class="row" data-setting="{path}.loudness">
                <div class="rhead">
                  <div class="rtitle">Loudness</div>
                  <Switch checked={loudnessOn} label="Check the loudness" disabledReason={reason} onchange={setLoudness} />
                </div>
                <div class="sentence" class:dim={!loudnessOn}>
                  Report when loudness is outside {@render num('loudness', 'target_lufs', 'Loudness: target in LUFS', '1', 'LUFS', !loudnessOn)}
                  ± {@render num('loudness', 'tolerance_lu', 'Loudness: allowed distance in LU', '0.5', 'LU', !loudnessOn)}
                  for {@render num('loudness', 'min_duration_s', 'Loudness: seconds before it is reported', '1', 's', !loudnessOn)}
                </div>
                {@render note('loudness', ['target_lufs', 'tolerance_lu', 'min_duration_s'])}
                {@render errors('loudness', ['target_lufs', 'tolerance_lu', 'min_duration_s'])}
              </div>
            </div>
          </div>
        </div>
      </section>

      <MoreOptions changed={moreChanged} problems={moreProblems} storageKey="quality-{scope}">
        <div class="fs-grid">
          <label class="f" data-setting="{path}.video_mode">
            <span class="t-label">How the picture is checked</span>
            <select class="field" disabled={readonly} value={value?.video ?? ''} onchange={(e) => pick(e, 'video')}>
              {#if stream}<option value="">Server default ({inhVideo === 'full' ? 'every picture' : inhVideo})</option>{/if}
              <option value="keyframes">Keyframes: one picture every few seconds, light on the CPU</option>
              <option value="full">Every picture: precise, uses about as much CPU as decoding</option>
              <option value="off">Off</option>
            </select>
          </label>
          <label class="f" data-setting="{path}.audio_mode">
            <span class="t-label">How the sound is checked</span>
            <select class="field" disabled={readonly} value={value?.audio ?? ''} onchange={(e) => pick(e, 'audio')}>
              {#if stream}<option value="">Server default ({inhAudio})</option>{/if}
              <option value="loudness">Silence and loudness</option>
              <option value="silence">Silence only</option>
              <option value="off">Off</option>
            </select>
          </label>
          <label class="f" data-setting="{path}.keyframe_interval_s">
            <span class="t-label">Look at the picture every (seconds)</span>
            <input
              class="field narrow"
              type="number"
              min="1"
              max="60"
              step="1"
              placeholder={String(stream ? (inherited?.keyframe_interval_s ?? DEF.keyframe_interval_s) : DEF.keyframe_interval_s)}
              value={value?.keyframe_interval_s ?? ''}
              disabled={readonly}
              oninput={(e) => {
                const t = e.currentTarget.value.trim();
                put(null, 'keyframe_interval_s', t === '' || !Number.isFinite(Number(t)) ? undefined : Number(t));
              }}
            />
            <span class="help">Only when the picture is checked by keyframes.</span>
            {#each messages('keyframe_interval_s') as m (m)}<p class="err" role="alert">{m}</p>{/each}
          </label>
          <label class="f" data-setting="{path}.black.threshold">
            <span class="t-label">Black level (0 to 1)</span>
            <input
              class="field narrow"
              type="number"
              min="0"
              max="1"
              step="0.01"
              placeholder={String(fallback('black', 'threshold'))}
              value={own('black', 'threshold') ?? ''}
              disabled={readonly}
              oninput={(e) => putNumber('black', 'threshold', e.currentTarget.value)}
            />
            <span class="help">A pixel counts as black when it is darker than this share of full brightness.</span>
            {#each messages('black.threshold') as m (m)}<p class="err" role="alert">{m}</p>{/each}
          </label>
          {#if stream}
            {#if props.video_pid}
              <div data-setting="{path}.video_pid">
                <Field
                  node={props.video_pid}
                  bind:value={() => value?.video_pid, (v) => put(null, 'video_pid', v ?? undefined)}
                  path="{path}.video_pid"
                  label="Video PID to check"
                  help="Empty checks the first video of the program."
                />
              </div>
            {/if}
            {#if props.audio_languages}
              <div class="fs-wide" data-setting="{path}.audio_languages">
                <Field
                  node={props.audio_languages}
                  bind:value={() => value?.audio_languages, (v) => put(null, 'audio_languages', hasValue(v) ? v : undefined)}
                  path="{path}.audio_languages"
                  label="Only check audio in these languages"
                  help="Language codes such as deu. Empty checks every audio track."
                  suggest={languageChoices}
                />
              </div>
            {/if}
            <label class="f fs-wide" data-setting="{path}.audio_pids">
              <span class="t-label">Only check these audio PIDs</span>
              <input
                class="field narrow wide"
                type="text"
                inputmode="numeric"
                autocomplete="off"
                spellcheck="false"
                placeholder="For example 257, 258"
                aria-invalid={messages('audio_pids').length > 0 ? 'true' : undefined}
                value={(value?.audio_pids ?? []).join(', ')}
                disabled={readonly}
                onchange={(e) => {
                  const nums = e.currentTarget.value.split(/[\s,;]+/).filter((x) => /^\d+$/.test(x)).map(Number);
                  put(null, 'audio_pids', nums.length > 0 ? nums : undefined);
                  e.currentTarget.value = nums.join(', ');
                }}
              />
              <span class="help">PIDs separated by commas. Takes the place of the languages above; empty checks every audio track.</span>
              {#each messages('audio_pids') as m (m)}<p class="err" role="alert">{m}</p>{/each}
            </label>
          {/if}
        </div>
      </MoreOptions>
    </div>
  </div>
</div>

<style>
  .q {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
  }
  .top,
  .ghead,
  .rhead {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-4);
  }
  .top {
    padding-bottom: var(--s-3);
    border-bottom: 1px solid var(--line);
  }
  .title,
  .gtitle,
  .rtitle {
    font-weight: 600;
    color: var(--ink);
  }
  .sub,
  .meta {
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .top-text,
  .ghead > div:first-child {
    min-width: 0;
  }
  /* The part below a switch folds away when the switch is off; it stays in the page (inert). */
  .fold {
    display: grid;
    grid-template-rows: 0fr;
    transition: grid-template-rows 180ms var(--ease-out);
  }
  .fold.open {
    grid-template-rows: 1fr;
  }
  .clip {
    min-height: 0;
    overflow: hidden;
    margin: 0 -4px;
    padding: 0 4px;
  }
  .fold.open > .clip {
    overflow: visible;
  }
  .fold:not(.open) > .clip {
    visibility: hidden;
  }
  .clip > :global(*) + :global(*) {
    margin-top: var(--s-5);
  }
  .group {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .rows {
    border-top: 1px solid var(--line);
  }
  .row {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: var(--s-3) 0;
    border-bottom: 1px solid var(--line);
  }
  .sentence {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 8px;
    color: var(--ink-2);
    line-height: 32px;
  }
  .sentence.dim {
    opacity: 0.55;
  }
  .num {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .in {
    width: 5.5em;
    text-align: right;
    font-variant-numeric: tabular-nums;
  }
  .unit {
    color: var(--ink-3);
    font-size: var(--t-meta);
  }
  .link {
    all: unset;
    cursor: pointer;
    margin-left: 8px;
    color: var(--navy);
  }
  .link:hover {
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .link:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
    border-radius: 3px;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .narrow {
    width: 8em;
  }
  .narrow.wide {
    width: min(100%, 24em);
  }
  .help {
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .err {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--alarm);
  }
  @media (prefers-reduced-motion: reduce) {
    .fold {
      transition: none;
    }
  }
  @media (max-width: 520px) {
    .top {
      flex-wrap: wrap;
    }
  }
</style>
