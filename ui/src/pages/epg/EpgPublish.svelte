<script lang="ts">
  // One way a guide source is published (an entry of `epg.exports[]`): the XMLTV file gammity
  // writes and/or the link it serves, and the id each channel gets in it. It sits on the page of the
  // source it publishes. An export that reads several sources shows up under each of them and is
  // edited the same from any of them.
  import type { Node } from '../../lib/schema';
  import { CHANNEL_ID_PLACEHOLDERS, exportReadsAll, otherSources, type Row } from '../../lib/epgsettings';
  import { epgSourceHref } from '../../lib/nav';
  import Field from '../../lib/form/Field.svelte';
  import MoreOptions from '../../lib/form/MoreOptions.svelte';
  import TagList from '../../lib/form/TagList.svelte';
  import { hasValue } from '../../lib/streamkeys';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import type { BodyApi } from '../SettingsForm.svelte';

  let {
    api,
    exp,
    index,
    sourceId,
    onremove,
    ondetach,
  }: {
    api: BodyApi;
    /** The export, an object of the draft. */
    exp: Row;
    /** Its position in `epg.exports` (for the problem paths). */
    index: number;
    /** The source whose page this is on. */
    sourceId: string;
    /** Remove the export altogether. */
    onremove: () => void;
    /** Stop publishing this source in a shared export; the export stays for the others. */
    ondetach: () => void;
  } = $props();

  const uid = $props.id();
  const fprops = $derived.by((): Record<string, Node> => {
    const list = api.nodeAt('epg.exports');
    if (!list) return {};
    const item = api.model.shape(list).item;
    return item ? (api.model.shape(item).node.properties ?? {}) : {};
  });
  const path = (key: string) => `epg.exports[${index}].${key}`;
  const others = $derived(otherSources(exp, sourceId));
  const all = $derived(exportReadsAll(exp));
  const shared = $derived(others.length > 0);

  // "All channels" or a list of channel ids.
  const listed = $derived(Array.isArray(exp.channels));
  const moreSet = $derived(['id', 'days', 'write_interval_s', 'channels', 'sources', 'id_map'].filter((k) => hasValue(exp[k])).length);
</script>

<div class="pub" role="group" aria-label="Published as {exp.id}">
  <header>
    <div class="who">
      <strong class="mono">{exp.id || 'new export'}</strong>
      {#if all}
        <span class="tag">publishes every guide source</span>
      {:else if shared}
        <span class="tag">shared</span>
      {/if}
    </div>
    <span class="sp"></span>
    {#if api.editable}
      {#if shared}
        <ConfirmButton small label="Leave this source out" confirmText="Stop publishing this source here?" onconfirm={ondetach} title="The export stays and keeps publishing the other sources" />
      {/if}
      <ConfirmButton small danger label="Remove export" confirmText="Remove it for every source?" onconfirm={onremove} />
    {/if}
  </header>

  {#if all}
    <p class="note" role="note">This export lists no sources, so it publishes <strong>every</strong> guide source. Changing it changes it for all of them.</p>
  {:else if shared}
    <p class="note" role="note">
      This export also uses source
      {#each others as o, i (o)}{i > 0 ? ', ' : ''}<a href={epgSourceHref(o)}>{o}</a>{/each}.
      Changing it changes it there too. The channels of all its sources end up in the same file.
    </p>
  {/if}

  <div class="fs-grid">
    {#if fprops.file}
      <div class="fs-wide" data-setting={path('file')}>
        <Field
          node={fprops.file}
          bind:value={exp.file}
          path={path('file')}
          label="XMLTV file"
          help="The file gammity writes, for example /var/www/epg/tvoranje.xml. It is only rewritten when the guide changed, and the folder is created if needed. Empty: no file."
        />
      </div>
    {/if}
    {#if fprops.http}
      <div data-setting={path('http')}>
        <Field
          node={fprops.http}
          bind:value={exp.http}
          path={path('http')}
          label="Also serve it at /epg/{exp.id || 'id'}.xml"
          help="Players and other servers can fetch it from this link on the playback listener. Who may fetch it follows the playback access settings."
        />
      </div>
    {/if}
    {#if fprops.gzip}
      <div data-setting={path('gzip')}>
        <Field
          node={fprops.gzip}
          bind:value={exp.gzip}
          path={path('gzip')}
          label="Compress the file (gzip)"
          help="Writes the file as .gz. The link always has a .xml.gz form as well."
        />
      </div>
    {/if}
    <div class="fs-wide" data-setting={path('channel_id')}>
      <Field node={fprops.channel_id} bind:value={exp.channel_id} path={path('channel_id')} label="Channel id" help="" />
      <div class="explain" id="{uid}-cid">
        <p>
          The id that names the channel inside the XMLTV file, the one players match their channel list against. Leave it empty to
          keep the id the guide source gives (for a broadcast guide that is the service id, transport stream id and network id joined by dots).
        </p>
        <p>Type a fixed id such as <span class="mono">a07j</span> for a source with one channel, or build it from these placeholders:</p>
        <ul>
          {#each CHANNEL_ID_PLACEHOLDERS as p (p.name)}
            <li><span class="mono">{p.name}</span> is {p.means}.</li>
          {/each}
        </ul>
        <p>
          A fixed id on a source with several channels would give them all the same id, so only the first is published. A stream's own
          <span class="mono">xmltv id</span> setting wins over this one.
        </p>
      </div>
    </div>
  </div>

  <MoreOptions changed={moreSet} storageKey="epg-export">
    <div class="fs-grid">
      <div data-setting={path('id')}>
        <Field
          node={fprops.id}
          bind:value={exp.id}
          path={path('id')}
          label="Export name"
          help="Names the link (/epg/name.xml) and the export in the status. It does not appear in the file."
        />
      </div>
      <div data-setting={path('days')}>
        <Field
          node={fprops.days}
          bind:value={exp.days}
          path={path('days')}
          label="Days of programmes"
          help="How many days ahead the file covers, 1 to 14. Empty: 7."
        />
      </div>
      <div data-setting={path('write_interval_s')}>
        <Field
          node={fprops.write_interval_s}
          bind:value={exp.write_interval_s}
          path={path('write_interval_s')}
          label="Write at most every (seconds)"
          help="The shortest time between two rewrites of the file when the guide keeps changing. Empty: 60."
        />
      </div>
      <div class="f fs-wide" data-setting={path('channels')}>
        <span class="lbl">Channels in the file</span>
        <div class="choice" role="radiogroup" aria-label="Channels in the file">
          <label class="inl"><input type="radio" name="{uid}-ch" checked={!listed} disabled={!api.editable} onchange={() => delete exp.channels} /> All channels of the source</label>
          <label class="inl"><input type="radio" name="{uid}-ch" checked={listed} disabled={!api.editable} onchange={() => (exp.channels = [])} /> Only these channel ids</label>
        </div>
        {#if listed}
          <TagList bind:items={exp.channels} id="{uid}-chl" label="Channel ids to publish" placeholder="Add a channel id" disabled={!api.editable} />
        {/if}
      </div>
      <div class="fs-wide" data-setting={path('sources')}>
        <Field
          node={fprops.sources}
          bind:value={exp.sources}
          path={path('sources')}
          label="Guide sources it publishes"
          help="Which guide sources go into this file. Empty: all of them."
        />
      </div>
      <div class="fs-wide" data-setting={path('id_map')}>
        <Field
          node={fprops.id_map}
          bind:value={exp.id_map}
          path={path('id_map')}
          label="Rename channel ids"
          help="Replaces channel ids in the file after everything else, old id on the left, new id on the right."
        />
      </div>
    </div>
  </MoreOptions>
</div>

<style>
  /* Several exports under one source are told apart by a hairline, not a box. */
  .pub {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  :global(.pub + .pub) {
    padding-top: var(--s-5);
    border-top: 1px solid var(--line);
  }
  header {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .who {
    display: flex;
    align-items: center;
    gap: var(--s-2);
  }
  .sp {
    flex: 1;
  }
  .note {
    margin: 0;
    padding: var(--s-2) var(--s-3);
    background: var(--navy-tint);
    border-radius: var(--r-control);
    font-size: var(--t-meta);
  }
  .explain {
    margin-top: var(--s-2);
    color: var(--ink-3);
    font-size: var(--t-meta);
    max-width: 62ch;
  }
  .explain p {
    margin: 0 0 var(--s-2);
  }
  .explain ul {
    margin: 0 0 var(--s-2);
    padding-left: 18px;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    min-width: 0;
  }
  .lbl {
    font-size: var(--t-meta);
    line-height: 18px;
    font-weight: 500;
    color: var(--ink-2);
  }
  .inl {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    cursor: pointer;
  }
  .choice {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-4);
    margin: var(--s-1) 0 var(--s-2);
  }
</style>
