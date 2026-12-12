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
/// no token reaches the pull request's code. Homes and caches are not among them: a command gets
/// a fresh home of its own (see [`LocalGit::run`]). Proxy settings are left out too, since a proxy
/// address can carry a password.
const ALLOWED_ENV: &[&str] = &[
    "PATH",
    "USER",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "TERM",
    "RUSTUP_TOOLCHAIN",
    "GOFLAGS",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// The variables a repository's command (and a model run) gets from lineworker's environment.
pub fn allowed_env() -> &'static [&'static str] {
    ALLOWED_ENV
}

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
    /// Its exit status, when it exited (not killed).
    pub code: Option<i32>,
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
    /// Records the resolved merge (the index) and the state of the repository before the
    /// repository's own commands run.
    fn seal(&mut self) -> Result<Seal, String>;
    /// Runs one of the repository's commands (argv, no shell) in the working copy, with no
    /// credentials and a fresh home, for at most `timeout`.
    fn run(&mut self, argv: &[String], timeout: Duration) -> Result<Ran, String>;
    /// After the commands: `Err` if they changed the repository's state (HEAD, the merge, its
    /// git configuration); else the index is reset to the sealed merge, whatever the commands
    /// staged, and the paths that differ from it in the working copy are returned, untracked
    /// ones included.
    fn changes(&mut self, seal: &Seal) -> Result<Vec<String>, String>;
    /// Stages exactly `paths`.
    fn stage(&mut self, paths: &[String]) -> Result<(), String>;
    /// Commits what is staged (the merge) with `message`; the new commit.
    fn commit(&mut self, message: &str) -> Result<String, String>;
    /// Pushes the commit to `branch`, never forced.
    fn push(&mut self, branch: &str) -> Result<(), String>;
    /// The working copy's directory, where a model runs; `None` where there is none.
    fn path(&self) -> Option<PathBuf> {
        None
    }
    /// `git diff` of the conflicted merge (at most 64 KiB of its end), for a model's prompt.
    fn conflict_diff(&mut self) -> Result<String, String> {
        Ok(String::new())
    }
    /// The paths of `paths` whose working copy still holds a conflict marker.
    fn conflict_markers(&mut self, _paths: &[String]) -> Result<Vec<String>, String> {
        Err("this workspace cannot read its files".into())
    }
    /// The paths of `paths` that are symlinks, lie under a symlinked directory or are
    /// submodules (gitlinks), in the working copy or the index.
    fn special_paths(&mut self, _paths: &[String]) -> Result<Vec<String>, String> {
        Err("this workspace cannot read its files".into())
    }
}

/// The resolved merge and the state of the repository before the repository's commands ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seal {
    /// The tree of the resolved merge.
    pub tree: String,
    /// HEAD, its branch, MERGE_HEAD and the git configuration of the working copy.
    pub state: String,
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
    root: PathBuf,
    dir: PathBuf,
    /// The home of the repository's commands, empty at the start.
    home: PathBuf,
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
        let root = std::env::temp_dir().join(format!(
            "lineworker-repair-{}-{nanos}-{n}",
            std::process::id()
        ));
        // `create_dir` fails on a directory that exists: never one somebody else made.
        std::fs::create_dir(&root).map_err(|e| format!("cannot create a workspace: {e}"))?;
        let (dir, home) = (root.join("work"), root.join("home"));
        let made = std::fs::create_dir(&dir).and_then(|()| std::fs::create_dir(&home));
        let ws = LocalGit {
            root,
            dir,
            home,
            remote: None,
        };
        made.map_err(|e| format!("cannot create a workspace: {e}"))?;
        Ok(ws)
    }

    /// The state the repository's commands must not change.
    fn state(&self) -> Result<String, String> {
        let head = self.git_ok(&["rev-parse", "HEAD"], false)?;
        let branch = self.git_ok(&["symbolic-ref", "HEAD"], false)?;
        // A repair of red checks merges nothing: no MERGE_HEAD is a state too.
        let merge = self.git(&["rev-parse", "--verify", "--quiet", "MERGE_HEAD"], false)?;
        let merge = if merge.ok {
            merge.output
        } else {
            "no merge\n".into()
        };
        let config = std::fs::read_to_string(self.dir.join(".git").join("config"))
            .map_err(|e| format!("cannot read the git configuration: {e}"))?;
        Ok(format!("{}{}{}{config}", head, branch, merge))
    }

    /// Paths git prints separated by NUL.
    fn paths_z(&self, args: &[&str]) -> Result<Vec<String>, String> {
        Ok(self
            .git_ok(args, false)?
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect())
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
        // No hook and no file-system monitor runs, whatever the working copy's configuration says.
        cmd.args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args);
        clean_env(&mut cmd);
        cmd.env("HOME", &self.home)
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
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
}

impl Drop for LocalGit {
    fn drop(&mut self) {
        // Only the directory this workspace created.
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The environment of a repository's command beside [`ALLOWED_ENV`]: every home and cache in
/// `home`, a fresh directory, so that no credential file of lineworker's user (`~/.git-credentials`,
/// `~/.npmrc`, `~/.cargo/credentials.toml`) can be read. Toolchains installed by rustup stay
/// reachable (`RUSTUP_HOME` holds no credential).
pub fn command_env(home: &Path, rustup_home: Option<PathBuf>) -> Vec<(String, PathBuf)> {
    let mut env: Vec<(String, PathBuf)> = [
        ("HOME", ""),
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_CACHE_HOME", ".cache"),
        ("XDG_DATA_HOME", ".local/share"),
        ("CARGO_HOME", ".cargo"),
        ("NPM_CONFIG_USERCONFIG", ".npmrc"),
        ("NPM_CONFIG_CACHE", ".npm"),
        ("PIP_CACHE_DIR", ".cache/pip"),
        ("GEM_HOME", ".gem"),
        ("GOPATH", "go"),
        ("GOMODCACHE", "go/pkg/mod"),
        ("GOCACHE", ".cache/go-build"),
    ]
    .into_iter()
    .map(|(k, sub)| {
        (
            k.to_string(),
            if sub.is_empty() {
                home.to_path_buf()
            } else {
                home.join(sub)
            },
        )
    })
    .collect();
    if let Some(r) = rustup_home {
        env.push(("RUSTUP_HOME".into(), r));
    }
    env
}

/// Where rustup keeps its toolchains for lineworker's user.
fn rustup_home() -> Option<PathBuf> {
    std::env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".rustup")))
        .filter(|p| p.is_dir())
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
        let conflicts = self.paths_z(&["diff", "-z", "--name-only", "--diff-filter=U"])?;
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
        cmd.envs(command_env(&self.home, rustup_home()))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        let mut ran = spawn(cmd, &self.dir, timeout)?;
        ran.output = self.redact(&ran.output);
        Ok(ran)
    }

    fn seal(&mut self) -> Result<Seal, String> {
        let tree = self.git_ok(&["write-tree"], false)?.trim().to_string();
        Ok(Seal {
            tree,
            state: self.state()?,
        })
    }

    fn changes(&mut self, seal: &Seal) -> Result<Vec<String>, String> {
        if self.state()? != seal.state {
            return Err(
                "the commands changed the repository's state (HEAD, the merge or its git \
                 configuration)"
                    .into(),
            );
        }
        // Whatever the commands staged is dropped: the index is the resolved merge again.
        self.git_ok(&["read-tree", &seal.tree], false)?;
        let mut paths = self.paths_z(&["diff", "-z", "--name-only"])?;
        paths.extend(self.paths_z(&["ls-files", "-z", "--others", "--exclude-standard"])?);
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

    fn path(&self) -> Option<PathBuf> {
        Some(self.dir.clone())
    }

    fn conflict_diff(&mut self) -> Result<String, String> {
        let mut cmd = Command::new("git");
        cmd.args([
            "-c",
            "core.fsmonitor=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
        ]);
        clean_env(&mut cmd);
        cmd.env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        let raw = spawn_raw(cmd, &self.dir, GIT_TIMEOUT, None)?;
        Ok(self.redact(&String::from_utf8_lossy(&raw.stdout)))
    }

    fn conflict_markers(&mut self, paths: &[String]) -> Result<Vec<String>, String> {
        let mut left = Vec::new();
        for p in paths {
            if p.starts_with('/') || p.split('/').any(|c| c == "..") {
                return Err(format!("an unexpected path: {p}"));
            }
            match std::fs::read(self.dir.join(p)) {
                Ok(bytes) => {
                    if crate::model_prompt::has_conflict_markers(&String::from_utf8_lossy(&bytes)) {
                        left.push(p.clone());
                    }
                }
                // A conflicted file the change deleted holds no marker.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot read {p}: {e}")),
            }
        }
        Ok(left)
    }

    fn special_paths(&mut self, paths: &[String]) -> Result<Vec<String>, String> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = vec!["ls-files", "--stage", "-z", "--"];
        args.extend(paths.iter().map(String::as_str));
        let entries = self.paths_z(&args)?;
        // `<mode> <object> <stage>\t<path>`: 120000 is a symlink, 160000 a gitlink.
        let staged: Vec<String> = entries
            .iter()
            .filter_map(|e| e.split_once('\t'))
            .filter(|(meta, _)| meta.starts_with("120000 ") || meta.starts_with("160000 "))
            .map(|(_, p)| p.to_string())
            .collect();
        let mut special = Vec::new();
        for p in paths {
            if p.starts_with('/') || p.split('/').any(|c| c == "..") {
                return Err(format!("an unexpected path: {p}"));
            }
            let mut at = self.dir.clone();
            let mut odd = staged.contains(p);
            for part in p.split('/') {
                at.push(part);
                match std::fs::symlink_metadata(&at) {
                    Ok(m) if m.file_type().is_symlink() => odd = true,
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) => return Err(format!("cannot read {p}: {e}")),
                }
            }
            // A directory where a file changed is a nested repository.
            odd |= at.is_dir() && !at.is_symlink();
            if odd {
                special.push(p.clone());
            }
        }
        Ok(special)
    }
}

/// Leaves only [`ALLOWED_ENV`] of lineworker's environment to a command.
pub(crate) fn clean_env(cmd: &mut Command) {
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

/// How much of each stream of a command is kept while it runs; the rest is read and dropped.
const KEEP: usize = 64 * 1024;

/// The last `cap` bytes of a stream.
struct Tail {
    cap: usize,
    buf: std::collections::VecDeque<u8>,
}

impl Tail {
    fn new(cap: usize) -> Tail {
        Tail {
            cap,
            buf: std::collections::VecDeque::with_capacity(cap.min(KEEP)),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let bytes = &bytes[bytes.len().saturating_sub(self.cap)..];
        let over = (self.buf.len() + bytes.len()).saturating_sub(self.cap);
        self.buf.drain(..over);
        self.buf.extend(bytes);
    }

    fn into_bytes(self) -> Vec<u8> {
        self.buf.into()
    }
}

/// How long the output of a command that ended is still read: a process it left behind may
/// hold its pipes open; after this the readers are abandoned. A reader whose pipe is held by a
/// process that left the process group stays blocked until that process closes it: an accepted
/// leak, documented next to #154 in docs/design.md.
const READ_GRACE: Duration = Duration::from_secs(2);

/// Kills the process group (unix) or the process tree (Windows) of `pid`, best effort.
fn kill_tree(pid: u32) {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("kill");
        c.args(["-KILL", &format!("-{pid}")]);
        c
    };
    #[cfg(not(unix))]
    let mut cmd = {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        c
    };
    let _ = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// How a process ended, with the last [`KEEP`] bytes of each of its streams.
pub(crate) struct Raw {
    pub ok: bool,
    pub timed_out: bool,
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Runs `cmd` in `dir` for at most `timeout`; the output is read while it runs.
fn spawn(cmd: Command, dir: &Path, timeout: Duration) -> Result<Ran, String> {
    let raw = spawn_raw(cmd, dir, timeout, None)?;
    if raw.timed_out {
        return Ok(Ran {
            ok: false,
            timed_out: true,
            code: None,
            output: format!("timed out after {} s", timeout.as_secs()),
        });
    }
    let mut text = String::from_utf8_lossy(&raw.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&raw.stderr));
    Ok(Ran {
        ok: raw.ok,
        timed_out: false,
        code: raw.code,
        output: tail(&text),
    })
}

/// Runs `cmd` in `dir` for at most `timeout`, with `input` on its standard input (else none);
/// the output is read while it runs. The command gets a process group of its own (unix), which
/// is killed when it ends or times out, so that nothing it started in the background outlives
/// it or keeps the run waiting.
pub(crate) fn spawn_raw(
    mut cmd: Command,
    dir: &Path,
    timeout: Duration,
    input: Option<Vec<u8>>,
) -> Result<Raw, String> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd
        .current_dir(dir)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {:?}: {e}", cmd.get_program()))?;
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        // Written from its own thread, so a child that does not read cannot block the run.
        std::thread::spawn(move || {
            let _ = std::io::Write::write_all(&mut stdin, &bytes);
        });
    }
    let (send, received) = std::sync::mpsc::channel();
    let reader = |pipe: Pipe, which: usize| {
        let send = send.clone();
        std::thread::spawn(move || {
            let mut tail = Tail::new(KEEP);
            if let Some(mut p) = pipe {
                let mut chunk = [0u8; 8192];
                // Read to the end, so the command never blocks on a full pipe.
                while let Ok(n) = p.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    tail.push(&chunk[..n]);
                }
            }
            let _ = send.send((which, tail.into_bytes()));
        });
    };
    reader(child.stdout.take().map(|p| Box::new(p) as _), 0);
    reader(child.stderr.take().map(|p| Box::new(p) as _), 1);
    let pid = child.id();
    let started = Instant::now();
    let (status, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (Some(status), false),
            Ok(None) if started.elapsed() >= timeout => {
                kill_tree(pid);
                let _ = child.kill();
                let _ = child.wait();
                break (None, true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                kill_tree(pid);
                return Err(format!("waiting for {:?}: {e}", cmd.get_program()));
            }
        }
    };
    // Whatever it left running goes too.
    kill_tree(pid);
    let mut streams = [Vec::new(), Vec::new()];
    let deadline = Instant::now() + READ_GRACE;
    for _ in 0..2 {
        let left = deadline.saturating_duration_since(Instant::now());
        match received.recv_timeout(left) {
            Ok((which, bytes)) => streams[which] = bytes,
            Err(_) => break,
        }
    }
    let [stdout, stderr] = streams;
    if timed_out {
        return Ok(Raw {
            ok: false,
            timed_out: true,
            code: None,
            stdout,
            stderr,
        });
    }
    let status = status.ok_or("no exit status")?;
    Ok(Raw {
        ok: status.success(),
        timed_out: false,
        code: status.code(),
        stdout,
        stderr,
    })
}

#[cfg(test)]
#[path = "workspace_test.rs"]
mod tests;
