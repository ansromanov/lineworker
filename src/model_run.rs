//! Running a model in a working copy: the [`ModelRunner`] trait, and [`LocalClaude`], which runs
//! the `claude` binary (Claude Code headless) as a child process. Tests use a fake runner; an
//! isolating runner (a container, a separate user) is another implementation of the same trait
//! (#154).
//!
//! The credential (an API key or a subscription token) is read from the file the `[model]`
//! section names, or from the environment variable it defaults to, and reaches the child only
//! through its environment: never argv, never a log, never a comment. The child gets the same
//! allow-listed environment as the repository's commands, a fresh empty home of its own, and
//! the prompt on its standard input.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::model_access::{Auth, ModelSection};
use crate::model_share::{PROBE_PROMPT, Windows, parse_windows};
use crate::model_usage::{ModelReport, parse_report};

pub use crate::model_prompt::TOOLS;

/// One model run.
#[derive(Clone, Debug)]
pub struct ModelRun<'a> {
    /// The working copy the model works in.
    pub dir: &'a Path,
    pub prompt: &'a str,
    pub model: &'a str,
    /// The tools it may use.
    pub tools: &'a [&'a str],
    pub max_turns: u32,
    pub timeout: Duration,
}

/// Runs a model; see the module's documentation.
pub trait ModelRunner {
    /// Whether a run can start at all: its credential can be read. `Err` is a problem of the
    /// configuration, not of a pull request.
    fn ready(&self) -> Result<(), String> {
        Ok(())
    }
    /// The subscription's usage windows right now (see [`crate::model_share`]). `Err` when this
    /// runner cannot read them, which holds a run that depends on them.
    fn usage(&self, _model: &str) -> Result<Windows, String> {
        Err("this runner cannot read the subscription's usage".into())
    }
    /// The run's final result; `Err` when it gave none (it could not start, timed out, or
    /// printed no result).
    fn run(&self, run: &ModelRun<'_>) -> Result<ModelReport, String>;
    /// After a run: the first file of the working copy `dir` that holds this runner's
    /// credential (see [`crate::secret_scan::find`]), never the credential itself. `Err` when
    /// the credential cannot be read or the working copy cannot be searched: the attempt then
    /// fails, as when a file is found.
    fn scan(&self, dir: &Path) -> Result<Option<String>, String>;
}

/// The arguments of `claude` for `run`: headless, JSON output, the model, a turn limit, only
/// the given tools (no shell, no network), and none of the working copy's settings, hooks,
/// instruction files or MCP servers (`--restricted`, `--safe-mode`, `--strict-mcp-config`).
/// The prompt is not among them: it goes on standard input.
pub fn claude_args(run: &ModelRun<'_>) -> Vec<String> {
    args(run, &["json"])
}

/// [`claude_args`] with the output format (and what it needs) of `format`.
fn args(run: &ModelRun<'_>, format: &[&str]) -> Vec<String> {
    let tools = run.tools.join(",");
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        format[0],
        "--model",
        run.model,
        "--max-turns",
        &run.max_turns.to_string(),
        "--tools",
        &tools,
        "--allowedTools",
        &tools,
        "--restricted",
        "--safe-mode",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--disable-slash-commands",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.extend(format[1..].iter().map(|s| s.to_string()));
    args
}

/// A model credential and the variable it is given in.
#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    var: &'static str,
    value: String,
}

impl Credential {
    pub fn new(var: &'static str, value: impl Into<String>) -> Credential {
        Credential {
            var,
            value: value.into(),
        }
    }

    pub fn var(&self) -> &'static str {
        self.var
    }

    pub fn value(&self) -> &str {
        &self.value
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Credential({}=***)", self.var)
    }
}

/// The credential `section` names: the key or token file, else its environment variable
/// (`ANTHROPIC_API_KEY` for an API key, `CLAUDE_CODE_OAUTH_TOKEN` for a subscription).
pub fn credential(
    section: &ModelSection,
    read: &dyn Fn(&str) -> Result<String, String>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Credential, String> {
    let (var, file) = match section.auth {
        Auth::ApiKey => ("ANTHROPIC_API_KEY", &section.api_key_file),
        Auth::Subscription => ("CLAUDE_CODE_OAUTH_TOKEN", &section.token_file),
    };
    let value = match file {
        Some(path) => read(path)?,
        None => env(var)
            .ok_or_else(|| format!("[model] names no credential file and {var} is not set"))?,
    };
    let value = value.trim();
    if value.is_empty() {
        return Err(format!(
            "the model credential is empty ({})",
            file.as_deref().unwrap_or(var)
        ));
    }
    Ok(Credential::new(var, value))
}

/// The environment of the child: the repository commands' allow-list, every home in `home`,
/// and the one credential.
pub fn child_env(
    home: &Path,
    rustup_home: Option<PathBuf>,
    credential: &Credential,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = crate::workspace::allowed_env()
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    env.extend(
        crate::workspace::command_env(home, rustup_home)
            .into_iter()
            .map(|(k, v)| (k, v.to_string_lossy().into_owned())),
    );
    env.push((credential.var.to_string(), credential.value.clone()));
    env
}

/// Runs the `claude` binary with the credential of `section`.
pub struct LocalClaude {
    pub section: ModelSection,
    /// The binary: `claude`, found on `PATH`.
    pub program: String,
}

/// A fresh, empty directory for the child's home, removed when dropped.
struct Home(PathBuf);

impl Home {
    fn new() -> Result<Home, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "lineworker-model-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).map_err(|e| format!("cannot create the model's home: {e}"))?;
        Ok(Home(dir))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl LocalClaude {
    /// Runs `claude` with `format` and the credential; its redacted output, and how it ended
    /// (for an error message).
    fn exec(&self, run: &ModelRun<'_>, format: &[&str]) -> Result<(String, String), String> {
        let cred = self.credential()?;
        let home = Home::new()?;
        let mut cmd = Command::new(&self.program);
        cmd.args(args(run, format)).env_clear();
        let rustup = std::env::var_os("RUSTUP_HOME").map(PathBuf::from);
        cmd.envs(child_env(&home.0, rustup, &cred));
        // The probe has no working copy: it runs in the empty home.
        let dir = if run.dir == Path::new(".") {
            &home.0
        } else {
            run.dir
        };
        let raw =
            crate::process::spawn_raw(cmd, dir, run.timeout, Some(run.prompt.as_bytes().to_vec()))?;
        let redact = |b: &[u8]| String::from_utf8_lossy(b).replace(cred.value(), "***");
        if raw.timed_out {
            return Err(format!("timed out after {} s", run.timeout.as_secs()));
        }
        let stderr = redact(&raw.stderr);
        let last = stderr.trim().lines().last().unwrap_or_default().to_string();
        let context = match raw.code {
            Some(code) => format!("exit status {code}: {last}"),
            None => format!("killed: {last}"),
        };
        Ok((redact(&raw.stdout), context))
    }

    fn credential(&self) -> Result<Credential, String> {
        let read = |p: &str| {
            std::fs::read_to_string(p)
                .map_err(|e| format!("cannot read the model credential {p}: {e}"))
        };
        credential(&self.section, &read, &|k| std::env::var(k).ok())
    }
}

impl ModelRunner for LocalClaude {
    fn ready(&self) -> Result<(), String> {
        self.credential().map(drop)
    }

    fn usage(&self, model: &str) -> Result<Windows, String> {
        let run = ModelRun {
            dir: Path::new("."),
            prompt: PROBE_PROMPT,
            model,
            tools: &["Read"],
            max_turns: 1,
            timeout: Duration::from_secs(120),
        };
        // stream-json is the format that carries the rate-limit event; it needs --verbose.
        let (out, context) = self.exec(&run, &["stream-json", "--verbose"])?;
        parse_windows(&out).map_err(|e| format!("{e} ({context})"))
    }

    fn run(&self, run: &ModelRun<'_>) -> Result<ModelReport, String> {
        let (out, context) = self.exec(run, &["json"])?;
        parse_report(&out).map_err(|e| format!("{e} ({context})"))
    }

    fn scan(&self, dir: &Path) -> Result<Option<String>, String> {
        crate::secret_scan::find(dir, self.credential()?.value())
    }
}

#[cfg(test)]
#[path = "model_run_test.rs"]
mod tests;
