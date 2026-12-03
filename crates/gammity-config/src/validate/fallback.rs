//! `stream` inputs and fallbacks (`settings.failover.fallback`, `streams[].backup.fallback`):
//! references to other streams and the loops they could make.

use std::collections::{BTreeMap, HashMap};

use super::Validator;
use crate::fallback::{self as fb, Origin};
use crate::model::{Config, Fallback, Input};

/// One edge of the graph of streams reading streams: `from` reads `to`, written at `path`.
struct Edge {
    to: String,
    path: String,
    /// Through a transcoder (a `transcode` input reads the transcoder's source stream): never
    /// the place a loop is reported when another edge of it can carry the error (on a stream
    /// transcoded inline this input is internal and has no place in the file).
    via_transcoder: bool,
}

impl Validator {
    /// The `stream` inputs, the fallbacks and the loops between streams.
    pub(super) fn stream_references(&mut self, c: &Config) {
        if let Some(f) = &c.settings.failover.fallback {
            self.fallback(c, "settings.failover.fallback", f, None);
        }
        let mut edges: BTreeMap<String, Vec<Edge>> = BTreeMap::new();
        for (i, s) in c.streams.iter().enumerate() {
            let base = format!("streams[{i}]");
            for (j, input) in s.inputs.iter().enumerate() {
                // A rendition stream reads the source stream of its transcoder: A reading the
                // transcoded B whose source reads A is a loop too.
                if let Input::Transcode(ti) = input {
                    if let Some(t) = c
                        .transcoders
                        .iter()
                        .find(|t| t.id == ti.transcoder && t.enabled)
                        && ti.enabled
                        && s.enabled
                        && t.source != s.id
                    {
                        edges.entry(s.id.clone()).or_default().push(Edge {
                            to: t.source.clone(),
                            path: format!("{base}.inputs[{j}].transcoder"),
                            via_transcoder: true,
                        });
                    }
                    continue;
                }
                let Input::Stream(si) = input else {
                    continue;
                };
                let path = format!("{base}.inputs[{j}].stream");
                if self.stream_target(c, &path, &si.stream, &s.id) && si.enabled && s.enabled {
                    edges.entry(s.id.clone()).or_default().push(Edge {
                        to: si.stream.clone(),
                        path,
                        via_transcoder: false,
                    });
                }
            }
            if let Some(f) = &s.backup.fallback {
                let path = format!("{base}.backup.fallback");
                self.fallback(c, &path, f, Some(&s.id));
                if let Some(own) = fb::own_fallback(s)
                    && !matches!(f, Fallback::None)
                {
                    self.warn(
                        &path,
                        format!(
                            "is not used: the stream's last input {:?} is its fallback",
                            own.id()
                        ),
                    );
                }
            }
            // The fallback in force (also the global one, whose loops are skipped) is an edge.
            if s.enabled {
                let r = fb::resolve(c, s);
                if let (Some(Fallback::Stream(t)), Origin::Stream) = (&r.fallback, r.origin) {
                    edges.entry(s.id.clone()).or_default().push(Edge {
                        to: t.clone(),
                        path: format!("{base}.backup.fallback.stream"),
                        via_transcoder: false,
                    });
                }
            }
        }
        self.stream_loops(&edges);
    }

    /// One fallback at `path`; `stream` is the stream it belongs to (none for the global one).
    fn fallback(&mut self, c: &Config, path: &str, f: &Fallback, stream: Option<&str>) {
        match f {
            Fallback::None => {}
            Fallback::Stream(t) => {
                let path = format!("{path}.stream");
                if let Some(own) = stream {
                    self.stream_target(c, &path, t, own);
                } else if !c.streams.iter().any(|s| &s.id == t) || self.internal_ids.contains(t) {
                    self.error(&path, self.unknown_stream(t));
                } else if c.stream(t).is_some_and(|s| !s.enabled) {
                    self.warn(
                        &path,
                        format!("stream {t:?} is disabled: the fallback never delivers"),
                    );
                }
            }
            Fallback::File(file) if !file.looped => {
                self.error(
                    &format!("{path}.file.loop"),
                    "a fallback clip must loop: it has to keep going until an input is back",
                );
            }
            _ => {}
        }
        let kind = f.kind();
        if let (Fallback::Image(_) | Fallback::File(_) | Fallback::Gammity(_), Some(input)) =
            (f, fb::input_for(f, fb::INPUT_ID, 1))
        {
            self.input(&format!("{path}.{kind}"), &input);
        }
        let local = match f {
            Fallback::Image(i) => i.path.as_deref(),
            Fallback::File(file) => Some(file.path.as_str()),
            _ => None,
        };
        if let Some(p) = local.filter(|p| !p.is_empty() && !std::path::Path::new(p).is_absolute()) {
            let field = if kind == "image" {
                "image.path"
            } else {
                "file.path"
            };
            self.warn(
                &format!("{path}.{field}"),
                format!("{p:?} is relative: use an absolute path (a stream transcoded inline renders it by absolute path only)"),
            );
        }
    }

    /// A reference at `path` from stream `own` to stream `target` (a `stream` input or a
    /// per-stream fallback). Returns whether it names another stream that exists.
    fn stream_target(&mut self, c: &Config, path: &str, target: &str, own: &str) -> bool {
        // The parts of a stream transcoded inline belong to it: `npo1~source` reading `npo1`
        // is its own stream (AD-75).
        let owner = crate::inline::owner_id(own);
        if target == own || target == owner {
            self.error(path, "a stream cannot take itself as input or fallback");
            return false;
        }
        if self.internal_ids.contains(target) || !c.streams.iter().any(|s| s.id == target) {
            self.error(path, self.unknown_stream(target));
            return false;
        }
        if c.stream(target).is_some_and(|s| !s.enabled) {
            self.warn(
                path,
                format!("stream {target:?} is disabled: this input never delivers"),
            );
        }
        true
    }

    /// Loops of streams reading streams: one error per loop, at the reference that closes it.
    fn stream_loops(&mut self, edges: &BTreeMap<String, Vec<Edge>>) {
        // Iterative depth-first search with colours: 1 = on the current path, 2 = done.
        let mut colour: HashMap<&str, u8> = HashMap::new();
        let mut reported: Vec<String> = Vec::new();
        for start in edges.keys() {
            if colour.contains_key(start.as_str()) {
                continue;
            }
            // (stream, index of the next edge to follow)
            let mut stack: Vec<(&str, usize)> = vec![(start.as_str(), 0)];
            colour.insert(start.as_str(), 1);
            while let Some((node, next)) = stack.last().copied() {
                let out = edges.get(node).map_or(&[][..], Vec::as_slice);
                let Some(edge) = out.get(next) else {
                    colour.insert(node, 2);
                    stack.pop();
                    continue;
                };
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                match colour.get(edge.to.as_str()) {
                    None => {
                        colour.insert(edge.to.as_str(), 1);
                        stack.push((edge.to.as_str(), 0));
                    }
                    Some(1) => {
                        let from = stack.iter().position(|(n, _)| *n == edge.to).unwrap_or(0);
                        let mut cycle: Vec<&str> = stack[from..].iter().map(|(n, _)| *n).collect();
                        cycle.push(edge.to.as_str());
                        // The edges of the loop, in order: the one each stream on the path
                        // followed (its counter is already past it), the closing one last.
                        let along = stack[from..].iter().map(|(n, next)| {
                            let out = edges.get(*n).map_or(&[][..], Vec::as_slice);
                            &out[next.saturating_sub(1)]
                        });
                        // Reported at the closing reference, or the last one written in the
                        // file when that is the input a transcoder feeds.
                        let at = if edge.via_transcoder {
                            along.rev().find(|e| !e.via_transcoder).unwrap_or(edge)
                        } else {
                            edge
                        };
                        // A stream transcoded inline is one stream, whatever its parts.
                        let mut shown: Vec<&str> = Vec::with_capacity(cycle.len());
                        for id in cycle.iter().map(|id| crate::inline::owner_id(id)) {
                            if shown.last() != Some(&id) {
                                shown.push(id);
                            }
                        }
                        let cycle = shown;
                        let edge = at;
                        if !reported.contains(&edge.path) {
                            reported.push(edge.path.clone());
                            self.error(
                                &edge.path,
                                format!(
                                    "streams read each other in a loop: {}",
                                    cycle.join(" -> ")
                                ),
                            );
                        }
                    }
                    Some(_) => {}
                }
            }
        }
    }
}
