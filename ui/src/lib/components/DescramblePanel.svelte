<script lang="ts">
  // The descrambling of one input: mode, state, trust in the key, the packet counters and, for
  // a softcam input, the ECM numbers. Only counters and states reach the browser; keys never do.
  import type { DescrambleInfo, DescrambleStateInfo, EcmFailureInfo, KeyStateInfo } from '../api-types';
  import { clockShort, duration, hex, int } from '../format';
  import { live } from '../live.svelte';
  import { adapterHref } from '../router.svelte';
  import Icon from './Icon.svelte';

  let { input, d, active }: { input: string; d: DescrambleInfo; active: boolean } = $props();

  const modeText: Record<DescrambleInfo['mode'], string> = {
    biss: 'BISS mode 1',
    biss_e: 'BISS mode E',
    cam: 'Softcam',
    ci: 'CI module',
  };
  const stateText: Record<DescrambleStateInfo, string> = {
    off: 'Not on air',
    waiting_key: 'Waiting for a key',
    descrambling: 'Descrambling',
    bad_key: 'Wrong key',
    not_supported: 'Not supported in this build',
    ci_limit: 'Over max_services of the CI module',
  };
  const keyText: Record<KeyStateInfo, string> = {
    missing: 'No key',
    unverified: 'Checking the new key',
    provisional: 'New key in use, not yet confirmed',
    verified: 'Confirmed',
    bad: 'Wrong',
  };
  // newcamd answers carry no reason text: this is the kind of answer the softcam gave.
  const failureText: Record<EcmFailureInfo, string> = {
    not_found: 'the softcam answered "not found" (empty answer: no subscription for this channel, or no matching reader)',
    timeout: 'the softcam did not answer in time',
    connection_lost: 'the connection to the softcam was lost',
    rejected: 'the ECM could not be sent to the softcam',
    no_softcam: 'no softcam is connected for this CAID',
  };
  // Why the primary softcam is not in charge, in a few words (the kind of answer it gave).
  const awayText: Record<EcmFailureInfo, string> = {
    not_found: 'empty answers',
    timeout: 'no answer',
    connection_lost: 'connection lost',
    rejected: 'ECM refused',
    no_softcam: 'not connected',
  };
  const advice = $derived.by(() => {
    const failure = d.mode === 'cam' ? d.ecm?.failure : undefined;
    if (failure && d.state !== 'descrambling') {
      return `No control words: ${failureText[failure]}. Check the softcam on the Softcams page.`;
    }
    if (d.state === 'bad_key') {
      return d.mode === 'cam'
        ? 'The control words do not descramble this input. gammity asks the softcam again; check that the card has the rights for this service.'
        : 'The key does not descramble this input. Check the key in the stream config.';
    }
    if (d.state === 'ci_limit') {
      return 'The CI module already descrambles as many programs as max_services allows. Raise it in the adapter config if the module can take more.';
    }
    if (d.state === 'waiting_key' && d.mode === 'ci') {
      return 'Waiting for the CI module (inserted, started up, ca_delay_s passed). See the adapter page.';
    }
    if (d.mode === 'ci' && d.state === 'descrambling') return null;
    if (d.state === 'waiting_key' && d.mode === 'cam') {
      return 'No control words yet. Check the softcam on the Softcams page.';
    }
    if (d.state === 'waiting_key') return 'The key is not usable. Check the key in the stream config.';
    return null;
  });
  const tone = $derived(
    d.state === 'descrambling' ? 'ok' : d.state === 'bad_key' || d.state === 'ci_limit' ? 'bad' : d.state === 'off' ? 'muted' : 'warn',
  );
  // The softcam in charge and how many of the other softcams are connected (from the live `cas`
  // topic, watched while this panel shows a softcam input).
  const isCam = $derived(d.mode === 'cam');
  $effect(() => {
    if (!isCam) return;
    live.watchCas();
    return () => live.unwatchCas();
  });
  const cams = $derived(d.cams ?? []);
  const inCharge = $derived(d.active_cam ?? cams[0]);
  const others = $derived(cams.filter((c) => c !== inCharge));
  const connected = $derived(
    live.softcamsLoaded ? others.filter((c) => live.softcams.find((s) => s.id === c)?.state === 'connected').length : null,
  );
  const othersText = $derived(
    connected === null
      ? `${others.length} other${others.length === 1 ? '' : 's'} configured`
      : `${connected} of ${others.length} other${others.length === 1 ? '' : 's'} connected`,
  );
  const missingShare = $derived(
    d.scrambled_packets > 0 ? Math.round((d.missing_key_packets / d.scrambled_packets) * 1000) / 10 : 0,
  );
</script>

<section class="panel desc" aria-label="Descrambling of input {input}">
  <div class="panel-head">
    <span class="title"><Icon name={d.state === 'descrambling' ? 'unlock' : 'lock'} size={15} /> Descrambling of input {input}</span>
    <span class="mode">{modeText[d.mode]}{active ? '' : ', standby'}</span>
  </div>
  <div class="body">
    <div class="status">
      <strong class={tone}>{stateText[d.state]}</strong>
      <span class="t-small">Key: <span class:bad={d.key === 'bad'} class:warn={d.key === 'provisional' || d.key === 'unverified'}>{keyText[d.key]}</span></span>
      {#if !d.hardware_verified}
        <span class="note">Not verified against hardware</span>
      {/if}
    </div>
    {#if d.source === 'adapter' && d.inherited_from}
      <p class="t-small">Inherited from adapter <a class="mono" href={adapterHref(d.inherited_from)}>{d.inherited_from}</a>: this input has no descrambling of its own.</p>
    {:else if d.source === 'global'}
      <p class="t-small">Inherited from the <a href="#/settings/dvb">global default descrambling</a>: this input has no descrambling of its own.</p>
    {/if}
    {#if d.mode === 'cam' && d.failover}
      <p class="away" role="status">
        Using backup <strong class="mono">{d.active_cam ?? 'none'}</strong> since {clockShort(d.failover.since_ms)}
        &mdash; primary <span class="mono">{d.failover.primary}</span>: {awayText[d.failover.reason]}
      </p>
    {:else if d.mode === 'cam' && cams.length > 1}
      <p class="t-small">
        {#if d.parallel}
          Asking two softcams at once, the first answer wins: <span class="mono">{inCharge}</span> first, {othersText}.
        {:else if inCharge === cams[0]}
          Primary softcam <span class="mono">{inCharge}</span> is in charge; {othersText}.
        {:else}
          Softcam <span class="mono">{inCharge}</span> is in charge (primary <span class="mono">{cams[0]}</span>); {othersText}.
        {/if}
      </p>
    {/if}
    {#if advice}<p class="advice">{advice}</p>{/if}

    <dl class="facts">
      <div>
        <dt>Before</dt>
        <dd>{d.scrambled_before ? 'Scrambled' : 'Clear'}</dd>
      </div>
      <div>
        <dt>After</dt>
        <dd class:bad={d.scrambled_after}>{d.scrambled_after ? 'Still scrambled' : 'Clear'}</dd>
      </div>
      <div>
        <dt>Descrambled</dt>
        <dd class="num">{int(d.descrambled_packets)} <span class="t-small">of {int(d.scrambled_packets)} packets</span></dd>
      </div>
      <div>
        <dt>Without key</dt>
        <dd class="num" class:warn={d.missing_key_packets > 0}>
          {int(d.missing_key_packets)} <span class="t-small">{missingShare}%, {int(d.dropped_packets)} dropped</span>
        </dd>
      </div>
      <div>
        <dt>Key changes</dt>
        <dd class="num">
          {int(d.cw_changes)}
          <span class="t-small">
            {#if d.last_cw_change_ms}last {duration(Math.max(0, (live.now + live.clockOffsetMs - d.last_cw_change_ms) / 1000))} ago{:else}none yet{/if}
          </span>
        </dd>
      </div>
      <div>
        <dt>Wrong keys</dt>
        <dd class="num" class:bad={d.bad_key > 0}>{int(d.bad_key)}</dd>
      </div>
      {#if d.mode === 'cam'}
        <div>
          <dt>ECM</dt>
          <dd class="num">
            {d.ecm_pid != null ? `PID ${hex(d.ecm_pid)}` : 'No ECM yet'}
            {#if d.caid != null}<span class="t-small">CAID {hex(d.caid)}</span>{/if}
          </dd>
        </div>
        <div>
          <dt>Softcam</dt>
          <dd>
            {d.active_cam ?? 'None'}
            {#if (d.cams ?? []).length > 1}<span class="t-small">of {(d.cams ?? []).join(', ')}</span>{/if}
          </dd>
        </div>
        {#if d.ecm}
          <div>
            <dt>ECM answers</dt>
            <dd class="num">
              {int(d.ecm.ok)} <span class="t-small">of {int(d.ecm.requests)} requests, {int(d.ecm.cache_hits)} from cache</span>
            </dd>
          </div>
          <div>
            <dt>ECM failures</dt>
            <dd class="num" class:warn={d.ecm.timeouts + d.ecm.empty + d.ecm.failed + d.ecm.no_cam > 0}>
              {int(d.ecm.timeouts)} <span class="t-small">timeouts, {int(d.ecm.empty)} empty, {int(d.ecm.no_cam)} without softcam</span>
            </dd>
          </div>
          <div>
            <dt>Last answer</dt>
            <dd class="num">{d.ecm.last_ms != null ? `${d.ecm.last_ms} ms` : '-'} <span class="t-small">{int(d.ecm.cam_switches)} softcam switches</span></dd>
          </div>
          <div>
            <dt>ECMs not sent</dt>
            <dd class="num">
              {int(d.ecm.deduped + d.ecm.suppressed)} <span class="t-small">{int(d.ecm.deduped)} repeats, {int(d.ecm.suppressed)} waiting or another ECM in charge</span>
            </dd>
          </div>
        {/if}
      {/if}
    </dl>
  </div>
</section>

<style>
  .desc {
    margin-top: 12px;
  }
  .title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .mode {
    color: var(--muted);
    font-weight: 500;
  }
  .body {
    padding: 12px 16px 16px;
  }
  .status {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 12px;
  }
  .note {
    font-size: 12px;
    color: var(--caution);
    border: 1px solid currentColor;
    border-radius: 3px;
    padding: 0 6px;
  }
  .advice {
    margin: 8px 0 0;
    font-size: 13px;
  }
  .away {
    margin: 8px 0 0;
    font-size: 13px;
    color: var(--caution);
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: 10px 20px;
    margin: 14px 0 0;
  }
  .facts dt {
    font-size: 12px;
    color: var(--muted);
  }
  .facts dd {
    margin: 2px 0 0;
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
  .muted {
    color: var(--muted);
  }
</style>
