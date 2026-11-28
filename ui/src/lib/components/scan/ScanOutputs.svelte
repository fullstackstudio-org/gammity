<script lang="ts">
  // Step 4 of the scan wizard: what every new stream sends out. The stream id and name come from
  // the service name; HLS and HTTP-TS paths follow the stream id, and the UDP port rises per stream.
  import { templateProblems, type Templates } from '../../scan';

  let {
    templates = $bindable(),
    count,
    onback,
    onnext,
  }: {
    templates: Templates;
    count: number;
    onback: () => void;
    onnext: () => void;
  } = $props();

  const problems = $derived(templateProblems(templates));
  const none = $derived(!templates.hls && !templates.httpTs && !templates.udp);
  const lastPort = $derived(templates.udpPort + templates.portStep * Math.max(0, count - 1));
</script>

<section class="panel" aria-labelledby="outputs-h">
  <div class="panel-head" id="outputs-h">Outputs for {count} {count === 1 ? 'stream' : 'streams'}</div>
  <div class="body">
    <label class="prefix">
      <span class="t-label">Stream id prefix</span>
      <input class="field" type="text" bind:value={templates.prefix} placeholder="for example sat-" autocomplete="off" spellcheck="false" />
      <span class="t-small">Each stream id is its service name in lowercase with dashes, behind this prefix. Taken ids get a number.</span>
    </label>

    <fieldset class="outs">
      <legend>Outputs of every stream</legend>

      <label class="out" class:on={templates.httpTs}>
        <input type="checkbox" bind:checked={templates.httpTs} />
        <span><strong>HTTP-TS</strong><span class="t-small">Viewers pull the transport stream over HTTP. The path follows the stream id.</span></span>
      </label>

      <label class="out" class:on={templates.hls}>
        <input type="checkbox" bind:checked={templates.hls} />
        <span><strong>HLS</strong><span class="t-small">Segments and a playlist for players and browsers. The path follows the stream id.</span></span>
      </label>

      <div class="out udp" class:on={templates.udp}>
        <label class="head">
          <input type="checkbox" bind:checked={templates.udp} />
          <span><strong>UDP</strong><span class="t-small">Sends each stream to a UDP address. The first stream uses the port below; every next stream uses the port plus the step.</span></span>
        </label>
        {#if templates.udp}
          <div class="fields">
            <label><span class="t-small">Address</span><input class="field" type="text" bind:value={templates.udpAddress} placeholder="239.255.0.1" autocomplete="off" spellcheck="false" /></label>
            <label><span class="t-small">First port</span><input class="field num" type="number" min="1" max="65535" bind:value={templates.udpPort} /></label>
            <label><span class="t-small">Port step</span><input class="field num" type="number" min="0" max="1000" bind:value={templates.portStep} /></label>
          </div>
          <p class="t-small num">
            {#if templates.portStep > 0 && count > 1}Ports {templates.udpPort} to {lastPort}.{:else}Port {templates.udpPort}{count > 1 ? ' for every stream' : ''}.{/if}
            The address stays the same for every stream.
          </p>
        {/if}
      </div>
    </fieldset>

    {#if none}<p class="t-small">Without outputs the streams only read from the adapter. You can add outputs later in each stream.</p>{/if}
    {#if problems.length > 0}<ul class="err">{#each problems as p (p)}<li>{p}</li>{/each}</ul>{/if}

    <div class="foot">
      <button type="button" class="btn" onclick={onback}>Back</button>
      <button type="button" class="btn primary" disabled={problems.length > 0} onclick={onnext}>Review the streams</button>
    </div>
  </div>
</section>

<style>
  .body {
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .prefix {
    display: flex;
    flex-direction: column;
    gap: 4px;
    align-items: flex-start;
  }
  .prefix .field {
    width: 240px;
  }
  .outs {
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 10px 14px 14px;
    margin: 0;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .outs legend {
    padding: 0 6px;
    font-weight: 600;
    font-size: 14px;
  }
  .out,
  .head {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    cursor: pointer;
  }
  .out {
    padding: 10px 12px;
    border: 1px solid var(--line);
    border-radius: 8px;
  }
  .out.on {
    border-color: var(--accent);
    background: color-mix(in srgb, var(--accent) 6%, var(--surface));
  }
  .out.udp {
    flex-direction: column;
    cursor: default;
  }
  .out input[type='checkbox'] {
    margin-top: 3px;
  }
  .out span,
  .head span {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .fields {
    display: flex;
    flex-wrap: wrap;
    gap: 10px 14px;
    padding-left: 24px;
  }
  .fields label {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .fields .field {
    width: 150px;
  }
  .udp p {
    margin: 0;
    padding-left: 24px;
  }
  .err {
    margin: 0;
    padding-left: 18px;
    color: var(--alarm);
  }
  .foot {
    display: flex;
    justify-content: flex-end;
    gap: 10px;
  }
</style>
