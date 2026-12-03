<script lang="ts" module>
  /** The kinds of source a stream can take, one card each. */
  export type Kind = 'dvb' | 'srt' | 'udp' | 'http' | 'rtsp' | 'file' | 'media' | 'gammity' | 'stream' | 'capture';
</script>

<script lang="ts">
  // "Where does the signal come from", as one flow shared by Add input (on a stream) and the new
  // stream page, so both look and behave the same: first the kind of source as large illustrated
  // cards, then the essential fields of that kind (single column, a help line per field). It
  // returns the config of one input and writes nothing: the caller puts it in its draft.
  //
  // With `stage` the caller decides which of the two shows (Add input has a wizard step for each).
  // Without it the step manages itself: the cards until a kind is chosen, then the form with a
  // way back to the cards.
  import { onMount, untrack } from 'svelte';
  import type { MediaFile } from '../api-types';
  import { bytes } from '../format';
  import type { InputConfig } from '../prefill';
  import { typeBase, uniqueId } from '../ids';
  import { art } from '../illustrations/art';
  import { detailText, displayName, findByPath } from '../media';
  import { media } from '../media.svelte';
  import MoreOptions from '../form/MoreOptions.svelte';
  import ChoiceCards, { type Card } from './ChoiceCards.svelte';
  import MediaLibrary from './MediaLibrary.svelte';
  import MediaThumb from './MediaThumb.svelte';
  import MediaVariantSelect from './MediaVariantSelect.svelte';
  import Modal from './Modal.svelte';
  import SourcePicker from './SourcePicker.svelte';
  import StreamInputPicker from './StreamInputPicker.svelte';

  type Tab = 'dvb' | 'network' | 'file' | 'capture' | 'gammity';

  let {
    kind = $bindable(undefined),
    value = $bindable(null),
    takenIds = [],
    selfId = '',
    stage,
    onchoose,
  }: {
    kind?: Kind;
    /** The chosen input, or null while nothing is chosen. */
    value?: InputConfig | null;
    /** Input ids already used in the stream, so the new input gets a free one. */
    takenIds?: string[];
    /** The stream the input is for: "Another stream" does not offer it, nor a stream that reads it. */
    selfId?: string;
    stage?: 'kind' | 'where';
    /** Called when a card is chosen. */
    onchoose?: (kind: Kind) => void;
  } = $props();

  const CARDS: Card[] = [
    { value: 'dvb', title: 'DVB', text: 'A service from a satellite, cable or terrestrial tuner on this server.', art: art.dvb },
    { value: 'srt', title: 'SRT', text: 'A contribution feed over the internet, as caller or listener.', art: art.srt },
    { value: 'udp', title: 'UDP / multicast', text: 'A multicast or unicast transport stream on the network.', art: art.udp },
    { value: 'http', title: 'HTTP / HLS', text: 'A stream or a playlist from a web address.', art: art.http },
    { value: 'file', title: 'File', text: 'A transport stream file on this server, played in a loop.', art: art.file },
    { value: 'media', title: 'Media', text: 'A picture or video from the media library.', art: art.picture },
    { value: 'gammity', title: 'External gammity', text: 'A stream of a gammity server outside this cluster, over the link.', art: art.gammity },
    { value: 'stream', title: 'Another stream', text: 'A stream of this server, or of another server in the cluster.', art: art.stream },
    { value: 'capture', title: 'Capture device', text: 'A webcam or capture card on this server.', art: art.capture },
    { value: 'rtsp', title: 'RTSP / RTMP', text: 'An IP camera or encoder that speaks RTSP or RTMP.', art: art.rtsp },
  ];
  const TAB: Record<Kind, Tab | null> = { dvb: 'dvb', srt: 'network', udp: 'network', http: 'network', rtsp: 'network', file: 'file', media: null, stream: null, gammity: 'gammity', capture: 'capture' };
  const PROTOCOLS: Partial<Record<Kind, string[]>> = { srt: ['srt'], udp: ['udp'], http: ['hls', 'http'], rtsp: ['rtsp', 'rtmp'] };

  let tab = $state<Tab>('dvb');
  // Media: a picture (an `image` input) or a video (a looping `file` input) of the media library,
  // or a free path or URL under "More options". The SourcePicker has no form for it.
  let mediaPath = $state('');
  let mediaKind = $state<'picture' | 'video'>('picture');
  let picText = $state('');
  let libraryOpen = $state(false);
  let freeOpen = $state(false);
  const chosen = $derived(findByPath(media.items, mediaPath));

  onMount(() => {
    if (!media.loaded) void media.load();
  });

  function pickMedia(file: MediaFile) {
    mediaPath = file.path;
    mediaKind = file.kind;
    libraryOpen = false;
  }

  /** A typed path or URL: a video when it names a transport stream or video file, else a picture. */
  function typed(v: string) {
    mediaPath = v;
    mediaKind = /\.(ts|m2ts|mts|mp4|mkv|mov)$/i.test(v.trim()) ? 'video' : 'picture';
  }

  const shown = $derived(stage ?? (kind ? 'where' : 'kind'));
  const title = $derived(CARDS.find((c) => c.value === kind)?.title);

  function choose(k: string) {
    kind = k as Kind;
    value = null;
    tab = TAB[kind] ?? 'file';
    onchoose?.(kind);
  }

  /** Back to the cards (only when the step manages itself). */
  function another() {
    kind = undefined;
    value = null;
  }

  $effect(() => {
    if (kind !== 'media') return;
    const where = mediaPath.trim();
    const text = picText.trim();
    if (where === '') {
      value = null;
      return;
    }
    const url = /^https?:\/\//i.test(where);
    if (mediaKind === 'video') {
      value = { type: 'file', id: untrack(() => uniqueId(typeBase('file'), takenIds)), path: where, loop: true } as InputConfig;
    } else {
      value = {
        type: 'image',
        id: untrack(() => uniqueId(typeBase('image'), takenIds)),
        ...(url ? { url: where } : { path: where }),
        ...(text ? { text } : {}),
      } as InputConfig;
    }
  });
</script>

<div class="source">
  {#if shown === 'kind'}
    <p class="lead">What kind of source is it?</p>
    <ChoiceCards label="Kind of source" cards={CARDS} value={kind} onpick={choose} />
  {:else if kind}
    <div class="head">
      <p class="lead">{kind === 'stream' ? 'Which stream should it take?' : `Where does the ${title} source come from?`}</p>
      {#if stage === undefined}<button type="button" class="link" onclick={another}>Choose another kind</button>{/if}
    </div>
    {#if kind === 'media'}
      <div class="form">
        <div class="f">
          <span class="lbl">Picture or video<span class="req" aria-hidden="true"> *</span></span>
          <div class="mp" data-testid="source-media">
            {#if chosen}
              <MediaThumb file={chosen} size="small" />
              <div class="what">
                <strong class="name">{displayName(media.items, mediaPath)}</strong>
                <span class="help">{detailText(chosen, bytes)}</span>
                <MediaVariantSelect path={mediaPath} onchange={(f) => (mediaPath = f.path)} />
              </div>
            {:else if mediaPath.trim() !== ''}
              <div class="what"><span class="mono name">{mediaPath}</span></div>
            {:else}
              <div class="what"><span class="help">Nothing chosen yet.</span></div>
            {/if}
            <button type="button" class="btn" onclick={() => (libraryOpen = true)}>{mediaPath.trim() === '' ? 'Choose from the library' : 'Change'}</button>
          </div>
          <span class="help">A picture is shown as a still; a video plays in a loop. Upload a new file in the library.</span>
        </div>
        {#if mediaKind === 'picture'}
          <label class="f">
            <span class="lbl">Text on the picture</span>
            <input class="field" placeholder="We'll be right back" bind:value={picText} />
            <span class="help">Optional. Empty: the picture alone.</span>
          </label>
        {/if}
        <MoreOptions bind:open={freeOpen}>
          <label class="f">
            <span class="lbl">Use a file path or URL instead</span>
            <input
              class="field mono"
              placeholder="/var/lib/gammity/no-signal.png"
              value={chosen ? '' : mediaPath}
              oninput={(e) => typed(e.currentTarget.value)}
              autocomplete="off"
              spellcheck="false"
            />
            <span class="help">A PNG or JPEG (full path on this server or an http(s) URL), or a transport stream file played in a loop.</span>
          </label>
        </MoreOptions>
      </div>
      <Modal title="Choose a picture or video" bind:open={libraryOpen} wide>
        <MediaLibrary mode="pick" selected={mediaPath} onpick={pickMedia} />
      </Modal>
    {:else if kind === 'stream'}
      <StreamInputPicker bind:value {takenIds} {selfId} />
    {:else}
      {#key kind}
        <SourcePicker bind:value bind:tab {takenIds} protocols={PROTOCOLS[kind]} />
      {/key}
    {/if}
  {/if}
</div>

<style>
  .source {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
  }
  .head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-4);
  }
  .lead {
    margin: 0;
    font-size: var(--t-section);
    font-weight: 600;
  }
  .link {
    all: unset;
    cursor: pointer;
    color: var(--navy);
  }
  .link:hover {
    text-decoration: underline;
  }
  .link:focus-visible {
    outline: 2px solid var(--navy);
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
  .mp {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    min-width: 0;
  }
  .what {
    display: flex;
    flex-direction: column;
    min-width: 0;
    flex: 1;
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .help {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
</style>
