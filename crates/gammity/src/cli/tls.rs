//! `gammity tls letsencrypt`, `gammity tls deploy-hook` and `gammity doctor tls`: Let's Encrypt
//! certificates with certbot (an external program) for the HTTP listeners. See docs/tls.md.
//!
//! `letsencrypt` is run by an administrator as root on the server. It checks DNS, finds
//! certbot, picks the challenge (gammity serves certbot's webroot on a listener on port 80;
//! without one, certbot's standalone server when port 80 is free), runs `certbot certonly`
//! with a deploy hook, copies the certificate into `<data_dir>/tls/<name>/` (mode 0600, owned
//! by the service user, so `/etc/letsencrypt` keeps its permissions) and points the listener
//! at the copy through the same config write as the API. A running gammity reloads the file
//! on its own. certbot's timer renews; on every renewal the deploy hook copies the new
//! certificate again, and the listener's file watcher loads it.

use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use gammity_api::acme::{self, CertbotRun, Challenge};
use gammity_api::listener_guard::effective_listeners;
use gammity_api::tls_material::{self, Expectation};
use gammity_config::model::{Listener, ListenerRole, Tls};
use gammity_config::{ConfigStore, MutationMeta, SharedTag, VersionSource};

/// Where certbot keeps its certificates.
pub const LETSENCRYPT_LIVE: &str = "/etc/letsencrypt/live";

/// Options of `gammity tls letsencrypt`.
#[derive(Debug, Clone)]
pub struct LetsEncryptOptions {
    /// The configuration file.
    pub config: PathBuf,
    /// The domains (comma separated or repeated).
    pub domains: Vec<String>,
    /// The account e-mail.
    pub email: String,
    /// The listener that gets the certificate.
    pub listener: Option<SocketAddr>,
    /// The staging CA.
    pub staging: bool,
    /// certbot's standalone server even when a gammity listener serves port 80.
    pub standalone: bool,
    /// Add a listener on port 80 that serves only the challenge when there is none.
    pub create_http_listener: bool,
    /// certbot's `live` directory (tests).
    pub live_dir: PathBuf,
}

/// Options of `gammity tls deploy-hook`.
#[derive(Debug, Clone)]
pub struct DeployHookOptions {
    /// The configuration file (for `settings.data_dir`).
    pub config: PathBuf,
    /// The directory name under `<data_dir>/tls/`.
    pub name: String,
    /// The certificate's directory; default `$RENEWED_LINEAGE` (set by certbot).
    pub lineage: Option<PathBuf>,
}

fn open_store(path: &Path) -> Result<ConfigStore> {
    let store = ConfigStore::open(path).map_err(|e| {
        super::print_config_error(&e);
        anyhow!("{}: configuration is invalid", path.display())
    })?;
    if !store.is_writable() {
        bail!(
            "{}: the configuration is read-only (settings.config_writable: false); point the \
             listener at the certificate by hand",
            path.display()
        );
    }
    store.set_extra_check(gammity_api::listener_check::extra_check());
    Ok(store)
}

fn edit(
    store: &ConfigStore,
    change: impl FnOnce(&mut gammity_config::model::Config) -> Result<(), gammity_config::MutationError>,
) -> Result<()> {
    let meta = MutationMeta {
        actor: Some("cli".to_owned()),
        source: VersionSource::Api,
        shared: SharedTag::default(),
    };
    let revision = store.revision().as_str().to_owned();
    store
        .apply_mutation_as(&meta, &revision, change)
        .map(|_| ())
        .map_err(|e| anyhow!("{e}"))
}

/// The listener that gets the certificate: `wanted`, else the only listener with TLS, else
/// the only one on port 443. `None` with `wanted`: a new listener on that address.
fn target_listener(
    listeners: &[Listener],
    wanted: Option<SocketAddr>,
) -> Result<(SocketAddr, bool)> {
    if let Some(bind) = wanted {
        return Ok((bind, listeners.iter().any(|l| l.bind == bind)));
    }
    let with_tls: Vec<&Listener> = listeners.iter().filter(|l| l.tls.is_some()).collect();
    if let [one] = with_tls.as_slice() {
        return Ok((one.bind, true));
    }
    let on_443: Vec<&Listener> = listeners.iter().filter(|l| l.bind.port() == 443).collect();
    if let [one] = on_443.as_slice() {
        return Ok((one.bind, true));
    }
    bail!(
        "say which listener gets the certificate with --listener (an existing one, or for example \
         --listener 0.0.0.0:443 to add one)"
    )
}

fn port_80_free() -> bool {
    TcpListener::bind(("0.0.0.0", 80)).is_ok()
}

/// Writes a probe file into the webroot and asks the challenge listener for it.
fn probe_challenge(webroot: &Path, listener: SocketAddr) -> Result<(), String> {
    let token = format!("gammity-probe-{}", std::process::id());
    let dir = webroot.join(".well-known").join("acme-challenge");
    let file = dir.join(&token);
    std::fs::write(&file, &token).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    let ip = listener.ip().to_canonical();
    let host = if ip.is_unspecified() {
        "127.0.0.1".to_owned()
    } else {
        ip.to_string()
    };
    let addr: SocketAddr = format!("{host}:{}", listener.port())
        .parse()
        .map_err(|e| format!("{e}"))?;
    let mut last = String::new();
    // A running gammity reloads a changed config within a second or two.
    for _ in 0..8 {
        match http_get(addr, &format!("{}{token}", acme::CHALLENGE_PREFIX)) {
            Ok(body) if body.trim() == token => {
                let _ = std::fs::remove_file(&file);
                return Ok(());
            }
            Ok(body) => {
                last = format!(
                    "unexpected answer: {}",
                    body.chars().take(80).collect::<String>()
                )
            }
            Err(e) => last = e,
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let _ = std::fs::remove_file(&file);
    Err(last)
}

/// A minimal HTTP/1.0 GET (plain HTTP to this host only).
fn http_get(addr: SocketAddr, path: &str) -> Result<String, String> {
    use std::io::{Read as _, Write as _};
    let mut stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("{addr}: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| e.to_string())?;
    write!(
        stream,
        "GET {path} HTTP/1.0\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| e.to_string())?;
    let mut text = String::new();
    stream
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        return Err(head.lines().next().unwrap_or("no answer").to_owned());
    }
    Ok(body.to_owned())
}

/// `gammity tls letsencrypt`.
pub fn letsencrypt(opts: &LetsEncryptOptions) -> Result<()> {
    let domains = acme::parse_domains(&opts.domains);
    if domains.is_empty() {
        bail!("name at least one domain with --domain");
    }
    if let Some(d) = domains
        .iter()
        .find(|d| !acme::valid_domain(d) || d.starts_with("*."))
    {
        bail!("{d}: not a domain name this can certify (wildcards need the DNS challenge)");
    }
    if !opts.email.contains('@') {
        bail!("--email: an e-mail address is required for the Let's Encrypt account");
    }
    let certbot = acme::find_certbot(std::env::var_os("PATH").as_deref())
        .ok_or_else(|| anyhow!("{}", acme::INSTALL_HINT))?;
    let store = open_store(&opts.config)?;
    let config = store.config();
    let listeners = effective_listeners(&config.http.listeners);
    let (bind, exists) = target_listener(&listeners, opts.listener)?;

    for check in acme::dns_check(&domains, &acme::host_addresses()) {
        let mark = if check.ok { "ok" } else { "warning" };
        println!("DNS {mark}: {} {}", check.domain, check.verdict);
    }

    let webroot = acme::webroot(&config, store.path());
    let challenge_dir = webroot.join(".well-known").join("acme-challenge");
    std::fs::create_dir_all(&challenge_dir)
        .with_context(|| format!("cannot create {}", challenge_dir.display()))?;
    give_to_service(&webroot, &opts.config);
    give_to_service(&webroot.join(".well-known"), &opts.config);
    give_to_service(&challenge_dir, &opts.config);

    let challenge_listener = acme::challenge_listener(&config).map(|l| l.bind);
    let challenge = if opts.standalone {
        Challenge::Standalone
    } else if let Some(l) = challenge_listener {
        probe(&webroot, l);
        Challenge::Webroot {
            webroot: webroot.display().to_string(),
        }
    } else if opts.create_http_listener {
        let bind: SocketAddr = "0.0.0.0:80".parse()?;
        edit(&store, move |c| {
            if c.http.listeners.is_empty() {
                c.http.listeners = effective_listeners(&[]);
            }
            c.http.listeners.push(Listener {
                bind,
                roles: vec![ListenerRole::Acme],
                tls: None,
            });
            Ok(())
        })
        .context("adding the challenge listener on port 80 failed")?;
        println!("Added a listener on 0.0.0.0:80 that serves only the ACME challenge.");
        probe(&webroot, bind);
        Challenge::Webroot {
            webroot: webroot.display().to_string(),
        }
    } else if port_80_free() {
        println!(
            "No gammity listener on port 80 and port 80 is free: certbot's own server answers the challenge."
        );
        Challenge::Standalone
    } else {
        bail!(
            "port 80 is used by another program and no gammity listener serves port 80: stop that \
             program, add --create-http-listener (gammity then serves the challenge on 0.0.0.0:80), \
             or add a listener on port 80 yourself"
        );
    };

    let name = domains[0].clone();
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("gammity"));
    let config_path = std::fs::canonicalize(&opts.config).unwrap_or_else(|_| opts.config.clone());
    let run = CertbotRun {
        domains,
        email: opts.email.clone(),
        staging: opts.staging,
        challenge,
        deploy_hook: acme::deploy_hook(&exe, &config_path, &name),
    };
    println!("Running: {} {}", certbot.display(), run.args().join(" "));
    let status = Command::new(&certbot)
        .args(run.args())
        .status()
        .with_context(|| format!("cannot run {}", certbot.display()))?;
    if !status.success() {
        bail!(
            "certbot failed ({status}); see its messages above and /var/log/letsencrypt/letsencrypt.log"
        );
    }
    let lineage = opts.live_dir.join(&name);
    let (cert, key) = install_copy(&lineage, &opts.config, &name)?;
    let tls = Tls {
        cert: cert.display().to_string(),
        key: key.display().to_string(),
        acme: None,
    };
    edit(&store, move |c| {
        if c.http.listeners.is_empty() {
            c.http.listeners = effective_listeners(&[]);
        }
        if exists {
            if let Some(l) = c.http.listeners.iter_mut().find(|l| l.bind == bind) {
                l.tls = Some(tls);
            }
        } else {
            c.http.listeners.push(Listener {
                bind,
                roles: vec![ListenerRole::Api, ListenerRole::Ui, ListenerRole::Play],
                tls: Some(tls),
            });
        }
        Ok(())
    })
    .context("pointing the listener at the certificate failed")?;
    println!(
        "Listener {bind} now uses {} (a running gammity picks it up within seconds).",
        cert.display()
    );
    println!(
        "Renewal: certbot's timer renews the certificate; its deploy hook copies every renewal \
         to {} and gammity loads it. gammity alerts (tls_cert_expiring) when a renewal is late.",
        cert.parent()
            .map_or_else(String::new, |p| p.display().to_string())
    );
    Ok(())
}

fn probe(webroot: &Path, listener: SocketAddr) {
    match probe_challenge(webroot, listener) {
        Ok(()) => println!("gammity serves the ACME challenge on {listener}."),
        Err(e) => println!(
            "warning: gammity does not answer the ACME challenge on {listener} ({e}); is the \
             service running? certbot will fail if Let's Encrypt cannot fetch the challenge"
        ),
    }
}

/// Copies `fullchain.pem` and `privkey.pem` of `lineage` into `<data_dir>/tls/<name>/`
/// (mode 0600, owned like the config file's directory), after checking them. Returns the
/// two paths.
pub fn install_copy(lineage: &Path, config: &Path, name: &str) -> Result<(PathBuf, PathBuf)> {
    let src_cert = lineage.join("fullchain.pem");
    let src_key = lineage.join("privkey.pem");
    let analysis = tls_material::inspect_files(&src_cert, &src_key, &Expectation::default());
    if !analysis.errors.is_empty() {
        bail!(
            "{}: the certificate cannot be used: {}",
            lineage.display(),
            analysis.error_text()
        );
    }
    let loaded = gammity_config::load_file(config).map_err(|e| {
        super::print_config_error(&e);
        anyhow!("{}: configuration is invalid", config.display())
    })?;
    let clean = tls_material::dir_name(None, name);
    let dir = acme::tls_dir(&loaded.config, config, &clean);
    tls_material::create_private_dir(&dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let cert = dir.join("fullchain.pem");
    let key = dir.join("privkey.pem");
    let marker = dir.join("source");
    let key_bytes =
        std::fs::read(&src_key).with_context(|| format!("cannot read {}", src_key.display()))?;
    let cert_bytes =
        std::fs::read(&src_cert).with_context(|| format!("cannot read {}", src_cert.display()))?;
    tls_material::write_private(&key, &key_bytes)
        .with_context(|| format!("cannot write {}", key.display()))?;
    tls_material::write_private(&cert, &cert_bytes)
        .with_context(|| format!("cannot write {}", cert.display()))?;
    tls_material::write_private(&marker, b"letsencrypt\n")
        .with_context(|| format!("cannot write {}", marker.display()))?;
    if let Some(parent) = dir.parent() {
        give_to_service(parent, config);
    }
    for path in [&dir, &cert, &key, &marker] {
        give_to_service(path, config);
    }
    Ok((cert, key))
}

/// Gives `path` the owner of the config file's directory (the service user after
/// `gammity service install`), when this runs as root.
fn give_to_service(path: &Path, config: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let dir = config
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if let Ok(meta) = std::fs::metadata(dir)
            && let Err(e) = std::os::unix::fs::chown(path, Some(meta.uid()), Some(meta.gid()))
            && e.kind() != std::io::ErrorKind::PermissionDenied
        {
            eprintln!(
                "warning: cannot change the owner of {}: {e}",
                path.display()
            );
        }
    }
    #[cfg(not(unix))]
    let _ = (path, config);
}

/// `gammity tls deploy-hook` (certbot runs it after every issue and renewal).
pub fn deploy_hook(opts: &DeployHookOptions) -> Result<()> {
    let lineage = opts
        .lineage
        .clone()
        .or_else(|| std::env::var_os("RENEWED_LINEAGE").map(PathBuf::from))
        .ok_or_else(|| {
            anyhow!(
                "RENEWED_LINEAGE is not set: certbot sets it for deploy hooks (or pass --lineage)"
            )
        })?;
    let (cert, _) = install_copy(&lineage, &opts.config, &opts.name)?;
    println!(
        "gammity: copied the renewed certificate to {}",
        cert.display()
    );
    Ok(())
}

/// Options of `gammity doctor tls`.
#[derive(Debug, Clone)]
pub struct DoctorOptions {
    /// The domains.
    pub domains: Vec<String>,
    /// The configuration file, for the listeners.
    pub config: Option<PathBuf>,
}

/// `gammity doctor tls`: DNS of the domains against this host, port 80, certbot. Read-only;
/// no network access beyond DNS and this host.
pub fn doctor(opts: &DoctorOptions) -> ExitCode {
    let mut problems = 0;
    let domains = acme::parse_domains(&opts.domains);
    let host = acme::host_addresses();
    println!(
        "This host: {}",
        if host.is_empty() {
            "no addresses found".to_owned()
        } else {
            host.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    for check in acme::dns_check(&domains, &host) {
        let mark = if check.ok { "ok  " } else { "FAIL" };
        if !check.ok {
            problems += 1;
        }
        let addrs = if check.addresses.is_empty() {
            String::new()
        } else {
            format!(" [{}]", check.addresses.join(", "))
        };
        println!("{mark} DNS {}{addrs}: {}", check.domain, check.verdict);
    }
    let config = opts
        .config
        .as_deref()
        .and_then(|p| gammity_config::load_file(p).ok());
    let challenge = config
        .as_ref()
        .and_then(|l| acme::challenge_listener(&l.config).map(|l| l.bind));
    let local_80 = acme::port_open(
        "127.0.0.1:80"
            .parse()
            .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 80))),
        Duration::from_secs(1),
    );
    match (challenge, local_80) {
        (Some(l), true) => println!("ok   port 80: gammity serves the ACME challenge on {l}"),
        (Some(l), false) => {
            problems += 1;
            println!(
                "FAIL port 80: the config has a challenge listener on {l} but nothing answers on 127.0.0.1:80 (is gammity running?)"
            );
        }
        (None, true) => println!(
            "warn port 80: another program listens on port 80; use it for the challenge, stop it, or give gammity a listener on port 80"
        ),
        (None, false) => println!(
            "ok   port 80: free; `gammity tls letsencrypt` can use certbot's standalone server or add a challenge listener (--create-http-listener)"
        ),
    }
    println!(
        "hint port 80: Let's Encrypt connects to port 80 of the domain from the internet; open it in firewalls and forward it through NAT (this check cannot test that from here)"
    );
    match acme::find_certbot(std::env::var_os("PATH").as_deref()) {
        Some(p) => println!("ok   certbot: {}", p.display()),
        None => {
            problems += 1;
            println!("FAIL certbot: {}", acme::INSTALL_HINT);
        }
    }
    if problems == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(bind: &str, tls: bool) -> Listener {
        Listener {
            bind: bind.parse().unwrap(),
            roles: vec![ListenerRole::Api],
            tls: tls.then(|| Tls {
                cert: "c".into(),
                key: "k".into(),
                acme: None,
            }),
        }
    }

    #[test]
    fn the_target_listener_is_named_found_or_asked_for() {
        let wanted: SocketAddr = "0.0.0.0:443".parse().unwrap();
        assert_eq!(
            target_listener(&[l("0.0.0.0:8000", false)], Some(wanted)).unwrap(),
            (wanted, false)
        );
        assert_eq!(
            target_listener(&[l("0.0.0.0:8000", false), l("0.0.0.0:8443", true)], None).unwrap(),
            ("0.0.0.0:8443".parse().unwrap(), true)
        );
        assert_eq!(
            target_listener(&[l("0.0.0.0:8000", false), l("0.0.0.0:443", false)], None).unwrap(),
            (wanted, true)
        );
        assert!(target_listener(&[l("0.0.0.0:8000", false)], None).is_err());
    }
}
