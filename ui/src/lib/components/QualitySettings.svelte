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
  import { modeToStore } from '../qualitymode';
  import NumberField from './NumberField.svelte';
  import SettingRow from './SettingRow.svelte';
  import Toggle from './Toggle.svelte';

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

  const VIDEO_MODES = [
    { value: 'keyframes', label: 'Keyframes', help: 'One picture every few seconds, light on the CPU.' },
    { value: 'full', label: 'Every picture', help: 'Precise, uses about as much CPU as decoding.' },
    { value: 'off', label: 'Off', help: 'The picture is not checked.' },
  ];
  const AUDIO_MODES = [
    { value: 'loudness', label: 'Silence and loudness', help: 'Reports silence and a level outside the target.' },
    { value: 'silence', label: 'Silence only', help: 'Reports silence, not the loudness.' },
    { value: 'off', label: 'Off', help: 'The sound is not checked.' },
  ];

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
</script>

{#snippet qn(group: Group, key: string, label: string, aria: string, step: string, unit: string, off: boolean)}
  <NumberField
    {label}
    {aria}
    {unit}
    {step}
    value={own(group, key)}
    placeholder={String(fallback(group, key))}
    disabled={readonly || off}
    invalid={messages(`${group}.${key}`).length > 0}
    dataSetting="{path}.{group}.{key}"
    oninput={(raw) => putNumber(group, key, raw)}
  />
{/snippet}

{#snippet undoMaster()}
  {#if stream && value?.enabled !== undefined && value?.enabled !== null && !readonly}
    <button type="button" class="link" onclick={() => setEnabled(undefined)}>Use the server default</button>
  {/if}
{/snippet}

<div class="q">
  <Toggle
    checked={on}
    label="Check picture and sound"
    help={intro}
    disabled={readonly}
    note={stream ? (value?.enabled === undefined || value?.enabled === null ? 'Server default' : 'Set for this stream') : undefined}
    onchange={(next) => setEnabled(next)}
    aside={undoMaster}
  >
    <div class="inner">
      <div data-setting="{path}.video">
        <Toggle checked={pictureOn} label="Check the picture" help="Looks at the video for a black or a frozen picture." disabled={readonly} onchange={setPicture}>
          <SettingRow dataSetting="{path}.black" title="Black picture" help="Reported when the picture stays black." changed={edited('black', ['min_duration_s'])} undo={() => reset('black', ['min_duration_s'])} {stream} {readonly} errors={['min_duration_s', 'threshold'].flatMap((k) => messages(`black.${k}`))}>
            {@render qn('black', 'min_duration_s', 'Report after', 'Black picture: report after', '0.5', 's', !pictureOn)}
          </SettingRow>
          <SettingRow dataSetting="{path}.freeze" title="Frozen picture" help="Reported when the picture does not change." changed={edited('freeze', ['min_duration_s'])} undo={() => reset('freeze', ['min_duration_s'])} {stream} {readonly} errors={messages('freeze.min_duration_s')}>
            {@render qn('freeze', 'min_duration_s', 'Report after', 'Frozen picture: report after', '0.5', 's', !pictureOn)}
          </SettingRow>
        </Toggle>
      </div>

      <div data-setting="{path}.audio">
        <Toggle checked={soundOn} label="Check the sound" help="Listens to the audio for silence and for a level that is too loud or too quiet." disabled={readonly} onchange={setSound}>
          <SettingRow dataSetting="{path}.silence" title="Silence" help="Reported when the sound stays below this level." changed={edited('silence', ['threshold_db', 'min_duration_s'])} undo={() => reset('silence', ['threshold_db', 'min_duration_s'])} {stream} {readonly} errors={['threshold_db', 'min_duration_s'].flatMap((k) => messages(`silence.${k}`))}>
            {@render qn('silence', 'threshold_db', 'Below', 'Silence: level', '1', 'dB', !soundOn)}
            {@render qn('silence', 'min_duration_s', 'Report after', 'Silence: report after', '0.5', 's', !soundOn)}
          </SettingRow>
          <SettingRow dataSetting="{path}.loudness" defaultOn={false} title="Loudness" help="Reported when the loudness is outside the target range." checked={loudnessOn} disabledReason={reason} onchange={setLoudness} changed={edited('loudness', ['target_lufs', 'tolerance_lu', 'min_duration_s'])} undo={() => reset('loudness', ['target_lufs', 'tolerance_lu', 'min_duration_s'])} {stream} {readonly} errors={['target_lufs', 'tolerance_lu', 'min_duration_s'].flatMap((k) => messages(`loudness.${k}`))}>
            {@render qn('loudness', 'target_lufs', 'Target', 'Loudness: target', '1', 'LUFS', !loudnessOn)}
            {@render qn('loudness', 'tolerance_lu', 'Allowed distance', 'Loudness: allowed distance', '0.5', 'LU', !loudnessOn)}
            {@render qn('loudness', 'min_duration_s', 'Report after', 'Loudness: report after', '1', 's', !loudnessOn)}
          </SettingRow>
        </Toggle>
      </div>

    <MoreOptions changed={moreChanged} problems={moreProblems} storageKey="quality-{scope}">
      <div class="fs-grid">
        <div class="f" data-setting="{path}.video_mode">
          <span class="t-label" id="{path}-vm">How the picture is checked</span>
          <div class="seg" role="group" aria-labelledby="{path}-vm">
            {#each VIDEO_MODES as m (m.value)}
              <button type="button" disabled={readonly} title={m.help} aria-pressed={video === m.value} onclick={() => put(null, 'video', modeToStore(m.value, inhVideo))}>{m.label}{m.value === inhVideo ? ' (default)' : ''}</button>
            {/each}
          </div>
          <span class="help">{VIDEO_MODES.find((m) => m.value === video)?.help}{stream && value?.video === undefined ? ' Follows the server default.' : ''}</span>
        </div>
        <div class="f" data-setting="{path}.audio_mode">
          <span class="t-label" id="{path}-am">How the sound is checked</span>
          <div class="seg" role="group" aria-labelledby="{path}-am">
            {#each AUDIO_MODES as m (m.value)}
              <button type="button" disabled={readonly} title={m.help} aria-pressed={audio === m.value} onclick={() => put(null, 'audio', modeToStore(m.value, inhAudio))}>{m.label}{m.value === inhAudio ? ' (default)' : ''}</button>
            {/each}
          </div>
          <span class="help">{AUDIO_MODES.find((m) => m.value === audio)?.help}{stream && value?.audio === undefined ? ' Follows the server default.' : ''}</span>
        </div>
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
  </Toggle>
</div>

<style>
  .q {
    min-width: 0;
  }
  .inner {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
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
</style>
