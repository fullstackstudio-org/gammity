//! Validation of the DVR archives (`streams[].dvr`, `settings.dvr`, AD-16 to AD-18).

use super::Validator;
use crate::model::{Config, DvrSyncFrom, DvrSyncMode, Input, Stream, StreamDvr};

/// Directories below the data directory that the DVR directory must stay out of: they hold
/// other state, and the archive janitor deletes whole directories.
const STATE_DIRS: [&str; 3] = ["sessions", "audit", "config-history"];

/// The path as lexical components: no `.`, no empty parts, no trailing slash.
fn components(path: &str) -> Vec<&str> {
    path.split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .collect()
}

/// The state directory (`sessions`, `audit` or `config-history`) of the data directory that
/// `dir` lies in, if any. Compared lexically: `data_dir` defaults to `data` next to the config
/// file.
fn state_dir_of(dir: &str, data_dir: Option<&str>) -> Option<&'static str> {
    let dir = components(dir);
    let data = components(data_dir.unwrap_or("data"));
    STATE_DIRS.iter().copied().find(|name| {
        let mut wanted = data.clone();
        wanted.push(name);
        dir.len() >= wanted.len() && dir[..wanted.len()] == wanted[..]
    })
}

/// `settings.dvr.dir` as written, or its default (`dvr` in the data directory).
fn dvr_dir_of(c: &Config) -> String {
    c.settings
        .dvr
        .dir
        .clone()
        .unwrap_or_else(|| format!("{}/dvr", c.settings.data_dir.as_deref().unwrap_or("data")))
}

/// Whether `dir` lies inside `parent` (lexically; an empty `parent` is never matched).
fn inside(dir: &str, parent: &str) -> bool {
    let parent = components(parent);
    let dir = components(dir);
    !parent.is_empty() && dir.len() >= parent.len() && dir[..parent.len()] == parent[..]
}

impl Validator {
    /// `streams[].dvr.programme_files`: needs a guide, a sane directory and retention.
    fn programme_files(&mut self, c: &Config, base: &str, stream: &Stream, dvr: &StreamDvr) {
        let Some(p) = &dvr.programme_files else {
            return;
        };
        let at = format!("{base}.programme_files");
        self.range(
            &format!("{at}.retention_h"),
            p.retention_h.into(),
            1,
            87_600,
        );
        if let Some(dir) = &p.dir {
            if dir.is_empty() || dir.chars().any(char::is_control) {
                self.error(
                    &format!("{at}.dir"),
                    "must be a path without control characters",
                );
            } else if let Some(name) = state_dir_of(dir, c.settings.data_dir.as_deref()) {
                self.error(
                    &format!("{at}.dir"),
                    format!("must not lie inside the {name}/ directory of the data directory"),
                );
            } else if inside(dir, &dvr_dir_of(c)) {
                self.error(
                    &format!("{at}.dir"),
                    "must not lie inside the DVR directory (settings.dvr.dir): the archive \
                     janitor owns everything there",
                );
            }
        }
        if !p.enabled {
            return;
        }
        if stream.epg.is_none() {
            self.error(
                &at,
                "needs the programme guide of the stream (streams[].epg): programmes are cut \
                 at the times of the guide",
            );
        }
        if !dvr.serves() {
            self.warn(
                &at,
                "the stream keeps no archive, so no programme files can be written",
            );
        }
    }

    /// The output id `dvr` belongs to the recorder of the stream.
    fn reserved_output_id(&mut self, stream_index: usize, stream: &Stream) {
        for (j, output) in stream.outputs.iter().enumerate() {
            if output.id() == "dvr" {
                self.error(
                    &format!("streams[{stream_index}].outputs[{j}].id"),
                    "\"dvr\" is reserved for the DVR recorder of the stream",
                );
            }
        }
    }

    pub(super) fn dvr(&mut self, c: &Config) {
        let s = &c.settings.dvr;
        if let Some(dir) = &s.dir {
            if dir.is_empty() || dir.chars().any(char::is_control) {
                self.error(
                    "settings.dvr.dir",
                    "must be a path without control characters",
                );
            } else {
                // Relative and absolute spellings of the same place cannot be told apart
                // here: the check covers the common case of both written the same way.
                let abs_dir = dir.starts_with('/');
                let abs_data = c
                    .settings
                    .data_dir
                    .as_deref()
                    .is_some_and(|d| d.starts_with('/'));
                if abs_dir == abs_data
                    && let Some(name) = state_dir_of(dir, c.settings.data_dir.as_deref())
                {
                    self.error(
                        "settings.dvr.dir",
                        format!("must not lie inside the {name}/ directory of the data directory"),
                    );
                }
            }
        }
        if let Some(n) = s.io_threads {
            self.range("settings.dvr.io_threads", n.into(), 1, 64);
        }
        if let Some(n) = s.max_size_gb {
            self.min("settings.dvr.max_size_gb", n, 1);
        }
        self.range("settings.dvr.max_exports", s.max_exports.into(), 1, 64);
        if let Some(n) = s.sync_mbps {
            self.range("settings.dvr.sync_mbps", n.into(), 1, 100_000);
        }

        for (i, stream) in c.streams.iter().enumerate() {
            let Some(dvr) = &stream.dvr else { continue };
            let base = format!("streams[{i}].dvr");
            self.reserved_output_id(i, stream);
            if let Some(n) = dvr.retention_h {
                self.min(&format!("{base}.retention_h"), n, 1);
            }
            if let Some(n) = dvr.max_size_gb {
                self.min(&format!("{base}.max_size_gb"), n, 1);
            }
            self.range(&format!("{base}.segment_s"), dvr.segment_s.into(), 1, 30);
            self.range(&format!("{base}.max_clip_h"), dvr.max_clip_h.into(), 1, 168);
            self.range(
                &format!("{base}.max_event_h"),
                dvr.max_event_h.into(),
                1,
                168,
            );
            self.range(
                &format!("{base}.epg_padding_s"),
                dvr.epg_padding_s.into(),
                0,
                3600,
            );
            if let Some(n) = dvr.epg_padding_after_s {
                self.range(&format!("{base}.epg_padding_after_s"), n.into(), 0, 3600);
            }
            self.programme_files(c, &base, stream, dvr);
            if let Some(play) = &dvr.play {
                self.play_policy(&format!("{base}.play"), play);
            }
            if let Some(e) = &dvr.encryption {
                self.hls_encryption(c, &format!("{base}.encryption"));
                if e.keyserver.is_some() {
                    self.error(
                        &format!("{base}.encryption.keyserver"),
                        "the archive keeps gammity's own keys: an external key server is for the \
                         live HLS output only",
                    );
                }
            }
            self.dvr_sync(&base, stream, dvr);
            if !dvr.enabled {
                continue;
            }
            if dvr.retention_h.is_none() && dvr.max_size_gb.is_none() && s.max_size_gb.is_none() {
                self.error(
                    &base,
                    "set retention_h or max_size_gb (or settings.dvr.max_size_gb): an archive \
                     without a limit only stops growing when the disk is full",
                );
            }
            if stream.on_demand.is_some() && !dvr.mirrors() {
                self.warn(
                    &base,
                    "the stream only runs while someone watches it, so the archive only has the \
                     periods in which it was running",
                );
            }
        }
    }
}

impl Validator {
    /// `streams[].dvr.sync` (AD-72 point 7): `proxy`, `mirror` and `repair` all need an
    /// upstream; a proxy cannot serve encrypted catch-up; a mirror keeps an archive and a
    /// repair records one, so both must be enabled.
    fn dvr_sync(&mut self, base: &str, stream: &Stream, dvr: &StreamDvr) {
        let Some(sync) = &dvr.sync else { return };
        let path = format!("{base}.sync");
        match sync.mode {
            DvrSyncMode::Proxy => {}
            DvrSyncMode::Mirror => {
                if !dvr.enabled {
                    self.error(
                        &format!("{base}.enabled"),
                        "a mirror keeps a copy of the upstream's archive on this server: set \
                         enabled to true (or use sync.mode \"proxy\" to keep no archive)",
                    );
                }
            }
            DvrSyncMode::Repair => {
                if !dvr.enabled {
                    self.error(
                        &format!("{base}.enabled"),
                        "a repair fills the holes of the archive this server records: set \
                         enabled to true (or use sync.mode \"proxy\" to keep no archive)",
                    );
                }
            }
        }
        if sync.mode == DvrSyncMode::Proxy && dvr.encryption.is_some() {
            self.error(
                &format!("{base}.encryption"),
                "encrypted catch-up needs the data on this server: it cannot be combined with \
                 sync.mode \"proxy\" (use \"mirror\" to keep a copy of the archive)",
            );
        }
        match &sync.from {
            DvrSyncFrom::Keyword(_) => {
                let pulls = stream
                    .inputs
                    .iter()
                    .any(|i| matches!(i, Input::Gammity(g) if g.enabled));
                if !pulls {
                    self.error(
                        &format!("{path}.from"),
                        "\"input\" takes catch-up from the stream's gammity inputs, and the \
                         stream has no enabled one: name upstreams (link.upstreams) instead",
                    );
                }
            }
            DvrSyncFrom::Upstreams(ids) => {
                if ids.is_empty() {
                    self.error(&format!("{path}.from"), "must name at least one upstream");
                }
                let mut seen = std::collections::HashSet::new();
                for (k, id) in ids.iter().enumerate() {
                    let at = format!("{path}.from[{k}]");
                    if !seen.insert(id.as_str()) {
                        self.error(&at, format!("\"{id}\" is named twice"));
                    } else if self.cluster_names.own.as_deref() == Some(id.as_str()) {
                        self.error(
                            &at,
                            format!("\"{id}\" is this node: an archive is not copied from itself"),
                        );
                    } else if self.cluster_names.is_node_or_group(id) {
                        // A node or group of the cluster (task 15.10); a name that is also an
                        // upstream id is reported at the upstream.
                    } else if !self.link_upstreams.iter().any(|(u, _)| u == id) {
                        let message = if self.cluster_names.own.is_some() {
                            format!(
                                "no upstream, node or group \"{id}\" in link.upstreams, \
                                 cluster.nodes or cluster.groups"
                            )
                        } else {
                            format!("no upstream \"{id}\" in link.upstreams")
                        };
                        self.error(&at, message);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::state_dir_of;

    #[test]
    fn the_state_directories_are_found_below_the_data_directory() {
        assert_eq!(state_dir_of("data/sessions", None), Some("sessions"));
        assert_eq!(state_dir_of("./data/audit/x", None), Some("audit"));
        assert_eq!(
            state_dir_of("/var/lib/g/config-history", Some("/var/lib/g")),
            Some("config-history")
        );
        assert_eq!(state_dir_of("data/dvr", None), None);
        assert_eq!(state_dir_of("/var/lib/g/dvr", Some("/var/lib/g")), None);
        assert_eq!(
            state_dir_of("/var/lib/g/sessionsx", Some("/var/lib/g")),
            None
        );
    }
}
