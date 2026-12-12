//! A clean working copy of a pull request's branch, for a repair: everything lineworker does
//! with git and with processes goes through [`Workspace`], so the repair is tested with a fake
//! and only [`LocalGit`] touches the `git` binary.
//!
//! Credentials: the forge token reaches `git` only through the environment of the commands that
//! talk to the remote (an `http.<url>.extraHeader` set with `GIT_CONFIG_COUNT`), never through
//! argv or the URL, and output is redacted. The repository's own commands (regeneration, the
//! fast check) run the pull request's code, so they get an allow-listed environment without
//! the forge's or a model's tokens. The user's and the system's git configuration are ignored.
//!
//! lineworker never force-pushes: [`Workspace::push`] is a plain push of the branch, which the
//! remote refuses when the branch moved meanwhile.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// How much of a command's output is kept.
const TAIL: usize = 4000;
/// How long one git command may take.
const GIT_TIMEOUT: Duration = Duration::from_secs(300);
/// The author and committer of a repair commit.
const NAME: &str = "lineworker";
const EMAIL: &str = "lineworker@noreply.invalid";

/// Variables a repository's command gets from lineworker's environment; nothing else, so that
/// no token reaches the pull request's code.
const ALLOWED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "TERM",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "GOPATH",
    "GOCACHE",
    "GOMODCACHE",
    "GOFLAGS",
    "NPM_CONFIG_CACHE",
    "XDG_CACHE_HOME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
];

/// Where a repository's git remote is and the token that may push to it.
#[derive(Clone, PartialEq, Eq)]
pub struct Remote {
    /// `https://forge/owner/name.git`, or a local path in tests; never with credentials.
    pub url: String,
    token: Option<String>,
}

impl Remote {
    pub fn new(url: impl Into<String>, token: Option<String>) -> Remote {
        Remote {
            url: url.into(),
            token: token.filter(|t| !t.trim().is_empty()),
        }
    }

    /// The environment that authenticates git to this remote (empty without a token): an
    /// `Authorization` header for this URL only, so the token is in no argument and no URL.
    pub fn auth_env(&self) -> Vec<(String, String)> {
        let Some(basic) = self.basic() else {
            return vec![];
        };
        vec![
            ("GIT_CONFIG_COUNT".into(), "1".into()),
            (
                "GIT_CONFIG_KEY_0".into(),
                format!("http.{}.extraHeader", self.url),
            ),
            (
                "GIT_CONFIG_VALUE_0".into(),
                format!("Authorization: Basic {basic}"),
            ),
        ]
    }

    /// `text` with the token (and its header form) blanked out.
    pub fn redact(&self, text: &str) -> String {
        match (&self.token, self.basic()) {
            (Some(token), Some(basic)) => {
                text.replace(&basic, "***").replace(token.as_str(), "***")
            }
            _ => text.to_string(),
        }
    }

    /// The token as HTTP basic credentials (GitHub and Gitea take a token as the password).
    fn basic(&self) -> Option<String> {
        self.token
            .as_ref()
            .map(|t| STANDARD.encode(format!("x-access-token:{t}")))
    }
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "***"))
            .finish()
    }
}

/// How a command ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    pub ok: bool,
    pub timed_out: bool,
    /// The end of its output (stdout, then stderr).
    pub output: String,
}

/// A clean working copy of one branch. See the module's documentation.
pub trait Workspace {
    /// Fetches `branch` and `base` from `remote` into a fresh directory and checks out
    /// `branch`, which must be at `head` (the commit the repair was decided for).
    fn checkout(
        &mut self,
        remote: &Remote,
        branch: &str,
        head: &str,
        base: &str,
    ) -> Result<(), String>;
    /// Merges `base` into the branch without committing (a merge, never a rebase); the paths
    /// that conflict.
    fn merge(&mut self, base: &str) -> Result<Vec<String>, String>;
    /// Resolves `paths` by taking the base's side, and stages them.
    fn take_theirs(&mut self, paths: &[String]) -> Result<(), String>;
    /// Runs one of the repository's commands (argv, no shell) in the working copy, with no
    /// credentials, for at most `timeout`.
    fn run(&mut self, argv: &[String], timeout: Duration) -> Result<Ran, String>;
    /// Paths changed in the working copy since the last staging, untracked ones included.
    fn changed(&mut self) -> Result<Vec<String>, String>;
    fn stage(&mut self, paths: &[String]) -> Result<(), String>;
    /// Commits what is staged (the merge) with `message`; the new commit.
    fn commit(&mut self, message: &str) -> Result<String, String>;
    /// Pushes the commit to `branch`, never forced.
    fn push(&mut self, branch: &str) -> Result<(), String>;
}

/// Opens workspaces.
pub trait Workspaces {
    fn open(&self) -> Result<Box<dyn Workspace>, String>;
}

/// Workspaces of [`LocalGit`] in a temporary directory.
pub struct LocalGits;

impl Workspaces for LocalGits {
    fn open(&self) -> Result<Box<dyn Workspace>, String> {
        LocalGit::new().map(|w| Box::new(w) as Box<dyn Workspace>)
    }
}

/// A working copy in a fresh temporary directory, driven by the `git` binary; the directory is
/// removed when it is dropped.
pub struct LocalGit {
    dir: PathBuf,
    remote: Option<Remote>,
}

impl LocalGit {
    pub fn new() -> Result<LocalGit, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "lineworker-repair-{}-{nanos}-{n}",
            std::process::id()
        ));
        // `create_dir` fails on a directory that exists: never one somebody else made.
        std::fs::create_dir(&dir).map_err(|e| format!("cannot create a workspace: {e}"))?;
        Ok(LocalGit { dir, remote: None })
    }

    /// The working copy.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn redact(&self, text: &str) -> String {
        self.remote
            .as_ref()
            .map_or_else(|| text.to_string(), |r| r.redact(text))
    }

    /// Runs git with `args`; with `auth` the remote's credentials are in its environment.
    fn git(&self, args: &[&str], auth: bool) -> Result<Ran, String> {
        let mut cmd = Command::new("git");
        cmd.args(args);
        clean_env(&mut cmd);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", NAME)
            .env("GIT_AUTHOR_EMAIL", EMAIL)
            .env("GIT_COMMITTER_NAME", NAME)
            .env("GIT_COMMITTER_EMAIL", EMAIL);
        if auth && let Some(remote) = &self.remote {
            cmd.envs(remote.auth_env());
        }
        let mut ran = spawn(cmd, &self.dir, GIT_TIMEOUT)?;
        ran.output = self.redact(&ran.output);
        Ok(ran)
    }

    /// Runs git and fails with its output unless it succeeded.
    fn git_ok(&self, args: &[&str], auth: bool) -> Result<String, String> {
        let ran = self.git(args, auth)?;
        if ran.ok {
            Ok(ran.output)
        } else {
            Err(format!(
                "git {} failed{}: {}",
                args.first().unwrap_or(&""),
                if ran.timed_out { " (timed out)" } else { "" },
                ran.output.trim()
            ))
        }
    }

    /// Paths git prints one per line.
    fn paths(&self, args: &[&str]) -> Result<Vec<String>, String> {
        Ok(self
            .git_ok(args, false)?
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect())
    }
}

impl Drop for LocalGit {
    fn drop(&mut self) {
        // Only the directory this workspace created.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The arguments of fetching `branch` and `base` into remote-tracking refs.
pub fn fetch_args(branch: &str, base: &str) -> Vec<String> {
    let mut args: Vec<String> = ["fetch", "--quiet", "--no-tags", "origin"]
        .map(String::from)
        .to_vec();
    for b in [branch, base] {
        args.push(format!("refs/heads/{b}:refs/remotes/origin/{b}"));
    }
    args
}

/// The arguments of pushing the checked-out commit to `branch`: no `+`, no `--force`.
pub fn push_args(branch: &str) -> Vec<String> {
    ["push", "--quiet", "--no-verify", "origin"]
        .map(String::from)
        .into_iter()
        .chain([format!("HEAD:refs/heads/{branch}")])
        .collect()
}

impl Workspace for LocalGit {
    fn checkout(
        &mut self,
        remote: &Remote,
        branch: &str,
        head: &str,
        base: &str,
    ) -> Result<(), String> {
        self.remote = Some(remote.clone());
        self.git_ok(&["init", "--quiet"], false)?;
        self.git_ok(&["remote", "add", "origin", &remote.url], false)?;
        let fetch = fetch_args(branch, base);
        self.git_ok(&fetch.iter().map(String::as_str).collect::<Vec<_>>(), true)?;
        let tracking = format!("refs/remotes/origin/{branch}");
        self.git_ok(&["checkout", "--quiet", "-b", branch, &tracking], false)?;
        let tip = self.git_ok(&["rev-parse", "HEAD"], false)?;
        if tip.trim() != head {
            return Err(format!(
                "the branch is at {} now, not at {head}: it moved since it was read",
                tip.trim()
            ));
        }
        Ok(())
    }

    fn merge(&mut self, base: &str) -> Result<Vec<String>, String> {
        let theirs = format!("refs/remotes/origin/{base}");
        let ran = self.git(&["merge", "--no-ff", "--no-commit", &theirs], false)?;
        let conflicts = self.paths(&["diff", "--name-only", "--diff-filter=U"])?;
        if !ran.ok && conflicts.is_empty() {
            return Err(format!("git merge failed: {}", ran.output.trim()));
        }
        Ok(conflicts)
    }

    fn take_theirs(&mut self, paths: &[String]) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut args = vec!["checkout", "--theirs", "--"];
        args.extend(paths.iter().map(String::as_str));
        self.git_ok(&args, false)?;
        self.stage(paths)
    }

    fn run(&mut self, argv: &[String], timeout: Duration) -> Result<Ran, String> {
        let (program, args) = argv.split_first().ok_or("an empty command")?;
        let mut cmd = Command::new(program);
        cmd.args(args);
        clean_env(&mut cmd);
        let mut ran = spawn(cmd, &self.dir, timeout)?;
        ran.output = self.redact(&ran.output);
        Ok(ran)
    }

    fn changed(&mut self) -> Result<Vec<String>, String> {
        let mut paths = self.paths(&["diff", "--name-only"])?;
        paths.extend(self.paths(&["ls-files", "--others", "--exclude-standard"])?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }

    fn stage(&mut self, paths: &[String]) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut args = vec!["add", "--all", "--"];
        args.extend(paths.iter().map(String::as_str));
        self.git_ok(&args, false).map(drop)
    }

    fn commit(&mut self, message: &str) -> Result<String, String> {
        self.git_ok(
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "--no-verify",
                "-m",
                message,
            ],
            false,
        )?;
        Ok(self
            .git_ok(&["rev-parse", "HEAD"], false)?
            .trim()
            .to_string())
    }

    fn push(&mut self, branch: &str) -> Result<(), String> {
        let args = push_args(branch);
        self.git_ok(&args.iter().map(String::as_str).collect::<Vec<_>>(), true)
            .map(drop)
    }
}

/// Leaves only [`ALLOWED_ENV`] of lineworker's environment to a command.
fn clean_env(cmd: &mut Command) {
    cmd.env_clear();
    for key in ALLOWED_ENV {
        if let Ok(value) = std::env::var(key) {
            cmd.env(key, value);
        }
    }
}

/// The end of `text`, at most [`TAIL`] bytes, cut at a character boundary.
fn tail(text: &str) -> String {
    let mut start = text.len().saturating_sub(TAIL);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

type Pipe = Option<Box<dyn Read + Send>>;

/// Runs `cmd` in `dir` for at most `timeout`; the output is read while it runs.
fn spawn(mut cmd: Command, dir: &Path, timeout: Duration) -> Result<Ran, String> {
    let mut child = cmd
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {:?}: {e}", cmd.get_program()))?;
    let reader = |pipe: Pipe| {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut out);
            }
            out
        })
    };
    let out = reader(child.stdout.take().map(|p| Box::new(p) as _));
    let err = reader(child.stderr.take().map(|p| Box::new(p) as _));
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut text =
                    String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
                text.push_str(&String::from_utf8_lossy(&err.join().unwrap_or_default()));
                return Ok(Ran {
                    ok: status.success(),
                    timed_out: false,
                    output: tail(&text),
                });
            }
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                // The readers are left behind: a grandchild may still hold the pipes.
                return Ok(Ran {
                    ok: false,
                    timed_out: true,
                    output: format!("timed out after {} s", timeout.as_secs()),
                });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("waiting for {:?}: {e}", cmd.get_program())),
        }
    }
}

#[cfg(test)]
#[path = "workspace_test.rs"]
mod tests;
