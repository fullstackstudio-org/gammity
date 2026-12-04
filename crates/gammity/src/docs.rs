//! Links to the documentation printed by the command line. One table, so the pages are easy to
//! keep in sync (a test checks that each page exists in `docs/`).

use crate::term::Style;

/// Base address of the published documentation.
pub const BASE: &str = "https://gammity.com/docs";

/// Documentation home.
pub const HOME: &str = "";
/// Quick start.
pub const QUICK_START: &str = "quick-start";
/// `gammity update`.
pub const UPDATE: &str = "quick-start/update";
/// Going back to the previous version.
pub const ROLLBACK: &str = "quick-start/update#go-back";
/// Running as a service, `status`, `restart`, `reload`.
pub const SERVICE: &str = "quick-start/service";
/// Operations: installing, updating, reloading.
pub const OPERATIONS: &str = "operations";
/// Editing the config while gammity runs.
pub const RELOAD: &str = "operations#editing-while-running";
/// Configuration URLs and validation.
pub const CONFIG: &str = "config-urls";
/// Host diagnostics.
pub const DOCTOR: &str = "operations#checking-the-host-gammity-doctor-net";
/// The tuning guide behind `gammity doctor net`.
pub const DOCTOR_NET: &str = "perf#tuning-guide-gammity-doctor-net";
/// HTTPS and certificates.
pub const TLS: &str = "tls";
/// Let's Encrypt.
pub const LETSENCRYPT: &str = "letsencrypt";
/// Importing another product's configuration.
pub const IMPORT: &str = "import";
/// Inputs.
pub const INPUTS: &str = "inputs";
/// Outputs.
pub const OUTPUTS: &str = "outputs";
/// The command line.
pub const CLI: &str = "cli";
/// `gammity check`.
pub const CHECK: &str = "cli#gammity-check";
/// `gammity config convert-nodes`.
pub const CONVERT_NODES: &str = "cli#gammity-config-convert-nodes";
/// `gammity doctor tls`.
pub const DOCTOR_TLS: &str = "tls#gammity-doctor-tls";
/// The DNS check of Let's Encrypt.
pub const LE_DNS: &str = "letsencrypt#the-dns-check";
/// The Let's Encrypt challenge on port 80.
pub const LE_CHALLENGE: &str = "letsencrypt#the-challenge";
/// certbot.
pub const CERTBOT: &str = "tls#lets-encrypt-with-certbot";
/// Reading DVB subtitles with OCR (the models).
pub const OCR: &str = "subtitles#ocr-of-dvb-subtitles";
/// API tokens, users and roles.
pub const API_AUTH: &str = "api#authentication";
/// Signed viewer tokens (`gammity token sign`, `keygen`, `rotate`).
pub const VIEWER_TOKENS: &str = "viewer-tokens";
/// Locked-out users.
pub const USERS: &str = "cli#gammity-user";
/// Subtitles.
pub const SUBTITLES: &str = "subtitles";
/// Tuning the host.
pub const PERF: &str = "perf";
/// DVB adapters.
pub const DVB: &str = "dvb";
/// EPG.
pub const EPG: &str = "epg";
/// Clusters.
pub const CLUSTER: &str = "cluster";
/// Packet captures of a stream.
pub const PACKET_CAPTURE: &str = "packet-capture";
/// The transport stream file tools.
pub const TS_TOOLS: &str = "ts-tools";

/// Every page in the table (for the test).
pub const ALL: &[&str] = &[
    HOME,
    QUICK_START,
    UPDATE,
    ROLLBACK,
    SERVICE,
    OPERATIONS,
    RELOAD,
    CONFIG,
    DOCTOR,
    DOCTOR_NET,
    TLS,
    LETSENCRYPT,
    IMPORT,
    INPUTS,
    OUTPUTS,
    CLI,
    CHECK,
    CONVERT_NODES,
    DOCTOR_TLS,
    LE_DNS,
    LE_CHALLENGE,
    CERTBOT,
    OCR,
    API_AUTH,
    VIEWER_TOKENS,
    USERS,
    SUBTITLES,
    PERF,
    DVB,
    EPG,
    CLUSTER,
    TS_TOOLS,
    PACKET_CAPTURE,
];

/// The full address of a page.
#[must_use]
pub fn url(page: &str) -> String {
    if page.is_empty() {
        BASE.to_owned()
    } else {
        format!("{BASE}/{page}")
    }
}

/// The page of a config setting path (`http.listeners[0].tls.cert`, `streams[1].inputs[0]`).
#[must_use]
pub fn page_of_setting(path: &str) -> Option<&'static str> {
    let mut parts = path.split(['.', '[']);
    let head = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    match head {
        "http" => Some(TLS),
        "streams" => Some(if path.contains(".outputs") {
            OUTPUTS
        } else {
            INPUTS
        }),
        "outputs" => Some(OUTPUTS),
        "adapters" => Some(DVB),
        "epg" => Some(EPG),
        "cluster" => Some(CLUSTER),
        "settings" => match second {
            "subtitles" => Some(SUBTITLES),
            "net" => Some(PERF),
            _ => Some(OPERATIONS),
        },
        "users" | "api_tokens" | "auth" => Some(API_AUTH),
        "logging" | "monitoring" | "hooks" | "provisioning" => Some(OPERATIONS),
        _ => None,
    }
}

/// A muted "Docs: <url>" line; on a terminal the URL is a clickable hyperlink (OSC 8) with the
/// plain address as its text.
#[must_use]
pub fn line(style: Style, page: &str) -> String {
    format!("{} {}", style.dim("Docs:"), link(style, page))
}

/// The address of a page, as a terminal hyperlink when `style` is fancy.
#[must_use]
pub fn link(style: Style, page: &str) -> String {
    let url = url(page);
    if style.fancy {
        format!("\x1b]8;;{url}\x1b\\{url}\x1b]8;;\x1b\\")
    } else {
        url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_linked_page_exists() {
        let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
        for page in ALL.iter().filter(|p| !p.is_empty()) {
            let file = page.split('#').next().unwrap_or(page);
            assert!(
                docs.join(format!("{file}.md")).is_file()
                    || docs.join(file).join("README.md").is_file(),
                "docs/{file}.md is missing (linked as {page})"
            );
        }
    }

    /// GitHub-style heading anchor: lowercase, spaces to dashes, punctuation dropped.
    fn slug(heading: &str) -> String {
        heading
            .trim()
            .to_lowercase()
            .chars()
            .filter_map(|c| match c {
                ' ' | '-' => Some('-'),
                c if c.is_alphanumeric() || c == '_' => Some(c),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn every_linked_anchor_exists() {
        let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
        for page in ALL {
            let Some((file, anchor)) = page.split_once('#') else {
                continue;
            };
            let path = docs.join(format!("{file}.md"));
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert!(
                text.lines()
                    .filter_map(|l| l.strip_prefix('#'))
                    .any(|l| slug(l.trim_start_matches('#')) == anchor),
                "docs/{file}.md has no heading for #{anchor} (linked as {page})"
            );
        }
    }

    #[test]
    fn settings_map_to_pages() {
        assert_eq!(page_of_setting("streams[0].outputs[1].port"), Some(OUTPUTS));
        assert_eq!(page_of_setting("streams[0].inputs[1]"), Some(INPUTS));
        assert_eq!(page_of_setting("settings.subtitles.ocr"), Some(SUBTITLES));
        assert_eq!(page_of_setting("settings.data_dir"), Some(OPERATIONS));
        assert_eq!(page_of_setting("adapters[0]"), Some(DVB));
        assert_eq!(page_of_setting(""), None);
    }

    #[test]
    fn urls_and_links() {
        assert_eq!(url(HOME), "https://gammity.com/docs");
        assert_eq!(url(UPDATE), "https://gammity.com/docs/quick-start/update");
        assert_eq!(
            line(Style::plain(), IMPORT),
            "Docs: https://gammity.com/docs/import"
        );
        let fancy = link(Style::fancy(), IMPORT);
        assert!(fancy.starts_with("\x1b]8;;https://gammity.com/docs/import\x1b\\"));
        assert!(fancy.contains("https://gammity.com/docs/import\x1b]8;;"));
        assert_eq!(page_of_setting("http.listeners[0].tls.cert"), Some(TLS));
        assert_eq!(page_of_setting("nothing"), None);
    }
}
