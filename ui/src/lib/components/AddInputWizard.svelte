<script lang="ts">
  // "Add input" as a guided flow in three steps: what kind of source (large illustrated choices),
  // where it comes from (only the essential fields of that kind, from the same SourcePicker the
  // new stream wizard uses) and a check before it is added (its place in the failover
  // order; the input is numbered, nobody types an id). Every other setting of the input waits in its drawer. The wizard writes nothing: the
  // caller puts the input in the draft of the page.
  import { untrack } from 'svelte';
  import type { InputConfig } from '../prefill';
  import { typeBase, uniqueId } from '../ids';
  import { nextItemId } from '../form/layout';
  import { describeItem, typeWord } from '../streamkeys';
  import { art } from '../illustrations/art';
  import ChoiceCards, { type Card } from './ChoiceCards.svelte';
  import SourcePicker from './SourcePicker.svelte';
  import StreamInputPicker from './StreamInputPicker.svelte';
  import { live } from '../live.svelte';
  import WizardDialog from './WizardDialog.svelte';

  type Kind = 'dvb' | 'srt' | 'udp' | 'http' | 'rtsp' | 'file' | 'picture' | 'gammity' | 'stream' | 'capture';
  type Tab = 'dvb' | 'network' | 'file' | 'capture' | 'gammity';

  let {
    open = $bindable(false),
    takenIds,
    count,
    streamId = '',
    onadd,
  }: {
    open: boolean;
    /** Input ids already used in the stream. */
    takenIds: string[];
    /** How many inputs the stream has now (the new one comes after them unless it becomes the main one). */
    count: number;
    /** The stream the input is for: "Another stream" does not offer it, nor a stream that reads it. */
    streamId?: string;
    /** Called with the new input and whether it goes first in the list. */
    onadd: (input: InputConfig, first: boolean) => void;
  } = $props();

  const CARDS: Card[] = [
    { value: 'dvb', title: 'DVB', text: 'A service from a satellite, cable or terrestrial tuner on this server.', art: art.dvb },
    { value: 'srt', title: 'SRT', text: 'A contribution feed over the internet, as caller or listener.', art: art.srt },
    { value: 'udp', title: 'UDP / multicast', text: 'A multicast or unicast transport stream on the network.', art: art.udp },
    { value: 'http', title: 'HTTP / HLS', text: 'A stream or a playlist from a web address.', art: art.http },
    { value: 'file', title: 'File', text: 'A transport stream file on this server, played in a loop.', art: art.file },
    { value: 'picture', title: 'Picture', text: 'A still picture as a slate, usually the last fallback.', art: art.picture },
    { value: 'gammity', title: 'External gammity', text: 'A stream of a gammity server outside this cluster, over the link.', art: art.gammity },
    { value: 'stream', title: 'Another stream', text: 'A stream of this server, or of another server in the cluster.', art: art.stream },
    { value: 'capture', title: 'Capture device', text: 'A webcam or capture card on this server.', art: art.capture },
    { value: 'rtsp', title: 'RTSP / RTMP', text: 'An IP camera or encoder that speaks RTSP or RTMP.', art: art.rtsp },
  ];
  const TAB: Record<Kind, Tab | null> = { dvb: 'dvb', srt: 'network', udp: 'network', http: 'network', rtsp: 'network', file: 'file', picture: null, stream: null, gammity: 'gammity', capture: 'capture' };
  const PROTOCOLS: Partial<Record<Kind, string[]>> = { srt: ['srt'], udp: ['udp'], http: ['hls', 'http'], rtsp: ['rtsp', 'rtmp'] };
  const STEPS = [
    { key: 'kind', title: 'Kind of source' },
    { key: 'where', title: 'Where it comes from' },
    { key: 'check', title: 'Check and add' },
  ];

  let step = $state(0);
  let kind = $state<Kind | undefined>(undefined);
  let picked = $state<InputConfig | null>(null);
  let tab = $state<Tab>('dvb');
  let first = $state(false);
  // A still picture: its own two fields (the SourcePicker has no picture form).
  let picPath = $state('');
  let picText = $state('');

  // A fresh start every time the wizard opens.
  $effect(() => {
    if (!open) return;
    untrack(() => {
      step = 0;
      kind = undefined;
      picked = null;
      first = count === 0;
      picPath = '';
      picText = '';
    });
  });

  function choose(k: string) {
    kind = k as Kind;
    picked = null;
    tab = TAB[kind] ?? 'file';
    step = 1;
  }

  $effect(() => {
    if (kind !== 'picture') return;
    picked = picPath.trim() === '' ? null : ({ type: 'image', id: uniqueId(typeBase('image'), takenIds), path: picPath.trim(), ...(picText.trim() ? { text: picText.trim() } : {}) } as InputConfig);
  });

  function canNext(i: number): boolean {
    if (i === 0) return kind !== undefined;
    if (i === 1) return picked !== null;
    return picked !== null;
  }

  function finish() {
    if (!picked) return;
    // Inputs are numbered like outputs: nobody types an id.
    onadd({ ...picked, id: nextItemId(takenIds) } as InputConfig, first);
    open = false;
  }
  const position = $derived(first ? 1 : count + 1);
</script>

<WizardDialog title="Add input" steps={STEPS} bind:step bind:open {canNext} onfinish={finish} finishLabel="Add input">
  {#snippet children(i)}
    {#if i === 0}
      <div class="step">
        <p class="lead">What kind of source is it?</p>
        <ChoiceCards label="Kind of source" cards={CARDS} value={kind} onpick={choose} />
      </div>
    {:else if i === 1 && kind}
      <div class="step">
        <p class="lead">{kind === 'stream' ? 'Which stream should it take?' : `Where does the ${CARDS.find((c) => c.value === kind)?.title} source come from?`}</p>
        {#if kind === 'picture'}
          <div class="form">
            <label class="f">
              <span class="lbl">Picture on the server<span class="req" aria-hidden="true"> *</span></span>
              <input class="field mono" placeholder="/var/lib/gammity/no-signal.png" bind:value={picPath} autocomplete="off" spellcheck="false" />
              <span class="help">A PNG or JPEG file: its full path on this server.</span>
            </label>
            <label class="f">
              <span class="lbl">Text on the picture</span>
              <input class="field" placeholder="We'll be right back" bind:value={picText} />
              <span class="help">Optional. Empty: the picture alone.</span>
            </label>
          </div>
        {:else if kind === 'stream'}
          <StreamInputPicker bind:value={picked} {takenIds} selfId={streamId} />
        {:else}
          {#key kind}
            <SourcePicker bind:value={picked} bind:tab {takenIds} fixed protocols={PROTOCOLS[kind]} />
          {/key}
        {/if}
      </div>
    {:else if i === 2 && picked}
      <div class="step check">
        <img class="ok-art" src={art.success} alt="" width="88" height="88" />
        <dl class="sum">
          <div class="fs-kv"><dt>Source</dt><dd>{typeWord(String(picked.type))} <span class="mono">{picked.type === 'stream' ? (live.rows[String((picked as { stream?: unknown }).stream)]?.name ?? describeItem(picked as Record<string, unknown>)) : describeItem(picked as Record<string, unknown>)}</span></dd></div>
          <div class="fs-kv"><dt>Place in the list</dt><dd>Input {position}{position === 1 ? ', the main input' : ', a backup'}</dd></div>
        </dl>
        {#if count > 0}
          <label class="inl">
            <input type="checkbox" bind:checked={first} />
            Make it the main input
          </label>
          <p class="help indent">On: it goes first in the list and is used whenever it is healthy. Off: it is a backup after the {count === 1 ? 'input' : `${count} inputs`} there are now.</p>
        {/if}
        <p class="help">Everything else (timeouts, descrambling, the advanced options) is in the input's panel after it is added. Nothing is saved until you press Save.</p>
      </div>
    {/if}
  {/snippet}
</WizardDialog>

<style>
  .step {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .lead {
    margin: 0;
    font-size: var(--t-section);
    font-weight: 600;
  }
  /* One field per row, at most 640px wide (the same rule as the source forms of SourcePicker). */
  .form {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
    max-width: 640px;
  }
  .req {
    color: var(--ink-3);
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .lbl {
    font-weight: 500;
  }
  .help {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .indent {
    margin-top: -12px;
    padding-left: 23px;
  }
  .inl {
    display: inline-flex;
    align-items: center;
    gap: 10px;
    font-weight: 500;
    width: fit-content;
  }
  .check {
    align-items: flex-start;
  }
  .ok-art {
    mix-blend-mode: multiply;
  }
  .sum {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
    gap: var(--s-3) var(--s-5);
    margin: 0;
    width: 100%;
  }
</style>
