//! The stages of a repair in a Kubernetes Job: `lineworker repair-job <stage>`, one container
//! each, in the order of [`crate::repair_job::manifest`]. See "An isolated runner" in
//! docs/design.md.
//!
//! - `fetch` clones the branch and the base into the shared working copy and prepares the merge.
//!   It reads the attempt's read token from its mounted file, if there is one, and gives it to
//!   git only through git's environment ([`Remote::auth_env`]), never argv or a URL.
//! - `model` runs the model on the prepared conflict or the failed checks' logs, with the
//!   credential of its mounted file, through [`ModelRunner`] (Claude Code `--restricted`: no
//!   shell, file tools confined to the working copy), and judges the answer as a repair in
//!   lineworker's process does. A model that left its credential in any file of the working copy
//!   returns nothing ([`crate::secret_scan`]).
//! - `commands` runs the pull request's code: the regeneration and the fast check. It reads one
//!   file, whether it should run at all, and no credential or state; its task holds only the
//!   commands and their limit ([`crate::repair_job::stage_task`]).
//! - `finish` commits what the commands left and prints the one result line ([`result_line`]),
//!   with a `git bundle` of the commit. It pushes nothing and decides nothing lineworker does
//!   not decide again: lineworker checks the bundle in its own working copy before it pushes.
//!
//! A stage passes what the next one needs through files: the state (`/state`, which the
//! commands never mount), the commands' results (`/out`) and a marker in the working copy's
//! `.git` that says the commands may run, written by the last stage before them. An attempt that
//! ends early (a conflict outside the regenerable files, a model that could not resolve it) is
//! carried to `finish` in the state. A stage fails (exits non-zero) only when it cannot read its
//! task or write its files.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use crate::model::Time;
use crate::model_prompt::{PromptInput, TOOLS, prompt};
use crate::model_repair::{ModelOutcome, judge_scanned};
use crate::model_repair_decide::Case;
use crate::model_run::{ModelRun, ModelRunner};
use crate::model_usage::ModelReport;
use crate::repair::{last_lines, ran_ok, scrub};
use crate::repair_job::{JobTask, TASK_VERSION};
use crate::workspace::{Ran, Remote, Seal, Workspace};

/// Where the stages keep their files (the volumes of the Job's manifest).
pub const WORK_DIR: &str = "/work";
pub const HOME_DIR: &str = "/scratch/home";
pub const STATE_FILE: &str = "/state/state.json";
pub const OUT_FILE: &str = "/out/commands.json";
/// Written by the last stage before the commands when they may run.
pub const READY_FILE: &str = "/work/.git/lineworker-ready";
/// The `token` keys of the Secrets the manifest mounts (in
/// [`crate::repair_job::FETCH_CREDENTIAL_DIR`] and [`crate::repair_job::MODEL_CREDENTIAL_DIR`]).
pub const FETCH_TOKEN: &str = "/var/run/lineworker/fetch/token";
pub const MODEL_TOKEN: &str = "/var/run/lineworker/model/token";

/// How the result line starts.
pub const RESULT_PREFIX: &str = "LINEWORKER-RESULT ";
/// The largest bundle a result carries (before base64).
pub const MAX_BUNDLE_BYTES: usize = 4 * 1024 * 1024;
/// The largest log lineworker reads a result from: the bundle in base64 and the rest.
pub const MAX_RESULT_BYTES: usize = MAX_BUNDLE_BYTES / 3 * 4 + 256 * 1024;
/// How much of the model's last answer a result keeps (its end, where the verdict is).
const ANSWER_BYTES: usize = 4000;
/// How long a reason in a result may be.
const WHY_CHARS: usize = 500;
/// How many files a list in a result shows, and how much of each path.
const SHOWN_FILES: usize = 50;
const PATH_CHARS: usize = 200;
/// How much of the fast check's output and of a model's name a result keeps.
const CHECK_BYTES: usize = 8000;
const NAME_CHARS: usize = 100;

/// A stage of the Job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Fetch,
    Model,
    Commands,
    Finish,
}

impl Stage {
    pub fn parse(name: &str) -> Option<Stage> {
        match name {
            "fetch" => Some(Stage::Fetch),
            "model" => Some(Stage::Model),
            "commands" => Some(Stage::Commands),
            "finish" => Some(Stage::Finish),
            _ => None,
        }
    }
}

/// The task of the Job from its variable (`LINEWORKER_TASK`); one of another version is refused.
pub fn read_task(text: Option<String>) -> Result<JobTask, String> {
    let text = text.ok_or("LINEWORKER_TASK is not set")?;
    let task: JobTask =
        serde_json::from_str(&text).map_err(|e| format!("LINEWORKER_TASK is not a task: {e}"))?;
    if task.version != TASK_VERSION {
        return Err(format!(
            "the task is of version {}, this lineworker reads version {TASK_VERSION}",
            task.version
        ));
    }
    Ok(task)
}

/// The files a stage reads and writes besides the working copy.
pub trait Files {
    /// The file's text; `None` when there is no such file.
    fn read(&self, path: &str) -> Result<Option<String>, String>;
    fn write(&self, path: &str, text: &str) -> Result<(), String>;
}

/// The files of the container.
pub struct Disk;

impl Files for Disk {
    fn read(&self, path: &str) -> Result<Option<String>, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot read {path}: {e}")),
        }
    }
    fn write(&self, path: &str, text: &str) -> Result<(), String> {
        std::fs::write(path, text).map_err(|e| format!("cannot write {path}: {e}"))
    }
}

/// How an attempt in a Job ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum JobOutcome {
    /// A commit is ready (in the result's bundle); lineworker checks it and pushes it.
    Ready { commit: String },
    /// A conflict is outside the regenerable files.
    Unfit { files: Vec<String> },
    /// A review is made: it is in the report's answer (nothing is committed).
    Answered,
    /// The model said it could not repair it.
    Unresolved { why: String },
    /// The model's usage limit.
    UsageLimit { until: Time, read: bool },
    /// The model's credential cannot be read or was refused.
    Unauthenticated { why: String },
    /// `stage` failed with `why`.
    Failed { stage: String, why: String },
}

fn failed(stage: &str, why: impl Into<String>) -> JobOutcome {
    JobOutcome::Failed {
        stage: stage.into(),
        why: why.into(),
    }
}

impl From<ModelOutcome> for JobOutcome {
    fn from(o: ModelOutcome) -> JobOutcome {
        match o {
            ModelOutcome::Pushed { commit } => JobOutcome::Ready { commit },
            ModelOutcome::Answered => JobOutcome::Answered,
            ModelOutcome::Unresolved { why } => JobOutcome::Unresolved { why },
            ModelOutcome::UsageLimit { until, read } => JobOutcome::UsageLimit { until, read },
            ModelOutcome::Unauthenticated { why } => JobOutcome::Unauthenticated { why },
            ModelOutcome::Failed { stage, why } => failed(stage, why),
        }
    }
}

/// What `fetch` and `model` leave for the later stages.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StageState {
    /// Set when the attempt ended before the commands.
    pub outcome: Option<JobOutcome>,
    pub conflicts: Vec<String>,
    /// `git diff` of the conflicted merge, for the model.
    pub diff: String,
    pub seal: Option<Seal>,
    pub report: Option<ModelReport>,
}

/// What `commands` leaves for `finish`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CommandsResult {
    pub ran: bool,
    pub regenerate: Option<Ran>,
    pub check: Option<Ran>,
}

/// What `finish` prints.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobResult {
    pub version: u32,
    pub outcome: JobOutcome,
    /// The conflicting files and the files the change touched.
    pub files: Vec<String>,
    /// The fast check's result, when it ran: passed, and the end of its output.
    pub check: Option<(bool, String)>,
    pub report: Option<ModelReport>,
    /// The commit as a `git bundle`, in base64, with [`JobOutcome::Ready`].
    pub bundle: Option<String>,
}

/// Whether the commands may run after `state`: the attempt goes on, and for a repair with a
/// model the model has run (it writes the marker itself).
pub fn ready(state: &StageState, task: &JobTask) -> bool {
    state.outcome.is_none() && (task.model.is_none() || state.report.is_some())
}

/// `fetch`: the branch at its head, the base merged in (for a conflict), prepared like a repair
/// in lineworker's process; `token` is the read token, if any.
pub fn fetch(ws: &mut dyn Workspace, token: Option<String>, task: &JobTask) -> StageState {
    let mut state = StageState::default();
    let remote = Remote::new(task.url.clone(), token.map(|t| t.trim().to_string()));
    if let Err(e) = ws.checkout(&remote, &task.branch, &task.head, &task.base) {
        state.outcome = Some(failed("checkout", e));
        return state;
    }
    if task.case == Case::Conflict {
        let conflicts = match ws.merge(&task.base) {
            Ok(c) if c.is_empty() => {
                state.outcome = Some(failed(
                    "merge",
                    format!(
                        "{} merges into the branch without a conflict here",
                        task.base
                    ),
                ));
                return state;
            }
            Ok(c) => c,
            Err(e) => {
                state.outcome = Some(failed("merge", e));
                return state;
            }
        };
        state.conflicts = conflicts.clone();
        let prepared = if task.model.is_some() {
            // The model resolves the files as they are, markers and all.
            ws.conflict_diff().and_then(|diff| {
                state.diff = diff;
                ws.stage(&conflicts)
            })
        } else {
            let outside: Vec<String> = conflicts
                .iter()
                .filter(|f| {
                    !task
                        .regenerable
                        .iter()
                        .any(|p| crate::mainline::glob(p.trim(), f))
                })
                .cloned()
                .collect();
            if !outside.is_empty() {
                state.outcome = Some(JobOutcome::Unfit { files: outside });
                return state;
            }
            ws.take_theirs(&conflicts)
        };
        if let Err(e) = prepared {
            state.outcome = Some(failed("merge", e));
            return state;
        }
    }
    match ws.seal() {
        Ok(seal) => state.seal = Some(seal),
        Err(e) => state.outcome = Some(failed("checkout", e)),
    }
    state
}

/// Finds the file of a working copy that holds the model's credential (see
/// [`crate::secret_scan::find`]).
pub type Scan<'a> = &'a dyn Fn(&std::path::Path) -> Result<Option<String>, String>;

/// `model`: the model on what `fetch` prepared, judged as in lineworker's process. Then the
/// working copy is searched with `scan`: a model that wrote its credential into a file returns
/// nothing, whatever it answered.
pub fn model(
    ws: &dyn Workspace,
    runner: &dyn ModelRunner,
    task: &JobTask,
    mut state: StageState,
    now: Time,
    scan: Scan<'_>,
) -> StageState {
    let Some(m) = &task.model else {
        return state;
    };
    if state.outcome.is_some() {
        return state;
    }
    if let Err(e) = runner.ready() {
        state.outcome = Some(JobOutcome::Unauthenticated { why: e });
        return state;
    }
    let Some(dir) = ws.path() else {
        state.outcome = Some(failed("model", "the workspace has no directory"));
        return state;
    };
    let text = if task.review {
        task.prompt.clone()
    } else {
        prompt(&PromptInput {
            base: &task.base,
            branch: &task.branch,
            case: task.case,
            conflicts: &state.conflicts,
            logs: &task.logs,
            threads: &[],
            diff: &state.diff,
            max_diff_bytes: m.max_diff_bytes,
            fast_check: &task.fast_check,
            deny: &m.deny_paths,
        })
    };
    let report = match runner.run(&ModelRun {
        dir: &dir,
        prompt: &text,
        model: &m.model,
        tools: if task.review {
            crate::review::TOOLS
        } else {
            TOOLS
        },
        max_turns: m.max_turns,
        timeout: Duration::from_secs(m.timeout_secs),
    }) {
        Ok(r) => r,
        Err(e) => {
            state.outcome = Some(failed("model", e));
            return state;
        }
    };
    state.outcome = judge_scanned(scan(&dir), &m.model, &report, now).map(JobOutcome::from);
    if task.review && state.outcome.is_none() {
        state.outcome = Some(JobOutcome::Answered);
    }
    state.report = Some(report);
    state
}

/// `commands`: the regeneration (without a model, when there is one) and the fast check, when
/// `ready`.
pub fn commands(ws: &mut dyn Workspace, task: &JobTask, ready: bool) -> CommandsResult {
    let mut out = CommandsResult::default();
    if !ready {
        return out;
    }
    out.ran = true;
    let timeout = Duration::from_secs(task.timeout_secs);
    let run = |ws: &mut dyn Workspace, argv: &[String]| {
        ws.run(argv, timeout).unwrap_or_else(|e| Ran {
            output: e,
            ..Ran::default()
        })
    };
    if task.model.is_none() && !task.regenerate.is_empty() {
        let regenerate = run(ws, &task.regenerate);
        let ok = regenerate.ok;
        out.regenerate = Some(regenerate);
        if !ok {
            return out;
        }
    }
    out.check = Some(run(ws, &task.fast_check));
    out
}

/// `finish`: commit what the commands left on top of the sealed state and return it.
pub fn finish(
    ws: &mut dyn Workspace,
    task: &JobTask,
    state: &StageState,
    out: &CommandsResult,
) -> JobResult {
    let mut r = JobResult {
        version: TASK_VERSION,
        outcome: failed("finish", "not started"),
        files: state.conflicts.clone(),
        check: None,
        report: state.report.clone(),
        bundle: None,
    };
    if let Some(o) = &state.outcome {
        r.outcome = o.clone();
        return r;
    }
    if task.review {
        r.outcome = failed("model", "the model gave no answer");
        return r;
    }
    let Some(seal) = state.seal.as_ref().filter(|_| out.ran) else {
        r.outcome = failed("commands", "the commands did not run");
        return r;
    };
    if let Some(regenerate) = &out.regenerate
        && let Err(why) = ran_ok(regenerate)
    {
        r.outcome = failed("regenerate", why);
        return r;
    }
    let Some(check) = &out.check else {
        r.outcome = failed("fast check", "the fast check did not run");
        return r;
    };
    if let Err(why) = ran_ok(check) {
        r.check = Some((false, scrub(&last_lines(&check.output, 50))));
        r.outcome = failed("fast check", why);
        return r;
    }
    r.check = Some((true, String::new()));
    let changed = match ws.changes(seal) {
        Ok(c) => c,
        Err(e) => {
            r.outcome = failed("fast check", e);
            return r;
        }
    };
    r.files.extend(changed.iter().cloned());
    r.files.sort();
    r.files.dedup();
    let commit = ws
        .stage(&changed)
        .and_then(|()| ws.commit("lineworker: a repair in a Job (lineworker commits it again)"));
    let commit = match commit {
        Ok(c) => c,
        Err(e) => {
            r.outcome = failed("commit", e);
            return r;
        }
    };
    let mut exclude = vec![task.head.clone()];
    if task.case == Case::Conflict {
        exclude.push(format!("refs/remotes/origin/{}", task.base));
    }
    match ws.bundle(&exclude) {
        Ok(b) if b.len() > MAX_BUNDLE_BYTES => {
            r.outcome = failed(
                "finish",
                format!("the change is too large to return ({} bytes)", b.len()),
            );
        }
        Ok(b) => {
            r.bundle = Some(STANDARD.encode(b));
            r.outcome = JobOutcome::Ready { commit };
        }
        Err(e) => r.outcome = failed("finish", e),
    }
    r
}

/// `text` as a result may show it: its last line, scrubbed, at most [`WHY_CHARS`].
fn bounded(text: &str) -> String {
    scrub(&last_lines(text, 1))
        .chars()
        .take(WHY_CHARS)
        .collect()
}

/// The end of `text`, at most `bytes` long.
fn tail(text: &str, bytes: usize) -> &str {
    let mut start = text.len().saturating_sub(bytes);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// `files` as a result shows them: the first [`SHOWN_FILES`], each at most [`PATH_CHARS`] (a
/// longer one ends in `…`), then `…and N more` for the rest.
fn shown(files: &[String]) -> Vec<String> {
    let mut out: Vec<String> = files
        .iter()
        .take(SHOWN_FILES)
        .map(|f| {
            let mut p: String = f.chars().take(PATH_CHARS).collect();
            if p.len() < f.len() {
                p.push('…');
            }
            p
        })
        .collect();
    if files.len() > SHOWN_FILES {
        out.push(format!("…and {} more", files.len() - SHOWN_FILES));
    }
    out
}

/// The one line `finish` prints: [`RESULT_PREFIX`] and the result as JSON, with every text that
/// may echo the pull request or a tool bounded and scrubbed of what may be a secret. Beside the
/// bundle, it stays within [`MAX_RESULT_BYTES`] whatever the texts hold.
pub fn result_line(r: &JobResult) -> String {
    let mut r = r.clone();
    r.files = shown(&r.files);
    r.outcome = match r.outcome {
        JobOutcome::Unfit { files } => JobOutcome::Unfit {
            files: shown(&files),
        },
        JobOutcome::Unresolved { why } => JobOutcome::Unresolved { why: bounded(&why) },
        JobOutcome::Unauthenticated { why } => JobOutcome::Unauthenticated { why: bounded(&why) },
        JobOutcome::Failed { stage, why } => JobOutcome::Failed {
            stage,
            why: bounded(&why),
        },
        other => other,
    };
    if let Some((_, output)) = &mut r.check {
        *output = scrub(tail(output, CHECK_BYTES));
    }
    if let Some(report) = &mut r.report {
        report.model = report.model.chars().take(NAME_CHARS).collect();
        report.subtype = report.subtype.chars().take(NAME_CHARS).collect();
        // The verdict is the answer's last line; what may be a secret is dropped before it.
        let lines: Vec<&str> = tail(report.result.trim_end(), ANSWER_BYTES)
            .lines()
            .collect();
        let (last, rest) = lines.split_last().map_or(("", &[][..]), |(l, r)| (*l, r));
        let mut kept: Vec<String> = rest
            .iter()
            .map(|l| scrub(l))
            .filter(|l| !l.is_empty())
            .collect();
        kept.push(scrub(last));
        report.result = kept.join("\n");
    }
    let json = serde_json::to_string(&r).unwrap_or_else(|e| {
        format!(
            "{{\"version\":{TASK_VERSION},\"outcome\":{{\"kind\":\"failed\",\"stage\":\"finish\",\"why\":{:?}}},\"files\":[],\"check\":null,\"report\":null,\"bundle\":null}}",
            e.to_string()
        )
    });
    format!("{RESULT_PREFIX}{json}")
}

/// The result in the log of `finish` (its last result line); a log larger than `max`, no result
/// line or one of another version is refused.
pub fn parse_result(log: &str, max: usize) -> Result<JobResult, String> {
    if log.len() > max {
        return Err(format!(
            "the log of the Job is larger than {max} bytes ({})",
            log.len()
        ));
    }
    let line = log
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix(RESULT_PREFIX))
        .ok_or("the Job printed no result")?;
    let r: JobResult =
        serde_json::from_str(line).map_err(|e| format!("the Job's result cannot be read: {e}"))?;
    if r.version != TASK_VERSION {
        return Err(format!("the Job's result is of version {}", r.version));
    }
    Ok(r)
}

fn json<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}

fn parse<T: for<'a> Deserialize<'a>>(text: Option<String>, what: &str) -> Result<T, String> {
    let text = text.ok_or_else(|| format!("the {what} is missing"))?;
    serde_json::from_str(&text).map_err(|e| format!("the {what} cannot be read: {e}"))
}

/// `fetch` with its files: the read token from its file, the state and the marker written.
pub fn run_fetch(ws: &mut dyn Workspace, files: &dyn Files, task: &JobTask) -> Result<(), String> {
    let token = files.read(FETCH_TOKEN)?;
    let state = fetch(ws, token, task);
    files.write(STATE_FILE, &json(&state)?)?;
    if ready(&state, task) {
        files.write(READY_FILE, "")?;
    }
    Ok(())
}

/// `commands` with its files: it reads only the marker, and writes its results.
pub fn run_commands(
    ws: &mut dyn Workspace,
    files: &dyn Files,
    task: &JobTask,
) -> Result<(), String> {
    let ready = files.read(READY_FILE)?.is_some();
    let out = commands(ws, task, ready);
    files.write(OUT_FILE, &json(&out)?)
}

/// Runs `stage` in the Job's container (see the module's documentation).
pub fn main(stage: &str) -> Result<(), String> {
    let stage = Stage::parse(stage).ok_or_else(|| format!("no stage {stage:?}"))?;
    let task = read_task(std::env::var("LINEWORKER_TASK").ok())?;
    let files = Disk;
    let open = || crate::workspace::LocalGit::at(WORK_DIR.as_ref(), HOME_DIR.as_ref());
    match stage {
        Stage::Fetch => run_fetch(&mut open()?, &files, &task),
        Stage::Model => {
            let state: StageState = parse(files.read(STATE_FILE)?, "state")?;
            let Some(m) = &task.model else {
                return Ok(());
            };
            let mut section = crate::model_access::ModelSection::default();
            if m.credential_var == "CLAUDE_CODE_OAUTH_TOKEN" {
                section.auth = crate::model_access::Auth::Subscription;
                section.token_file = Some(MODEL_TOKEN.into());
            } else {
                section.api_key_file = Some(MODEL_TOKEN.into());
            }
            let runner = crate::model_run::LocalClaude {
                section,
                program: "claude".into(),
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as Time);
            let secret = files.read(MODEL_TOKEN)?.unwrap_or_default();
            let scan = |dir: &std::path::Path| crate::secret_scan::find(dir, &secret);
            let state = model(&open()?, &runner, &task, state, now, &scan);
            files.write(STATE_FILE, &json(&state)?)?;
            if ready(&state, &task) {
                files.write(READY_FILE, "")?;
            }
            Ok(())
        }
        Stage::Commands => run_commands(&mut open()?, &files, &task),
        Stage::Finish => {
            let state: StageState = parse(files.read(STATE_FILE)?, "state")?;
            let out: CommandsResult = files
                .read(OUT_FILE)?
                .map_or(Ok(CommandsResult::default()), |t| {
                    parse(Some(t), "commands' result")
                })?;
            let r = finish(&mut open()?, &task, &state, &out);
            println!("{}", result_line(&r));
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "repair_stage_test.rs"]
mod tests;
