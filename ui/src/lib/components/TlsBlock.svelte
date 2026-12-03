<script lang="ts">
  import Toggle from './/Toggle.svelte';
  // Settings > TLS: the certificate of every HTTPS listener (names, issuer, expiry, fingerprint,
  // what is wrong), an upload that recognises whatever files people have (PEM in any order, a
  // full chain, separate key, DER, PKCS#12/PFX with its password), and Let's Encrypt: the built-in
  // ACME client (domains and an address, one button; it renews by itself), with certbot as the
  // expert alternative under More options (it needs root: the dashboard checks DNS and certbot
  // and shows the one command to run on the server). Changing the TLS of the listener this page uses opens the reconnect dialog
  // (ListenerReconnect.svelte). Administrators only (the server refuses others as well).
  import { onMount } from 'svelte';
  import { api, ApiFailure, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { live } from '../live.svelte';
  import { toasts } from '../toast.svelte';
  import { expiryWords, ITEM_WORDS, looksLikePkcs12, splitDomains, toBase64 } from '../tlsview';
  import AdvancedSection from './AdvancedSection.svelte';
  import CopyField from './CopyField.svelte';
  import Icon from './Icon.svelte';
  import '../../pages/link/drawer.css';

  interface Finding {
    kind: string;
    message: string;
  }
  interface CertSummary {
    subject: string;
    common_name?: string | null;
    issuer: string;
    names: string[];
    not_before: string;
    not_after: string;
    days_left: number;
    fingerprint_sha256: string;
    is_ca: boolean;
    self_signed: boolean;
  }
  interface ListenerTls {
    bind: string;
    roles: string[];
    cert: string;
    key: string;
    source: 'uploaded' | 'letsencrypt' | 'acme' | 'file';
    chain: CertSummary[];
    key_type?: string | null;
    errors: Finding[];
    warnings: Finding[];
  }
  interface Overview {
    listeners: ListenerTls[];
    plain: { bind: string; roles: string[] }[];
    expiry_days: number;
    tls_dir: string;
    acme_webroot: string;
    challenge_listener?: string | null;
    certbot?: string | null;
  }
  interface Analysis {
    items: { file: string; kind: string; detail: string }[];
    chain: CertSummary[];
    key_type?: string | null;
    errors: Finding[];
    warnings: Finding[];
  }
  interface DnsCheck {
    domain: string;
    addresses: string[];
    local: string[];
    verdict: string;
    ok: boolean;
  }
  type AcmePhase = 'checking_dns' | 'ordering' | 'validating' | 'issuing' | 'installing';
  interface AcmeCert {
    cert: string;
    listeners: string[];
    domains: string[];
    email: string;
    staging: boolean;
    directory: string;
    skip_dns_check: boolean;
    state: 'pending' | 'valid' | 'renewing' | 'failed';
    phase?: AcmePhase;
    issuer?: string;
    names: string[];
    not_after_ms?: number;
    days_left?: number;
    auto_renew: boolean;
    next_attempt_ms: number;
    last_attempt_ms?: number;
    last_success_ms?: number;
    last_error?: string;
    failures: number;
    dns?: DnsCheck[];
  }
  interface AcmeStatus {
    certificates: AcmeCert[];
    challenge_listener?: string | null;
  }
  interface LetsEncryptPlan {
    domains: string[];
    dns: DnsCheck[];
    certbot?: string | null;
    install_hint?: string;
    challenge: { method: 'webroot' | 'standalone'; webroot?: string };
    created_listener: boolean;
    command: string;
    why_root: string;
  }

  const uid = $props.id();
  let overview = $state.raw<Overview | null>(null);
  let failure = $state<string | null>(null);

  let acmeStatus = $state.raw<AcmeStatus | null>(null);

  async function loadAcme() {
    try {
      acmeStatus = await api.get<AcmeStatus>('/tls/acme');
    } catch {
      /* the overview reports the failure */
    }
  }

  async function load() {
    try {
      overview = await api.get<Overview>('/tls');
      failure = null;
      void loadAcme();
    } catch (e) {
      failure = e instanceof ApiFailure && e.status === 403 ? 'Only administrators can manage certificates.' : errorText(e);
    }
  }
  onMount(() => void load());
  let seen = live.configChange.seq;
  $effect(() => {
    const seq = live.configChange.seq;
    if (seq !== seen) {
      seen = seq;
      void load();
    }
  });

  const allListeners = $derived([...(overview?.listeners.map((l) => l.bind) ?? []), ...(overview?.plain.map((l) => l.bind) ?? [])]);
  const SOURCE_WORDS: Record<ListenerTls['source'], string> = {
    uploaded: 'Uploaded here',
    letsencrypt: "Let's Encrypt (certbot)",
    acme: "Let's Encrypt, renewed by gammity",
    file: 'File named in the config',
  };

  // ---- upload --------------------------------------------------------------------------
  let target = $state('');
  let files = $state.raw<File[]>([]);
  let password = $state('');
  let analysis = $state.raw<Analysis | null>(null);
  let checking = $state(false);
  let installing = $state(false);
  let uploadError = $state<string | null>(null);
  let input: HTMLInputElement | undefined = $state();
  let dragging = $state(false);

  $effect(() => {
    if (!target && allListeners.length > 0) target = allListeners[0];
  });
  const wantsPassword = $derived(files.some((f) => looksLikePkcs12(f.name)));

  function pick(list: FileList | null | undefined) {
    if (!list || list.length === 0) return;
    files = [...files, ...Array.from(list)].slice(0, 8);
    analysis = null;
    uploadError = null;
  }

  function removeFile(i: number) {
    files = files.filter((_, n) => n !== i);
    analysis = null;
  }

  async function body() {
    const encoded = await Promise.all(
      files.map(async (f) => ({ name: f.name, data: toBase64(new Uint8Array(await f.arrayBuffer())) })),
    );
    return {
      listener: target || undefined,
      files: encoded,
      password: password || undefined,
      hosts: [location.hostname],
    };
  }

  async function check() {
    if (files.length === 0) {
      uploadError = 'Choose the certificate and key files first.';
      return;
    }
    checking = true;
    uploadError = null;
    try {
      const reply = await api.post<{ analysis: Analysis }>('/tls/inspect', await body());
      analysis = reply.analysis;
    } catch (e) {
      uploadError = errorText(e);
    } finally {
      checking = false;
    }
  }

  async function install() {
    installing = true;
    uploadError = null;
    try {
      await api.post('/tls/upload', await body());
      toasts.show('ok', `Certificate installed on ${target}. The listener uses it within seconds.`);
      files = [];
      password = '';
      analysis = null;
      await load();
    } catch (e) {
      uploadError = errorText(e);
    } finally {
      installing = false;
    }
  }

  // ---- Let's Encrypt (built-in ACME client) --------------------------------------------
  const NEW_443 = '0.0.0.0:443';
  let acmeDomains = $state('');
  let acmeEmail = $state('');
  let acmeListener = $state('');
  let acmeStaging = $state(false);
  let behindNat = $state(false);
  let acmeCreateHttp = $state(true);
  let useCertbot = $state(false);
  let ordering = $state(false);
  let acmeError = $state<string | null>(null);
  let watching = $state(false);

  // Listeners that can serve HTTPS (port 80 stays plain HTTP for the challenge), and a new one
  // on port 443 when there is none.
  const httpsTargets = $derived.by(() => {
    const list = allListeners.filter((b) => !b.endsWith(':80'));
    return list.some((b) => b.endsWith(':443')) ? list : [NEW_443, ...list];
  });
  $effect(() => {
    if (acmeListener || !overview) return;
    acmeListener =
      overview.listeners.find((l) => l.source === 'acme')?.bind ??
      overview.listeners[0]?.bind ??
      (httpsTargets.find((b) => b.endsWith(':443')) || NEW_443);
  });
  const challengeListener = $derived(acmeStatus?.challenge_listener ?? overview?.challenge_listener ?? null);

  const STEPS: { label: string; phases: AcmePhase[] }[] = [
    { label: 'Checking DNS', phases: ['checking_dns'] },
    { label: 'Validating the domains', phases: ['ordering', 'validating'] },
    { label: 'Issued', phases: ['issuing', 'installing'] },
  ];
  function stepOf(c: AcmeCert): number {
    if (c.phase) return STEPS.findIndex((s) => s.phases.includes(c.phase as AcmePhase));
    return c.state === 'valid' ? STEPS.length : -1;
  }
  const STATE_WORDS: Record<AcmeCert['state'], { text: string; tone: 'ok' | 'warn' | 'bad' }> = {
    pending: { text: 'Waiting for the certificate', tone: 'warn' },
    valid: { text: 'Valid', tone: 'ok' },
    renewing: { text: 'Renewing', tone: 'ok' },
    failed: { text: 'Last attempt failed', tone: 'bad' },
  };
  function when(ms?: number): string {
    if (!ms) return '';
    const d = new Date(ms);
    return `${d.toISOString().slice(0, 10)} ${d.toTimeString().slice(0, 5)}`;
  }

  // Follow an order until it is done (the server answers within seconds, the CA within a minute).
  async function follow() {
    if (watching) return;
    watching = true;
    const started = Date.now();
    try {
      while (Date.now() - started < 180_000) {
        await new Promise((r) => setTimeout(r, 1500));
        await loadAcme();
        const busy = acmeStatus?.certificates.some((c) => c.phase || c.state === 'renewing') ?? false;
        if (!busy && Date.now() - started > 8000) break;
      }
    } finally {
      watching = false;
      await load();
    }
  }

  async function getCertificate() {
    const list = splitDomains(acmeDomains);
    if (list.length === 0) {
      acmeError = 'Enter the domain name of this server.';
      return;
    }
    if (!acmeEmail.includes('@')) {
      acmeError = 'Enter an e-mail address for the Let’s Encrypt account.';
      return;
    }
    ordering = true;
    acmeError = null;
    try {
      await api.post('/tls/acme', {
        listener: acmeListener || NEW_443,
        domains: list,
        email: acmeEmail.trim(),
        staging: acmeStaging,
        skip_dns_check: behindNat,
        create_http_listener: !challengeListener && acmeCreateHttp,
      });
      toasts.show('ok', `Requesting a certificate for ${list.join(', ')}.`);
      await load();
      void follow();
    } catch (e) {
      acmeError = errorText(e);
    } finally {
      ordering = false;
    }
  }

  let renewing = $state<string | null>(null);
  async function renewNow(c: AcmeCert) {
    renewing = c.cert;
    try {
      await api.post('/tls/acme/renew', { listener: c.listeners[0] });
      toasts.show('ok', `Renewing the certificate for ${c.domains.join(', ')}.`);
      void follow();
    } catch (e) {
      toasts.show('bad', errorText(e));
    } finally {
      renewing = null;
    }
  }

  // ---- Let's Encrypt through certbot (More options) ------------------------------------
  let domains = $state('');
  let email = $state('');
  let leListener = $state('');
  let staging = $state(false);
  let createHttp = $state(true);
  let preparing = $state(false);
  let plan = $state.raw<LetsEncryptPlan | null>(null);
  let leError = $state<string | null>(null);

  async function prepare() {
    const list = splitDomains(domains);
    if (list.length === 0) {
      leError = 'Enter the domain name of this server.';
      return;
    }
    if (!email.includes('@')) {
      leError = 'Enter an e-mail address for the Let’s Encrypt account.';
      return;
    }
    preparing = true;
    leError = null;
    try {
      const reqBody = {
        domains: list,
        email: email.trim(),
        listener: leListener || undefined,
        staging,
        create_http_listener: !overview?.challenge_listener && createHttp,
      };
      plan = await api.post<LetsEncryptPlan>('/tls/letsencrypt', reqBody);
      await load();
    } catch (e) {
      leError = errorText(e);
    } finally {
      preparing = false;
    }
  }
</script>

{#if auth.canAdmin}
  <div class="tls" data-block="tls">
    <section aria-labelledby="{uid}-certs">
      <h3 id="{uid}-certs">Certificates</h3>
      {#if failure}
        <p class="bad" role="alert">{failure}</p>
      {:else if overview === null}
        <p class="muted">Loading the certificates.</p>
      {:else}
        {#if overview.listeners.length === 0}
          <p class="muted">No listener uses HTTPS yet: every address below speaks plain HTTP. Upload a certificate or get one from Let's Encrypt to serve HTTPS.</p>
        {/if}
        {#each overview.listeners as l (l.bind)}
          {@const leaf = l.chain[0]}
          {@const exp = leaf ? expiryWords(leaf.days_left, overview.expiry_days) : null}
          <article class="cert" data-listener={l.bind} aria-label="Certificate of {l.bind}">
            <header>
              <span class="lock" class:bad={l.errors.length > 0}><Icon name="lock" size={16} /></span>
              <span class="mono bind">https://{l.bind}</span>
              {#if exp}<span class="pill {exp.tone}" data-expiry>{exp.text}</span>{/if}
              <span class="t-meta muted src">{SOURCE_WORDS[l.source]}</span>
            </header>
            {#if leaf}
              <dl class="facts">
                <div><dt>Names</dt><dd>{leaf.names.join(', ') || leaf.subject}</dd></div>
                <div><dt>Issuer</dt><dd>{leaf.self_signed ? 'Self-signed' : leaf.issuer}</dd></div>
                <div><dt>Valid until</dt><dd class="num">{leaf.not_after.slice(0, 10)}</dd></div>
                <div><dt>Chain</dt><dd>{l.chain.length} {l.chain.length === 1 ? 'certificate' : 'certificates'}{l.key_type ? `, ${l.key_type} key` : ''}</dd></div>
              </dl>
              <div class="fp">
                <span class="t-meta muted">SHA-256 fingerprint</span>
                <CopyField value={leaf.fingerprint_sha256} label="SHA-256 fingerprint of {l.bind}" what="Fingerprint copied." />
              </div>
            {/if}
            {#if l.errors.length + l.warnings.length > 0}
              <ul class="findings">
                {#each l.errors as f (f.message)}<li class="bad"><Icon name="warn" size={14} /> {f.message}</li>{/each}
                {#each l.warnings as f (f.message)}<li class="warn"><Icon name="info" size={14} /> {f.message}</li>{/each}
              </ul>
            {/if}
            <p class="t-meta muted paths"><span class="mono">{l.cert}</span></p>
          </article>
        {/each}
        {#if overview.plain.length > 0}
          <p class="t-small plain">
            Plain HTTP: {#each overview.plain as p, i (p.bind)}<span class="mono">{p.bind}</span>{i < overview.plain.length - 1 ? ', ' : ''}{/each}
          </p>
        {/if}
        <p class="t-meta muted">
          An alert (<span class="mono">tls_cert_expiring</span>) goes out {overview.expiry_days > 0 ? `${overview.expiry_days} days before a certificate expires` : 'never: the expiry alert is off'}.
          Change it in <a href="#/settings/alerts">Settings, Alerts</a>.
        </p>
      {/if}
    </section>

    <section aria-labelledby="{uid}-up" class="panel">
      <header>
        <h3 id="{uid}-up">Upload a certificate</h3>
        <p class="t-meta">Drop all the files you got, in any form: certificate, intermediates or a full chain, the private key, or one PKCS#12/PFX file. gammity sorts them, checks that the key belongs to the certificate and stores them privately.</p>
      </header>
      <div class="ld-form">
        <div class="ld-field">
          <label class="ld-label" for="{uid}-target">Listener</label>
          <select id="{uid}-target" class="field mono" bind:value={target}>
            {#each allListeners as b (b)}<option value={b}>{b}</option>{/each}
          </select>
        </div>
        <div
          class="drop"
          class:on={dragging}
          role="button"
          tabindex="0"
          aria-label="Choose certificate files"
          onclick={() => input?.click()}
          onkeydown={(e) => (e.key === 'Enter' || e.key === ' ') && (e.preventDefault(), input?.click())}
          ondragover={(e) => (e.preventDefault(), (dragging = true))}
          ondragleave={() => (dragging = false)}
          ondrop={(e) => (e.preventDefault(), (dragging = false), pick(e.dataTransfer?.files))}
        >
          <Icon name="download" size={18} />
          <span>Drop files here or <u>choose files</u></span>
          <span class="t-meta muted">.pem .crt .cer .key .der .p12 .pfx</span>
        </div>
        <input
          bind:this={input}
          class="sr-only"
          type="file"
          multiple
          accept=".pem,.crt,.cer,.key,.der,.p12,.pfx,.txt"
          aria-label="Certificate files"
          data-testid="tls-files"
          onchange={(e) => pick((e.currentTarget as HTMLInputElement).files)}
        />
        {#if files.length > 0}
          <ul class="files" aria-label="Chosen files">
            {#each files as f, i (f.name + i)}
              <li><span class="mono">{f.name}</span> <button type="button" class="btn ghost small" aria-label="Remove {f.name}" onclick={() => removeFile(i)}><Icon name="close" size={12} /></button></li>
            {/each}
          </ul>
        {/if}
        {#if wantsPassword}
          <div class="ld-field">
            <label class="ld-label" for="{uid}-pw">Password of the PKCS#12/PFX file</label>
            <input id="{uid}-pw" class="field" type="password" autocomplete="off" bind:value={password} />
          </div>
        {/if}
        {#if analysis}
          <div class="result" aria-label="What the files hold" data-usable={analysis.errors.length === 0}>
            <ul class="items">
              {#each analysis.items as it, i (i)}
                <li><span class="kind">{ITEM_WORDS[it.kind] ?? it.kind}</span> <span class="t-small">{it.detail}</span> <span class="t-meta muted mono">{it.file}</span></li>
              {/each}
            </ul>
            {#if analysis.chain[0]}
              {@const leaf = analysis.chain[0]}
              <p class="t-small">For <strong>{leaf.names.join(', ')}</strong>, issued by {leaf.self_signed ? 'itself (self-signed)' : leaf.issuer}, valid until {leaf.not_after.slice(0, 10)}.</p>
            {/if}
            {#if analysis.errors.length + analysis.warnings.length > 0}
              <ul class="findings">
                {#each analysis.errors as f (f.message)}<li class="bad"><Icon name="warn" size={14} /> {f.message}</li>{/each}
                {#each analysis.warnings as f (f.message)}<li class="warn"><Icon name="info" size={14} /> {f.message}</li>{/each}
              </ul>
            {:else}
              <p class="ok"><Icon name="check" size={14} /> The key belongs to the certificate and the chain is complete.</p>
            {/if}
          </div>
        {/if}
        {#if uploadError}<p class="ld-err" role="alert">{uploadError}</p>{/if}
        <div class="row">
          <button type="button" class="btn" disabled={checking || files.length === 0} onclick={check}>{checking ? 'Checking' : 'Check files'}</button>
          <button type="button" class="btn primary" disabled={installing || !analysis || analysis.errors.length > 0 || !target} onclick={install}>
            {installing ? 'Installing' : `Install on ${target || 'listener'}`}
          </button>
        </div>
      </div>
    </section>

    <section aria-labelledby="{uid}-acme" class="panel" data-block="acme">
      <header>
        <h3 id="{uid}-acme">Let's Encrypt</h3>
        <p class="t-meta">A free certificate that gammity gets and renews by itself, 30 days before it expires.</p>
      </header>
      {#each acmeStatus?.certificates ?? [] as c (c.cert)}
        {@const st = STATE_WORDS[c.state]}
        {@const step = stepOf(c)}
        <div class="acme-cert" data-acme-cert={c.domains[0]} aria-label="Let's Encrypt certificate for {c.domains.join(', ')}">
          <div class="acme-head">
            <span class="mono bind">{c.domains.join(', ')}</span>
            <span class="pill {st.tone}" data-acme-state={c.state}>{st.text}</span>
            {#if c.staging}<span class="t-meta muted">Test certificate</span>{/if}
          </div>
          {#if c.phase || (watching && c.state === 'pending')}
            <ol class="steps" aria-label="Progress">
              {#each STEPS as s, i (s.label)}
                <li class:done={i < step} class:now={i === step}>
                  {#if i < step}<Icon name="check" size={14} />{:else}<span class="dot" aria-hidden="true"></span>{/if}
                  {s.label}
                </li>
              {/each}
            </ol>
          {/if}
          <dl class="facts">
            <div><dt>Listener</dt><dd class="mono">{c.listeners.join(', ')}</dd></div>
            {#if c.not_after_ms}
              <div><dt>Valid until</dt><dd class="num">{when(c.not_after_ms).slice(0, 10)}{c.days_left !== undefined ? ` (${c.days_left} days)` : ''}</dd></div>
            {/if}
            <div><dt>Auto-renew</dt><dd>On</dd></div>
            <div><dt>{c.state === 'valid' ? 'Next renewal' : 'Next attempt'}</dt><dd class="num">{c.phase ? 'Now' : when(c.next_attempt_ms)}</dd></div>
            {#if c.issuer}<div><dt>Issuer</dt><dd>{c.issuer}</dd></div>{/if}
          </dl>
          {#if c.last_error && c.state !== 'valid'}
            <p class="bad t-small" role="status"><Icon name="warn" size={14} /> {c.last_error}</p>
          {/if}
          <div class="row">
            <button type="button" class="btn small" disabled={!!c.phase || renewing === c.cert} onclick={() => renewNow(c)}>
              {c.phase ? 'Working' : 'Renew now'}
            </button>
          </div>
        </div>
      {/each}
      <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void getCertificate())}>
        <div class="two">
          <div class="ld-field">
            <label class="ld-label" for="{uid}-adom">Domain names</label>
            <input id="{uid}-adom" class="field mono" autocomplete="off" spellcheck="false" placeholder="tv.example.com" bind:value={acmeDomains} />
            <p class="ld-hint">Their DNS must point at this server. Several: separate with commas.</p>
          </div>
          <div class="ld-field">
            <label class="ld-label" for="{uid}-amail">E-mail for the account</label>
            <input id="{uid}-amail" class="field" type="email" autocomplete="email" placeholder="ops@example.com" bind:value={acmeEmail} />
            <p class="ld-hint">Let's Encrypt writes here when a certificate is about to expire.</p>
          </div>
        </div>
        <div class="ld-field">
          <label class="ld-label" for="{uid}-alis">Listener</label>
          <select id="{uid}-alis" class="field mono" bind:value={acmeListener}>
            {#each httpsTargets as b (b)}<option value={b}>{b}{allListeners.includes(b) ? '' : ' (new)'}</option>{/each}
          </select>
        </div>
        <div class="ld-checks">
          {#if challengeListener}
            <p class="t-small">Listener <span class="mono">{challengeListener}</span> answers the challenge.</p>
          {:else}
            <Toggle
              checked={acmeCreateHttp}
              onchange={(v) => (acmeCreateHttp = v)}
              label="Add a listener on port 80 for the challenge"
              help="Let's Encrypt checks the domain over plain HTTP on port 80. This listener serves nothing but that check."
            />
          {/if}
        </div>
        {#if acmeError}<p class="ld-err" role="alert">{acmeError}</p>{/if}
        <div class="row"><button type="submit" class="btn primary" disabled={ordering}>{ordering ? 'Requesting' : 'Get certificate'}</button></div>
        <AdvancedSection title="More options" storageKey="tls-acme">
          {#snippet children()}
            <div class="ld-checks">
              <Toggle
                checked={acmeStaging}
                onchange={(v) => (acmeStaging = v)}
                label="Test certificate"
                help="From the Let's Encrypt staging service: browsers do not trust it, but its limits are high. Good for a first try."
              />
              <Toggle
                checked={behindNat}
                onchange={(v) => (behindNat = v)}
                label="Request even when DNS points elsewhere"
                help="For a server behind a NAT or proxy that forwards port 80 here, where the DNS check cannot see the way."
              />
              <Toggle
                checked={useCertbot}
                onchange={(v) => (useCertbot = v)}
                label="Use certbot instead"
                help="Certificates from certbot on this server, renewed by certbot's timer. certbot needs root: gammity prepares everything and gives you one command to run."
              />
            </div>
          {/snippet}
        </AdvancedSection>
      </form>
    </section>

    {#if useCertbot}
    <section aria-labelledby="{uid}-le" class="panel" data-block="certbot">
      <header>
        <h3 id="{uid}-le">Let's Encrypt with certbot</h3>
        <p class="t-meta">A free certificate that renews by itself, through certbot on this server. certbot needs root, so gammity prepares and checks everything here and gives you one command to run.</p>
      </header>
      <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void prepare())}>
        <div class="two">
          <div class="ld-field">
            <label class="ld-label" for="{uid}-dom">Domain names</label>
            <input id="{uid}-dom" class="field mono" autocomplete="off" spellcheck="false" placeholder="tv.example.com" bind:value={domains} />
            <p class="ld-hint">Their DNS must point at this server. Several: separate with commas.</p>
          </div>
          <div class="ld-field">
            <label class="ld-label" for="{uid}-mail">E-mail for the account</label>
            <input id="{uid}-mail" class="field" type="email" autocomplete="email" placeholder="ops@example.com" bind:value={email} />
            <p class="ld-hint">Let's Encrypt writes here when a certificate is about to expire.</p>
          </div>
        </div>
        <div class="ld-field">
          <label class="ld-label" for="{uid}-lel">Listener</label>
          <select id="{uid}-lel" class="field mono" bind:value={leListener}>
            <option value="">The listener with HTTPS, or the one on port 443</option>
            {#each allListeners as b (b)}<option value={b}>{b}</option>{/each}
          </select>
        </div>
        <div class="ld-checks">
          {#if overview && !overview.challenge_listener}
            <Toggle
              checked={createHttp}
              onchange={(v) => (createHttp = v)}
              label="Add a listener on port 80 for the challenge"
              help="Let's Encrypt checks the domain over plain HTTP on port 80. This listener serves nothing but that check. Without it, certbot answers itself, which needs port 80 free."
            />
          {:else if overview?.challenge_listener}
            <p class="t-small">Listener <span class="mono">{overview.challenge_listener}</span> answers the challenge.</p>
          {/if}
          <Toggle
            checked={staging}
            onchange={(v) => (staging = v)}
            label="Test certificate"
            help="From the Let's Encrypt staging service: browsers do not trust it, but its limits are high. Good for a first try."
          />
        </div>
        {#if leError}<p class="ld-err" role="alert">{leError}</p>{/if}
        <div class="row"><button type="submit" class="btn primary" disabled={preparing}>{preparing ? 'Checking' : 'Check and prepare'}</button></div>
      </form>
      {#if plan}
        <div class="result" aria-label="Let's Encrypt preparation">
          <ul class="findings">
            {#each plan.dns as d (d.domain)}
              <li class={d.ok ? 'ok' : 'bad'}><Icon name={d.ok ? 'check' : 'warn'} size={14} /> <span class="mono">{d.domain}</span> {d.verdict}</li>
            {/each}
            {#if plan.certbot}
              <li class="ok"><Icon name="check" size={14} /> certbot found: <span class="mono">{plan.certbot}</span></li>
            {:else}
              <li class="bad"><Icon name="warn" size={14} /> {plan.install_hint}</li>
            {/if}
            <li class="ok">
              <Icon name="check" size={14} />
              {plan.challenge.method === 'webroot' ? 'gammity answers the challenge on port 80' : 'certbot answers the challenge on port 80 itself (it must be free)'}{plan.created_listener ? '; the challenge listener was added' : ''}.
            </li>
          </ul>
          <p class="t-small">Run this on the server as root:</p>
          <CopyField value={plan.command} label="Command for Let's Encrypt" what="Command copied." />
          <p class="t-meta muted">{plan.why_root} Renewals run from certbot's timer; gammity alerts when one is late.</p>
        </div>
      {/if}
    </section>
    {/if}
  </div>
{/if}

<style>
  .tls {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  h3 {
    margin: 0 0 var(--s-2);
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .panel {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    max-width: 760px;
    padding: var(--s-4);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
  }
  .panel header p {
    margin: 2px 0 0;
  }
  .cert {
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
    padding: var(--s-3) var(--s-4);
    margin-bottom: var(--s-3);
    max-width: 760px;
  }
  .acme-cert {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    padding-bottom: var(--s-3);
    border-bottom: 1px solid var(--line);
  }
  .acme-head {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .acme-cert .facts {
    margin-top: 0;
  }
  .steps {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-4);
    font-size: var(--t-small);
    color: var(--ink-2);
  }
  .steps li {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .steps .dot {
    width: 6px;
    height: 6px;
    margin: 0 4px;
    border-radius: 50%;
    background: currentColor;
    opacity: 0.5;
  }
  .steps li.done {
    color: var(--onair);
  }
  .steps li.now {
    color: var(--ink);
    font-weight: 500;
  }
  .cert header {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .lock {
    display: inline-grid;
    color: var(--onair);
  }
  .lock.bad {
    color: var(--alarm);
  }
  .bind {
    font-weight: 500;
  }
  .src {
    margin-left: auto;
  }
  .pill {
    font-size: var(--t-meta);
    line-height: 18px;
    padding: 0 8px;
    border-radius: 9px;
    border: 1px solid var(--line);
  }
  .pill.ok {
    color: var(--ink-2);
  }
  .pill.warn {
    color: var(--warn);
    border-color: currentColor;
  }
  .pill.bad {
    color: var(--alarm);
    border-color: currentColor;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(170px, 1fr));
    gap: 8px 20px;
    margin: var(--s-3) 0 0;
  }
  .facts dt {
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .facts dd {
    margin: 2px 0 0;
    overflow-wrap: anywhere;
  }
  .fp {
    display: flex;
    flex-direction: column;
    gap: 2px;
    margin-top: var(--s-3);
  }
  .paths {
    margin: var(--s-2) 0 0;
    overflow-wrap: anywhere;
  }
  .plain {
    margin: 0 0 var(--s-2);
  }
  .findings {
    list-style: none;
    margin: var(--s-2) 0 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: var(--t-small);
  }
  .findings li {
    display: flex;
    gap: 6px;
    align-items: baseline;
    overflow-wrap: anywhere;
  }
  .drop {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 4px;
    padding: var(--s-4);
    border: 1px dashed var(--line-strong);
    border-radius: var(--r-panel);
    background: var(--sunk);
    cursor: pointer;
    text-align: center;
  }
  .drop.on {
    border-color: var(--accent, var(--ink));
  }
  .files {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .files li {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 4px 2px 8px;
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    font-size: var(--t-small);
  }
  .result {
    padding: var(--s-3);
    border-left: 3px solid var(--line-strong);
    background: var(--sunk);
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .items {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .kind {
    font-weight: 500;
  }
  .row {
    display: flex;
    gap: var(--s-2);
    flex-wrap: wrap;
  }
  .two {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
    gap: var(--s-4);
  }
  .muted {
    color: var(--ink-2);
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--warn);
  }
  .bad {
    color: var(--alarm);
  }
  p {
    margin: 0;
  }
  p a {
    color: inherit;
    text-decoration: underline;
  }
</style>
