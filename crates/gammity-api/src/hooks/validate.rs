//! `config.validate`: asks the validators (`hooks.endpoints[]` of type `config_validate`)
//! about a config change made through the API or the dashboard (docs/hooks.md).
//!
//! Called from the one place every API change passes (`routes/mutate.rs`): after the change
//! ran on the draft and the built-in validation passed, before the cluster's shared gate and
//! the file write. Dry runs (`.../plan`) ask with `dry_run: true`. Never called for the config
//! file at startup or on reload, nor for shared config a cluster member receives (AD-H9).
//!
//! Every enabled validator of the running config is asked concurrently; all must allow. A
//! refusal's problems become [`ConfigProblem`]s prefixed `hook <id>: `. A validator that
//! cannot be asked follows its `on_error` (`allow` by default, AD-H10). No cache, no retries.

use std::sync::Arc;

use gammity_config::model::{Config, HookEndpoint, ValidateOnError};
use gammity_config::{ConfigError, ConfigProblem, Draft, MutationError, VersionSource};
use serde_json::{Value, json};

use super::HookSet;
use super::call::{CallOpts, HookAnswer, HookCaller};

/// Most changed paths sent in one request.
pub const MAX_CHANGES: usize = 500;
/// Most problems (and warnings) taken over from one validator.
pub const MAX_PROBLEMS: usize = 50;
/// Longest problem message taken over from a validator.
pub const MAX_MESSAGE: usize = 500;
/// Longest path taken over from a validator.
const MAX_PATH: usize = 256;

/// The enabled validators of `config`, in config order.
#[must_use]
pub fn validators(set: &HookSet, config: &Arc<Config>) -> Vec<Arc<HookCaller>> {
    config
        .hooks
        .endpoints
        .iter()
        .filter(|e| matches!(e, HookEndpoint::ConfigValidate(_)) && e.enabled())
        .filter_map(|e| set.get(config, e.id()))
        .collect()
}

/// What the change is, apart from the config itself.
#[derive(Debug, Clone)]
pub struct Request {
    /// `api`, `restore`, `provision` or `import`.
    pub origin: &'static str,
    /// The user or token name, `loopback`, ...
    pub actor: Option<String>,
    /// A dry run (`.../plan`).
    pub dry_run: bool,
    /// The running short revision.
    pub revision: String,
}

impl Request {
    /// The origin of a change with cause `source`.
    #[must_use]
    pub fn origin_of(source: VersionSource) -> &'static str {
        match source {
            VersionSource::Restore => "restore",
            VersionSource::Provision => "provision",
            VersionSource::Import => "import",
            _ => "api",
        }
    }
}

/// A validator that refused, for the audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub hook: String,
    /// How many problems it gave.
    pub problems: usize,
}

/// What the validators said together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    /// Why the change is refused; empty when every validator allowed it.
    pub problems: Vec<ConfigProblem>,
    /// Warnings of the validators (and of validators that could not be asked but allow on
    /// error).
    pub warnings: Vec<ConfigProblem>,
    /// The validators that refused.
    pub refusals: Vec<Refusal>,
}

impl Verdict {
    /// Whether the change may go ahead.
    #[must_use]
    pub fn allowed(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Asks every validator in `callers` about the change from `running` to `candidate`
/// (concurrently; each call is bounded by its own `timeout_ms`, the slot wait included).
pub async fn ask(
    callers: &[Arc<HookCaller>],
    request: &Request,
    running: &Config,
    candidate: &Config,
) -> Verdict {
    if callers.is_empty() {
        return Verdict::default();
    }
    let fields = fields(request, running, candidate);
    let opts = CallOpts::validate();
    let answers =
        futures_util::future::join_all(callers.iter().map(|c| c.call(&fields, opts))).await;
    let mut verdict = Verdict::default();
    for (caller, answer) in callers.iter().zip(answers) {
        judge(&mut verdict, caller.def(), answer);
    }
    verdict
}

/// The request fields of `config.validate` (the common fields are added by the caller).
pub(crate) fn fields(request: &Request, running: &Config, candidate: &Config) -> Value {
    let before = serde_json::to_value(running).unwrap_or(Value::Null);
    let mut after = serde_json::to_value(candidate).unwrap_or(Value::Null);
    let changes: Vec<String> = crate::audit::diff::diff(&before, &after)
        .changes
        .into_iter()
        .take(MAX_CHANGES)
        .map(|c| c.path)
        .collect();
    // The candidate as the API shows it: a hook must not be a way to read secrets (AD-H14).
    gammity_config::redact::redact(&mut after);
    json!({
        "origin": request.origin,
        "actor": request.actor,
        "dry_run": request.dry_run,
        "revision": request.revision,
        "config": after,
        "changes": changes,
    })
}

/// What one validator's `answer` means, as the verdict of a change that only this validator
/// judges (the test call of `POST /hooks/test`).
pub(crate) fn verdict_of(
    def: &HookEndpoint,
    answer: Result<HookAnswer, super::HookFailure>,
) -> Verdict {
    let mut verdict = Verdict::default();
    judge(&mut verdict, def, answer);
    verdict
}

/// Adds what validator `def` answered to `verdict`.
fn judge(
    verdict: &mut Verdict,
    def: &HookEndpoint,
    answer: Result<HookAnswer, super::HookFailure>,
) {
    let id = def.id();
    let prefixed = |path: String, message: &str| ConfigProblem {
        path,
        message: format!("hook {id}: {message}"),
        line: None,
        column: None,
    };
    let failed = |verdict: &mut Verdict, why: String| {
        let deny = matches!(
            def,
            HookEndpoint::ConfigValidate(h) if h.on_error == ValidateOnError::Deny
        );
        if deny {
            verdict.problems.push(prefixed(
                String::new(),
                &format!(
                    "could not be asked ({why}); while it is unreachable no change can be saved \
                     through the dashboard or API (on_error is deny); the config file can still \
                     be edited"
                ),
            ));
            verdict.refusals.push(Refusal {
                hook: id.to_owned(),
                problems: 1,
            });
        } else {
            verdict.warnings.push(prefixed(
                String::new(),
                &format!("could not be asked ({why}); the change was allowed"),
            ));
        }
    };
    match answer {
        Ok(HookAnswer::NoOpinion) => {}
        Ok(HookAnswer::Refused { reason, .. }) => {
            verdict.problems.push(prefixed(
                String::new(),
                reason.as_deref().unwrap_or("the change was refused"),
            ));
            verdict.refusals.push(Refusal {
                hook: id.to_owned(),
                problems: 1,
            });
        }
        Ok(HookAnswer::Answer(bytes)) => match parse_answer(&bytes) {
            Err(why) => failed(verdict, why),
            Ok(parsed) => {
                verdict.warnings.extend(
                    parsed
                        .warnings
                        .into_iter()
                        .map(|(path, message)| prefixed(path, &message)),
                );
                if parsed.allow {
                    // Problems of a validator that allows are only warnings.
                    verdict.warnings.extend(
                        parsed
                            .problems
                            .into_iter()
                            .map(|(path, message)| prefixed(path, &message)),
                    );
                } else {
                    let mut problems: Vec<ConfigProblem> = parsed
                        .problems
                        .into_iter()
                        .map(|(path, message)| prefixed(path, &message))
                        .collect();
                    if problems.is_empty() {
                        problems.push(prefixed(String::new(), "the change was refused"));
                    }
                    verdict.refusals.push(Refusal {
                        hook: id.to_owned(),
                        problems: problems.len(),
                    });
                    verdict.problems.extend(problems);
                }
            }
        },
        Err(failure) => failed(verdict, super::call::clean_text(&failure.to_string())),
    }
}

/// A validator's answer: `allow` (default `true`), `problems` and `warnings`, each a list of
/// `{ "path", "message" }` objects or plain strings.
#[derive(Debug, PartialEq, Eq)]
struct Answer {
    allow: bool,
    problems: Vec<(String, String)>,
    warnings: Vec<(String, String)>,
}

fn parse_answer(bytes: &[u8]) -> Result<Answer, String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| "the answer is not valid JSON".to_owned())?;
    let allow = match value.get("allow") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("`allow` is not true or false".to_owned()),
    };
    Ok(Answer {
        allow,
        problems: items(value.get("problems")),
        warnings: items(value.get("warnings")),
    })
}

/// The (path, message) pairs of a `problems` or `warnings` list; at most [`MAX_PROBLEMS`],
/// entries without a message skipped.
fn items(list: Option<&Value>) -> Vec<(String, String)> {
    let Some(Value::Array(list)) = list else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|item| {
            let (path, message) = match item {
                Value::String(message) => (None, message.as_str()),
                Value::Object(map) => (
                    map.get("path").and_then(Value::as_str),
                    map.get("message").and_then(Value::as_str)?,
                ),
                _ => return None,
            };
            let message = clean_message(message);
            (!message.is_empty()).then(|| (path.map(config_path).unwrap_or_default(), message))
        })
        .take(MAX_PROBLEMS)
        .collect()
}

/// A validator's message: no control characters, at most [`MAX_MESSAGE`] characters.
fn clean_message(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_MESSAGE)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// `path` when it reads as a config path (`streams[3].inputs`, `hooks.endpoints[0].url`),
/// else the root (empty).
fn config_path(path: &str) -> String {
    let ok = !path.is_empty()
        && path.len() <= MAX_PATH
        && path.split('.').all(|segment| {
            let (name, rest) = segment.split_at(segment.find('[').unwrap_or(segment.len()));
            let name_ok = name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            name_ok && indices_ok(rest)
        });
    if ok { path.to_owned() } else { String::new() }
}

/// `[0][id-1]...`: zero or more bracketed indices or ids.
fn indices_ok(mut rest: &str) -> bool {
    while !rest.is_empty() {
        let Some(inner) = rest.strip_prefix('[') else {
            return false;
        };
        let Some(end) = inner.find(']') else {
            return false;
        };
        let index = &inner[..end];
        if index.is_empty()
            || !index
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return false;
        }
        rest = &inner[end + 1..];
    }
    true
}

/// The validation gate of one API change, run inside the store's mutation (on the blocking
/// pool, with the store lock held): the draft is checked by the built-in validation first, so
/// an invalid draft never reaches a validator, then the validators are asked through the
/// runtime `handle`.
pub(crate) struct Gate {
    pub(crate) callers: Vec<Arc<HookCaller>>,
    pub(crate) request: Request,
    pub(crate) handle: tokio::runtime::Handle,
    /// What the validators said (set when they were asked).
    pub(crate) verdict: Arc<std::sync::Mutex<Option<Verdict>>>,
}

impl Gate {
    /// Asks the validators about the change from `running` (whose document is `running_doc`)
    /// to `draft`. A change that leaves the document as it was asks nobody.
    ///
    /// # Errors
    ///
    /// [`MutationError::Invalid`] when the draft is invalid or a validator refused it.
    pub(crate) fn check(
        &self,
        running: &Config,
        running_doc: &Value,
        draft: &mut Draft,
    ) -> Result<(), MutationError> {
        if self.callers.is_empty()
            || gammity_config::document::same_order(draft.document(), running_doc)
        {
            return Ok(());
        }
        let issues = gammity_config::validate(draft.config());
        if gammity_config::has_errors(&issues) {
            return Err(MutationError::Invalid(ConfigProblem::from_error(
                &ConfigError::Invalid(issues),
            )));
        }
        let verdict =
            self.handle
                .block_on(ask(&self.callers, &self.request, running, draft.config()));
        let refused = (!verdict.allowed()).then(|| verdict.problems.clone());
        *self
            .verdict
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(verdict);
        match refused {
            Some(problems) => Err(MutationError::Invalid(problems)),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read() {
        assert_eq!(
            parse_answer(br#"{}"#),
            Ok(Answer {
                allow: true,
                problems: vec![],
                warnings: vec![]
            })
        );
        let a = parse_answer(
            br#"{"allow":false,"problems":[{"path":"streams[3].inputs","message":"every channel needs a backup input"},"plain",{"path":"bad path!","message":"m"},{"path":"x"},7],"warnings":["w"],"extra":1}"#,
        )
        .unwrap();
        assert!(!a.allow);
        assert_eq!(
            a.problems,
            vec![
                (
                    "streams[3].inputs".to_owned(),
                    "every channel needs a backup input".to_owned()
                ),
                (String::new(), "plain".to_owned()),
                (String::new(), "m".to_owned()),
            ]
        );
        assert_eq!(a.warnings, vec![(String::new(), "w".to_owned())]);
        assert!(parse_answer(br#"{"allow":"no"}"#).is_err());
        assert!(parse_answer(b"{").is_err());
    }

    #[test]
    fn problems_are_capped_and_cleaned() {
        let many: Vec<Value> = (0..80).map(|i| json!(format!("p{i}"))).collect();
        let a = parse_answer(
            json!({ "allow": false, "problems": many })
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(a.problems.len(), MAX_PROBLEMS);
        let long = format!("a\u{7}{}", "b".repeat(900));
        let a = parse_answer(json!({ "problems": [long] }).to_string().as_bytes()).unwrap();
        assert_eq!(a.problems[0].1.chars().count(), MAX_MESSAGE);
        assert!(a.problems[0].1.starts_with("ab"));
    }

    #[test]
    fn config_paths_are_recognised() {
        for good in [
            "streams",
            "streams[3].inputs",
            "streams[news].inputs[0].url",
            "hooks.endpoints[0].url",
            "settings.hook_scripts",
        ] {
            assert_eq!(config_path(good), good, "{good}");
        }
        for bad in [
            "",
            "streams[",
            "streams[]",
            ".a",
            "a..b",
            "3abc",
            "a b",
            "a[1]x",
            "/streams/0",
        ] {
            assert_eq!(config_path(bad), "", "{bad}");
        }
    }

    fn validator(on_error: &str) -> HookEndpoint {
        serde_json::from_value(json!({
            "type": "config_validate",
            "id": "policy",
            "url": "http://127.0.0.1:9/validate",
            "on_error": on_error,
        }))
        .unwrap()
    }

    #[test]
    fn verdicts_follow_the_answer_table() {
        let allow = validator("allow");
        let deny = validator("deny");

        let mut v = Verdict::default();
        judge(&mut v, &allow, Ok(HookAnswer::NoOpinion));
        assert!(v.allowed() && v.warnings.is_empty());

        let mut v = Verdict::default();
        judge(
            &mut v,
            &allow,
            Ok(HookAnswer::Refused {
                status: 403,
                reason: Some("frozen".into()),
            }),
        );
        assert_eq!(v.problems[0].message, "hook policy: frozen");
        assert_eq!(v.refusals[0].problems, 1);

        let mut v = Verdict::default();
        judge(
            &mut v,
            &allow,
            Ok(HookAnswer::Answer(
                br#"{"allow":false,"problems":[{"path":"streams[0].id","message":"no"}],"warnings":["careful"]}"#.to_vec(),
            )),
        );
        assert_eq!(v.problems[0].path, "streams[0].id");
        assert_eq!(v.problems[0].message, "hook policy: no");
        assert_eq!(v.warnings[0].message, "hook policy: careful");

        let mut v = Verdict::default();
        judge(
            &mut v,
            &allow,
            Ok(HookAnswer::Answer(br#"{"allow":false}"#.to_vec())),
        );
        assert_eq!(v.problems.len(), 1);

        let mut v = Verdict::default();
        judge(&mut v, &allow, Err(super::super::HookFailure::Timeout));
        assert!(v.allowed());
        assert!(v.warnings[0].message.contains("could not be asked"));

        let mut v = Verdict::default();
        judge(&mut v, &deny, Err(super::super::HookFailure::Status(503)));
        assert!(!v.allowed());
        assert!(v.problems[0].message.contains("on_error is deny"));
        assert!(v.problems[0].message.contains("config file"));

        // A bad body is a failure: on_error decides.
        let mut v = Verdict::default();
        judge(
            &mut v,
            &deny,
            Ok(HookAnswer::Answer(br#"{"allow":1}"#.to_vec())),
        );
        assert!(!v.allowed());
    }
}
