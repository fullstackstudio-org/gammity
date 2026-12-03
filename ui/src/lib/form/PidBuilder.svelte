<script lang="ts">
  // The PID selector builder under a PID field: choose what the stream part is (kind, then an
  // optional codec, language and position) from what the input delivers now, with fallbacks
  // (`a | b | c`: the first alternative that matches anything is used). The selector text stays
  // editable; a live line says which PID it resolves to, and the live PIDs can be picked directly.
  // The grammar is docs/pid-selectors.md; the live answer is `GET /streams/{id}/pids/select`.
  import { untrack } from 'svelte';
  import { api, errorText } from '../api';
  import type { PidSelectResponse, SelectablePid } from '../api-types';
  import {
    COMPOUND,
    KINDS,
    KIND_LABEL,
    altText,
    codecsOf,
    emptyParts,
    joinAlts,
    languagesOf,
    matchCount,
    parseAlts,
    parseSelector,
    streamLine,
    type Alt,
    type SelectorKind,
  } from '../pidselect';

  let {
    streamId,
    mode,
    onuse,
    rules = [],
    index = -1,
    idBase,
  }: {
    streamId: string;
    /** `map`: a pid_map `from` (all steps, one stream); `filter`: keep/drop (every match, kind is enough). */
    mode: 'map' | 'filter';
    /** The person pressed "Use": the selector text (or the PID of a quick pick). */
    onuse: (selector: string) => void;
    /** The `from` of every rule of a pid_map, in order, and the index of the rule being edited. */
    rules?: unknown[];
    index?: number;
    idBase: string;
  } = $props();

  let streams = $state<SelectablePid[]>([]);
  let alts = $state<Alt[]>([{ parts: emptyParts(), raw: null }]);
  let text = $state('');
  let results = $state<{ sel: string; pid: number | null; all: number[]; error: string }[]>([]);
  let earlier = $state('');

  const base = () => `/streams/${encodeURIComponent(streamId)}/pids/select`;

  async function loadStreams() {
    try {
      streams = (await api.get<PidSelectResponse>(base())).streams;
    } catch {
      streams = [];
    }
  }
  $effect(() => {
    void loadStreams();
    const t = window.setInterval(() => void loadStreams(), 10_000);
    return () => window.clearInterval(t);
  });

  const kinds = $derived(KINDS.filter((k) => mode === 'map' || k !== 'pid'));
  const quick = $derived(streams.filter((s) => ['video', 'audio', 'subtitle', 'teletext'].includes(s.kind)));
  const isCompound = (a: Alt) => a.raw === null && a.parts.kind !== '' && COMPOUND.has(a.parts.kind);
  const codecs = (a: Alt) => (isCompound(a) ? codecsOf(streams, a.parts.kind) : []);
  const languages = (a: Alt) => (isCompound(a) ? languagesOf(streams, a.parts.kind, a.parts.codec) : []);
  const positions = (a: Alt) => (isCompound(a) && mode === 'map' ? Array.from({ length: matchCount(streams, a.parts) }, (_, i) => String(i)) : []);

  function changed(i: number) {
    const a = alts[i];
    // A choice that no longer fits what is left (a language of another codec) is dropped.
    if (a.parts.language && languages(a).length > 0 && !languages(a).includes(a.parts.language)) a.parts.language = '';
    if (a.parts.position !== '' && positions(a).length < 2) a.parts.position = '';
    text = joinAlts(alts);
  }
  function chooseKind(i: number, kind: string) {
    alts[i].raw = null;
    alts[i].parts = { ...emptyParts(), kind: kind as SelectorKind | '' };
    text = joinAlts(alts);
  }
  function typed(value: string) {
    text = value;
    alts = parseAlts(value);
  }
  function addFallback() {
    alts.push({ parts: emptyParts(), raw: null });
  }
  function remove(i: number) {
    alts.splice(i, 1);
    if (alts.length === 0) alts.push({ parts: emptyParts(), raw: null });
    text = joinAlts(alts);
  }
  function move(i: number, by: number) {
    const j = i + by;
    if (j < 0 || j >= alts.length) return;
    [alts[i], alts[j]] = [alts[j], alts[i]];
    text = joinAlts(alts);
  }

  /** Which PID an alternative resolves to now, and every PID it matches. */
  async function resolveOne(sel: string): Promise<{ sel: string; pid: number | null; all: number[]; error: string }> {
    if (/^\d+$/.test(sel)) return { sel, pid: Number(sel), all: [Number(sel)], error: '' };
    try {
      const got = await api.get<PidSelectResponse>(`${base()}?select=${encodeURIComponent(sel)}`);
      if (got.streams.length > 0) untrack(() => (streams = got.streams));
      if (sel === 'pmt') return { sel, pid: got.pmt_pid ?? null, all: got.pmt_pid != null ? [got.pmt_pid] : [], error: '' };
      if (sel === 'pcr') return { sel, pid: got.pcr_pid ?? null, all: got.pcr_pid != null ? [got.pcr_pid] : [], error: '' };
      return { sel, pid: got.resolved ?? got.matched[0] ?? null, all: got.matched, error: '' };
    } catch (e) {
      return { sel, pid: null, all: [], error: errorText(e) };
    }
  }

  // The live line: every alternative on its own, debounced; an answer to an older text is dropped.
  let asked = 0;
  $effect(() => {
    const sels = text.split('|').map((x) => x.trim()).filter(Boolean);
    const mine = ++asked;
    if (sels.length === 0) {
      results = [];
      return;
    }
    const timer = window.setTimeout(async () => {
      const got = await Promise.all(sels.map(resolveOne));
      if (mine === asked) results = got;
    }, 250);
    return () => window.clearTimeout(timer);
  });

  const line = (pid: number) => {
    const s = streams.find((x) => x.pid === pid);
    return s ? streamLine(s) : `PID ${pid}`;
  };
  const firstHit = $derived(results.findIndex((r) => r.pid !== null));
  const result = $derived.by((): string => {
    if (text.trim() === '') return '';
    if (results.length === 0) return 'Looking at the stream';
    const bad = results.find((r) => r.error);
    if (bad && firstHit < 0) return bad.error;
    if (firstHit < 0) return 'Matches nothing in the stream now';
    const hit = results[firstHit];
    if (mode === 'filter' && hit.all.length > 1 && firstHit === 0 && results.length === 1) return `Matches ${hit.all.length} PIDs: ${hit.all.join(', ')}`;
    const verb = mode === 'map' ? 'Resolves to' : 'Matches';
    if (firstHit === 0) return `${verb} ${line(hit.pid!)}`;
    const missed = results.slice(0, firstHit).map((r) => r.sel).join(', ');
    return `Uses fallback ${firstHit + 1}: ${hit.sel} → ${line(hit.pid!)} (preferred ${missed} matches nothing now)`;
  });
  const resolvedPid = $derived(firstHit >= 0 ? results[firstHit].pid : null);

  // pid_map: a rule before this one that resolves to the same PID wins, so this one never applies.
  $effect(() => {
    const pid = resolvedPid;
    const before = mode === 'map' && index > 0 ? rules.slice(0, index).map((r) => String(r ?? '').trim()) : [];
    earlier = '';
    if (pid === null || before.length === 0) return;
    let live = true;
    void (async () => {
      for (let i = 0; i < before.length; i++) {
        if (before[i] === '') continue;
        const alt = await Promise.all(before[i].split('|').map((x) => x.trim()).filter(Boolean).map(resolveOne));
        const got = alt.find((r) => r.pid !== null)?.pid ?? null;
        if (live && got === pid) {
          earlier = `Rule ${i + 1} already maps this PID; the first match is used.`;
          return;
        }
      }
    })();
    return () => (live = false);
  });
</script>

<div class="pb" data-testid="pid-builder">
  {#each alts as a, i (i)}
    <div class="steps" data-testid="pid-alt">
      <span class="no" title={i === 0 ? 'Preferred' : `Fallback ${i + 1}`}>{i === 0 ? 'Use' : 'Else'}</span>
      {#if a.raw !== null}
        <code class="raw">{a.raw}</code>
      {:else}
        <select class="field compact" id="{idBase}-kind{i}" aria-label="Kind" value={a.parts.kind} onchange={(e) => chooseKind(i, e.currentTarget.value)}>
          <option value="">Kind</option>
          {#each kinds as k (k)}<option value={k}>{KIND_LABEL[k]}</option>{/each}
        </select>
        {#if a.parts.kind === 'pid'}
          <input class="field compact num" aria-label="PID" inputmode="numeric" placeholder="PID" value={a.parts.pid} oninput={(e) => { a.parts.pid = e.currentTarget.value.trim(); changed(i); }} />
        {/if}
        {#if codecs(a).length > 0}
          <select class="field compact" aria-label="Codec" bind:value={a.parts.codec} onchange={() => changed(i)}>
            <option value="">Any codec</option>
            {#each codecs(a) as c (c)}<option value={c}>{c}</option>{/each}
          </select>
        {/if}
        {#if languages(a).length > 0}
          <select class="field compact" aria-label="Language" bind:value={a.parts.language} onchange={() => changed(i)}>
            <option value="">Any language</option>
            {#each languages(a) as l (l)}<option value={l}>{l}</option>{/each}
          </select>
        {/if}
        {#if positions(a).length > 1}
          <select class="field compact" aria-label="Position" bind:value={a.parts.position} onchange={() => changed(i)}>
            <option value="">Any (the first)</option>
            {#each positions(a) as p (p)}<option value={p}>{Number(p) + 1}{['st', 'nd', 'rd'][Number(p)] ?? 'th'} (#{p})</option>{/each}
          </select>
        {/if}
      {/if}
      <span class="acts">
        <button type="button" class="mini" aria-label="Move up" disabled={i === 0} onclick={() => move(i, -1)}>↑</button>
        <button type="button" class="mini" aria-label="Move down" disabled={i === alts.length - 1} onclick={() => move(i, 1)}>↓</button>
        <button type="button" class="mini" aria-label="Remove" disabled={alts.length === 1 && altText(a) === ''} onclick={() => remove(i)}>×</button>
      </span>
    </div>
  {/each}
  <div>
    <button type="button" class="btn small" disabled={alts.some((a) => altText(a) === '')} onclick={addFallback}>Add fallback</button>
  </div>

  <div class="row">
    <input class="field compact mono" aria-label="Selector" placeholder="Selector, for example audio:aac:nld | audio:nld" value={text} oninput={(e) => typed(e.currentTarget.value)} />
    <button type="button" class="btn small primary" disabled={text.trim() === ''} onclick={() => onuse(text.trim())}>{mode === 'map' ? 'Use' : 'Add'}</button>
  </div>
  {#if result}<p class="t-meta live" class:none={result.startsWith('Matches nothing')} data-testid="pid-result">{result}</p>{/if}
  {#if earlier}<p class="t-meta note" data-testid="pid-earlier">{earlier}</p>{/if}

  {#if quick.length > 0}
    <div class="quick" role="group" aria-label="PIDs in the stream now">
      {#each quick as s (s.pid)}
        <button type="button" class="chip" title="Use PID {s.pid}" onclick={() => onuse(String(s.pid))}>{streamLine(s)}</button>
      {/each}
    </div>
  {:else}
    <p class="t-meta">No PIDs in the stream now; type a selector instead.</p>
  {/if}
</div>

<style>
  .pb {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    margin-top: var(--s-2);
    padding: var(--s-3);
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--sunk);
  }
  .steps {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2);
  }
  .no {
    width: 32px;
    font-size: var(--t-small);
    color: var(--ink-3);
  }
  .num {
    width: 80px;
  }
  .raw {
    font-family: var(--font-mono);
    font-size: var(--t-meta);
  }
  .acts {
    margin-left: auto;
    display: flex;
    gap: 2px;
  }
  .mini {
    font: inherit;
    width: 24px;
    height: 24px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--paper);
    color: var(--ink-2);
    cursor: pointer;
  }
  .mini:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .row {
    display: flex;
    gap: var(--s-2);
  }
  .row .field {
    flex: 1;
  }
  .live {
    margin: 0;
    color: var(--ink-2);
  }
  .live.none,
  .note {
    color: var(--warn);
  }
  .note {
    margin: 0;
  }
  .quick {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-1);
  }
  .chip {
    font: inherit;
    font-family: var(--font-mono);
    font-size: var(--t-small);
    padding: 2px 8px;
    border: 1px solid var(--line-strong);
    border-radius: 999px;
    background: var(--paper);
    color: var(--ink);
    cursor: pointer;
  }
  .chip:hover {
    border-color: var(--navy-edge);
    background: var(--navy-tint);
  }
</style>
