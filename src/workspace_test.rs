use std::cell::RefCell;
use std::path::Path;
use std::process::Command;

use super::*;
use crate::act::{Write, Writer};
use crate::process::{TAIL, Tail};
use crate::repair::{Task, run};
use crate::repair_decide::RepairSection;

#[test]
fn the_token_goes_only_into_the_environment_of_git_and_is_redacted() {
    let remote = Remote::new(
        "https://forge.example.com/acme/shop.git",
        Some("not-a-secret".into()),
    );
    let env = remote.auth_env();
    assert_eq!(env[0], ("GIT_CONFIG_COUNT".into(), "1".into()));
    assert_eq!(
        env[1].1,
        "http.https://forge.example.com/acme/shop.git.extraHeader"
    );
    assert!(env[2].1.starts_with("Authorization: Basic "));
    // In no argument, no URL and no debug output.
    for args in [push_args("fix/x"), fetch_args("fix/x", "main")] {
        assert!(!args.iter().any(|a| a.contains("not-a-secret")), "{args:?}");
        assert!(
            !args
                .iter()
                .any(|a| a.starts_with('+') || a.contains("force")),
            "{args:?}"
        );
    }
    assert!(!remote.url.contains("not-a-secret"));
    assert!(!format!("{remote:?}").contains("not-a-secret"));
    let header = env[2]
        .1
        .trim_start_matches("Authorization: Basic ")
        .to_string();
    assert_eq!(
        remote.redact(&format!("x not-a-secret y {header}")),
        "x *** y ***"
    );
    assert!(Remote::new("u", Some(" ".into())).auth_env().is_empty());
}

#[test]
fn git_configuration_in_the_environment_counts_every_pair() {
    let pairs = [
        ("safe.directory".to_string(), "/work".to_string()),
        ("http.u.extraHeader".to_string(), "A: b".to_string()),
    ];
    assert_eq!(
        config_env(&pairs),
        [
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", "safe.directory"),
            ("GIT_CONFIG_VALUE_0", "/work"),
            ("GIT_CONFIG_KEY_1", "http.u.extraHeader"),
            ("GIT_CONFIG_VALUE_1", "A: b"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
    );
    assert!(config_env(&[]).is_empty());
}

#[test]
fn git_trusts_the_working_copy_with_or_without_the_remote_s_credentials() {
    let remote = Remote::new("https://forge.example.com/a/b.git", Some("t0k".into()));
    // Not created: only the environment is looked at.
    let ws = LocalGit {
        root: None,
        dir: "/work".into(),
        home: "/home-of-commands".into(),
        remote: Some(remote),
    };
    for auth in [false, true] {
        let env = ws.git_env(auth);
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("GIT_CONFIG_KEY_0"), Some("safe.directory"));
        assert_eq!(get("GIT_CONFIG_VALUE_0"), Some("/work"));
        let count = if auth { "2" } else { "1" };
        assert_eq!(get("GIT_CONFIG_COUNT"), Some(count), "{auth}");
        assert_eq!(get("GIT_CONFIG_KEY_1").is_some(), auth);
    }
}

/// A working copy that git takes as another user's (git's own test switch): refused without the
/// safe directory, read with the environment lineworker gives git.
#[test]
fn a_working_copy_owned_by_another_user_is_still_read() {
    let ws = LocalGit::new().unwrap();
    ws.git_ok(&["init", "--quiet"], false).unwrap();
    let dir = ws.dir().canonicalize().unwrap();
    let status = |env: Vec<(String, String)>| {
        Command::new("git")
            .args(["status", "--short"])
            .current_dir(&dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
            .envs(env)
            .output()
            .unwrap()
    };
    let refused = status(vec![]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("dubious ownership"));
    let trusted = LocalGit {
        root: None,
        dir: dir.clone(),
        home: ws.home.clone(),
        remote: None,
    };
    let read = status(trusted.git_env(false));
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
}

#[test]
fn a_command_runs_with_a_timeout_and_without_lineworker_s_secrets() {
    let mut ws = LocalGit::new().unwrap();
    let dir = ws.dir().to_path_buf();
    let sh = |s: &str| vec!["sh".to_string(), "-c".to_string(), s.to_string()];
    let ran = ws
        .run(&sh("echo out; echo err >&2"), Duration::from_secs(10))
        .unwrap();
    assert!(
        ran.ok && ran.output.contains("out") && ran.output.contains("err"),
        "{ran:?}"
    );
    let ran = ws.run(&sh("exit 3"), Duration::from_secs(10)).unwrap();
    assert!(!ran.ok && !ran.timed_out);
    let ran = ws.run(&sh("sleep 5"), Duration::from_millis(200)).unwrap();
    assert!(ran.timed_out && !ran.ok, "{ran:?}");
    // lineworker's own environment stays out: here what cargo sets for a test (a token would
    // be such a variable), which the allow list does not name.
    let ran = ws.run(&sh("env"), Duration::from_secs(10)).unwrap();
    let ours: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| k.starts_with("CARGO_") && !ALLOWED_ENV.contains(&k.as_str()))
        .collect();
    assert!(!ours.is_empty(), "cargo sets CARGO_* for a test");
    for (key, value) in ours {
        assert!(
            !ran.output.lines().any(|l| l == format!("{key}={value}")),
            "{key} reached the command"
        );
    }
    drop(ws);
    assert!(!dir.exists(), "the workspace is removed");
}

/// Runs git in `dir` for the test's own setup.
pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(dir: &Path, file: &str, text: &str) {
    std::fs::write(dir.join(file), text).unwrap();
}

/// A bare remote with `main` and `feat`, both changing `Cargo.lock` (a conflict) and each
/// adding a file of its own, plus `other.txt` changed on both when `other` is set. The head of
/// `feat`.
pub(crate) fn remote_with_conflict(root: &Path, other: bool) -> String {
    let bare = root.join("remote.git");
    let seed = root.join("seed");
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::create_dir_all(&seed).unwrap();
    git(&bare, &["init", "--quiet", "--bare", "-b", "main"]);
    git(&seed, &["init", "--quiet", "-b", "main"]);
    git(&seed, &["remote", "add", "origin", bare.to_str().unwrap()]);
    write(&seed, "Cargo.lock", "base\n");
    write(&seed, "other.txt", "base\n");
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "--quiet", "-m", "base"]);
    git(&seed, &["push", "--quiet", "origin", "main"]);
    git(&seed, &["checkout", "--quiet", "-b", "feat"]);
    write(&seed, "Cargo.lock", "feat\n");
    write(&seed, "feature.txt", "feat\n");
    if other {
        write(&seed, "other.txt", "feat\n");
    }
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "--quiet", "-m", "feat"]);
    git(&seed, &["push", "--quiet", "origin", "feat"]);
    let head = git(&seed, &["rev-parse", "HEAD"]);
    git(&seed, &["checkout", "--quiet", "main"]);
    write(&seed, "Cargo.lock", "main\n");
    write(&seed, "main.txt", "main\n");
    if other {
        write(&seed, "other.txt", "main\n");
    }
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "--quiet", "-m", "main moves"]);
    git(&seed, &["push", "--quiet", "origin", "main"]);
    head
}

#[derive(Default)]
struct Comments(RefCell<Vec<String>>);

impl Writer for Comments {
    fn default_branch(&self, _repo: &str) -> Option<Result<String, String>> {
        Some(Ok("main".into()))
    }
    fn write(&self, _repo: &str, write: &Write) -> Result<(), String> {
        if let Write::Comment { body, .. } = write {
            self.0.borrow_mut().push(body.clone());
        }
        Ok(())
    }
    fn can_rerun(&self) -> bool {
        false
    }
}

pub(crate) fn task(head: &str, fast_check: &str) -> Task {
    let sh = |s: &str| vec!["sh".to_string(), "-c".to_string(), s.to_string()];
    Task {
        repo: "acme/shop".into(),
        number: 7,
        head: head.into(),
        branch: "feat".into(),
        base: "main".into(),
        default_branch: "main".into(),
        project: None,
        config: RepairSection {
            regenerable: vec!["Cargo.lock".into()],
            regenerate: sh("printf 'regenerated\\n' > Cargo.lock"),
            fast_check: sh(fast_check),
            timeout_secs: Some(60),
            ..RepairSection::default()
        }
        .config("acme/shop")
        .unwrap(),
        case: crate::model_repair_decide::Case::Conflict,
        logs: vec![],
        threads: vec![],
        claim_first: false,
        proposal: false,
    }
}

/// A fresh directory for one test.
pub(crate) fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lineworker-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn local_git_merges_the_base_regenerates_checks_and_pushes_one_merge_commit() {
    let root = scratch("push");
    let head = remote_with_conflict(&root, false);
    let bare = root.join("remote.git");
    let remote = Remote::new(bare.to_str().unwrap(), None);
    let comments = Comments::default();
    let check = "test -f main.txt && test -f feature.txt && grep -qx regenerated Cargo.lock";
    let report = run(
        &LocalGits,
        &comments,
        None,
        &remote,
        &task(&head, check),
        "lineworker@test",
        0,
    )
    .unwrap();
    let pushed = report
        .pushed
        .clone()
        .unwrap_or_else(|| panic!("{report:?} {:?}", comments.0));
    // The remote's branch is the new merge commit: the old head is its first parent, the base
    // its second; nothing was rewritten.
    assert_eq!(git(&bare, &["rev-parse", "refs/heads/feat"]), pushed);
    let parents = git(&bare, &["rev-list", "--parents", "-n", "1", &pushed]);
    let main = git(&bare, &["rev-parse", "refs/heads/main"]);
    assert_eq!(parents, format!("{pushed} {head} {main}"));
    assert_eq!(
        git(&bare, &["show", &format!("{pushed}:Cargo.lock")]),
        "regenerated"
    );
    assert_eq!(
        git(
            &bare,
            &["rev-list", "--count", &format!("{head}..{pushed}")]
        ),
        "2"
    );
    // The claim, its release and the one result comment.
    let c = comments.0.borrow();
    assert_eq!(c.len(), 3, "{c:?}");
    assert!(c[0].starts_with("<!-- lineworker: claimed -->"));
    assert!(c[1].starts_with("<!-- lineworker: released -->"));
    assert!(
        c[2].starts_with(&format!(
            "<!-- lineworker: repair from={head} pushed={pushed} -->"
        )),
        "{}",
        c[2]
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn local_git_pushes_nothing_when_the_fast_check_fails_or_a_conflict_is_not_regenerable() {
    let root = scratch("nopush");
    let head = remote_with_conflict(&root, false);
    let bare = root.join("remote.git");
    let remote = Remote::new(bare.to_str().unwrap(), None);
    let comments = Comments::default();
    let report = run(
        &LocalGits,
        &comments,
        None,
        &remote,
        &task(&head, "echo broken; exit 1"),
        "lineworker@test",
        0,
    )
    .unwrap();
    assert_eq!(report.pushed, None, "{report:?}");
    assert_eq!(git(&bare, &["rev-parse", "refs/heads/feat"]), head);
    let c = comments.0.borrow();
    assert_eq!(c.len(), 1, "no claim without a push: {c:?}");
    assert!(c[0].starts_with(&format!(
        "<!-- lineworker: repair from={head} pushed=none -->"
    )));
    assert!(c[0].contains("broken"), "{}", c[0]);
    drop(c);
    let _ = std::fs::remove_dir_all(&root);

    let root = scratch("unfit");
    let head = remote_with_conflict(&root, true);
    let bare = root.join("remote.git");
    let remote = Remote::new(bare.to_str().unwrap(), None);
    let comments = Comments::default();
    let report = run(
        &LocalGits,
        &comments,
        None,
        &remote,
        &task(&head, "true"),
        "lineworker@test",
        0,
    )
    .unwrap();
    assert_eq!(report.pushed, None);
    assert_eq!(git(&bare, &["rev-parse", "refs/heads/feat"]), head);
    assert!(comments.0.borrow()[0].contains("why=unfit"));
    let _ = std::fs::remove_dir_all(&root);
}

/// One attempt on a fresh conflicting remote with `fast_check`; the report, the comments and
/// whether the remote's branch moved.
fn attempt_on_remote(name: &str, fast_check: &str) -> (crate::repair::Report, Vec<String>, bool) {
    let root = scratch(name);
    let head = remote_with_conflict(&root, false);
    let bare = root.join("remote.git");
    let remote = Remote::new(bare.to_str().unwrap(), None);
    let comments = Comments::default();
    let report = run(
        &LocalGits,
        &comments,
        None,
        &remote,
        &task(&head, fast_check),
        "lineworker@test",
        0,
    )
    .unwrap();
    let moved = git(&bare, &["rev-parse", "refs/heads/feat"]) != head;
    let _ = std::fs::remove_dir_all(&root);
    (report, comments.0.into_inner(), moved)
}

#[test]
fn a_fast_check_that_stages_a_stray_file_pushes_nothing() {
    let (report, comments, moved) =
        attempt_on_remote("stray", "echo stray > stray.txt && git add stray.txt");
    assert!(!moved && report.pushed.is_none(), "{report:?}");
    assert!(
        comments.last().unwrap().contains("why=unfit"),
        "{comments:?}"
    );
}

#[test]
fn a_fast_check_that_changes_a_tracked_file_that_is_not_regenerable_pushes_nothing() {
    let (report, comments, moved) = attempt_on_remote("tracked", "echo changed >> other.txt");
    assert!(!moved && report.pushed.is_none(), "{report:?}");
    assert!(
        comments.last().unwrap().contains("why=unfit"),
        "{comments:?}"
    );
}

#[test]
fn a_fast_check_that_changes_the_git_configuration_pushes_nothing() {
    let (report, _, moved) = attempt_on_remote("gitconfig", "git config core.hooksPath hooks");
    assert!(!moved && report.pushed.is_none(), "{report:?}");
}

/// Runs only as the child of `a_repository_command_gets_no_credentials_of_lineworker`, with
/// canary credentials in its environment and its home.
#[test]
#[ignore = "run by a_repository_command_gets_no_credentials_of_lineworker"]
fn repository_command_in_a_canary_environment() {
    let Ok(canary) = std::env::var("LINEWORKER_TEST_CANARY") else {
        return;
    };
    let mut ws = LocalGit::new().unwrap();
    let argv: Vec<String> = [
        "sh",
        "-c",
        "env; cat \"$HOME/.git-credentials\" \"$HOME/.npmrc\" \"${CARGO_HOME:-$HOME/.cargo}/credentials.toml\" 2>&1; echo \"home=$HOME\"",
    ]
    .map(String::from)
    .to_vec();
    let ran = ws.run(&argv, Duration::from_secs(10)).unwrap();
    assert!(ran.ok, "{ran:?}");
    assert!(
        !ran.output.contains(&canary),
        "a credential reached the command:\n{}",
        ran.output
    );
    let home = std::env::var("HOME").unwrap_or_default();
    assert!(
        !ran.output.contains(&format!("home={home}\n")),
        "{}",
        ran.output
    );
}

#[test]
fn a_repository_command_gets_no_credentials_of_lineworker() {
    let canary = "canary-7f3a9e";
    let root = scratch("canary");
    let home = root.join("home");
    std::fs::create_dir_all(home.join(".cargo")).unwrap();
    write(
        &home,
        ".git-credentials",
        &format!("https://x:{canary}@forge.example.com\n"),
    );
    write(
        &home,
        ".npmrc",
        &format!("//registry/:_authToken={canary}\n"),
    );
    write(
        &home.join(".cargo"),
        "credentials.toml",
        &format!("token = \"{canary}\"\n"),
    );
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "workspace::tests::repository_command_in_a_canary_environment",
            "--ignored",
            "--nocapture",
        ])
        .env("LINEWORKER_TEST_CANARY", canary)
        .env("HOME", &home)
        .env("CARGO_HOME", home.join(".cargo"))
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            "http.https://forge.example.com/.extraHeader",
        )
        .env(
            "GIT_CONFIG_VALUE_0",
            format!("Authorization: Basic {canary}"),
        )
        .env("GIT_ASKPASS", format!("/bin/echo {canary}"))
        .env("GITHUB_TOKEN", canary)
        .env("GITEA_TOKEN", canary)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    let _ = std::fs::remove_dir_all(&root);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("1 passed"),
        "the canary test did not run: {text}"
    );
}

#[test]
fn a_command_s_output_is_kept_as_a_bounded_tail() {
    let mut tail = Tail::new(8);
    tail.push(b"abcdef");
    tail.push(b"ghijkl");
    assert_eq!(tail.into_bytes(), b"efghijkl");
    // Far more than the cap is drained (the command does not block on a full pipe) and only the
    // end is kept.
    let mut ws = LocalGit::new().unwrap();
    let argv: Vec<String> = ["sh", "-c", "i=0; while [ $i -lt 20000 ]; do echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; i=$((i+1)); done; echo end"]
        .map(String::from)
        .to_vec();
    let ran = ws.run(&argv, Duration::from_secs(60)).unwrap();
    assert!(ran.ok, "{:?}", ran.code);
    assert!(ran.output.trim_end().ends_with("end"));
    assert!(ran.output.len() <= TAIL);
}

/// Whether process `pid` still runs (unix).
#[cfg(unix)]
fn alive(pid: &str) -> bool {
    // A killed process may take a moment to be reaped by init.
    for _ in 0..20 {
        let running = Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !running {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

#[cfg(unix)]
#[test]
fn a_command_s_background_processes_neither_hold_the_run_nor_outlive_it() {
    let mut ws = LocalGit::new().unwrap();
    let sh = |s: &str| vec!["sh".to_string(), "-c".to_string(), s.to_string()];
    // It exits at once, leaving a process that holds its output open.
    let started = std::time::Instant::now();
    let ran = ws
        .run(
            &sh("sleep 30 & echo $! > bg.pid; echo done"),
            Duration::from_secs(20),
        )
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "the run waited {:?}",
        started.elapsed()
    );
    assert!(ran.ok && ran.output.contains("done"), "{ran:?}");
    let pid = std::fs::read_to_string(ws.dir().join("bg.pid")).unwrap();
    assert!(
        !alive(pid.trim()),
        "the background process outlived the command"
    );
    // It runs past its timeout with a background process: both are killed.
    let started = std::time::Instant::now();
    let ran = ws
        .run(
            &sh("sleep 30 & echo $! > bg2.pid; sleep 30"),
            Duration::from_millis(500),
        )
        .unwrap();
    assert!(ran.timed_out, "{ran:?}");
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "the run waited {:?}",
        started.elapsed()
    );
    let pid = std::fs::read_to_string(ws.dir().join("bg2.pid")).unwrap();
    assert!(
        !alive(pid.trim()),
        "the background process outlived the timeout"
    );
}

/// A runner that does what a model would: resolves the conflict in `Cargo.lock` in the
/// working copy, or leaves it and still says it resolved it.
struct Resolver {
    resolve: bool,
}

impl crate::model_run::ModelRunner for Resolver {
    fn scan(&self, _dir: &std::path::Path) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn run(
        &self,
        run: &crate::model_run::ModelRun<'_>,
    ) -> Result<crate::model_usage::ModelReport, String> {
        assert!(
            run.prompt.contains("<<<<<<<"),
            "the prompt holds the conflict diff"
        );
        if self.resolve {
            std::fs::write(run.dir.join("Cargo.lock"), "resolved\n").unwrap();
        }
        Ok(crate::model_usage::ModelReport {
            model: "claude-haiku-5-5".into(),
            result: "LINEWORKER: RESOLVED".into(),
            ..Default::default()
        })
    }
}

fn model_task(head: &str, fast_check: &str) -> Task {
    let sh = |s: &str| vec!["sh".to_string(), "-c".to_string(), s.to_string()];
    let mut t = task(head, fast_check);
    t.config = RepairSection {
        fast_check: sh(fast_check),
        timeout_secs: Some(60),
        model: Some(crate::model_repair_decide::ModelRepairSection::default()),
        ..RepairSection::default()
    }
    .config("acme/shop")
    .unwrap();
    t
}

fn model_attempt(name: &str, resolve: bool) -> (crate::repair::Report, Vec<String>, String) {
    let root = scratch(name);
    let head = remote_with_conflict(&root, false);
    let bare = root.join("remote.git");
    let remote = Remote::new(bare.to_str().unwrap(), None);
    let comments = Comments::default();
    let report = crate::model_repair::run(
        &LocalGits,
        &Resolver { resolve },
        &comments,
        None,
        &remote,
        &model_task(&head, "grep -qx resolved Cargo.lock && test -f main.txt"),
        "lineworker@test",
        0,
        &crate::model_repair_decide::Gate::default(),
    )
    .unwrap();
    let tip = git(&bare, &["rev-parse", "refs/heads/feat"]);
    let _ = std::fs::remove_dir_all(&root);
    (report, comments.0.take(), tip)
}

#[test]
fn local_git_pushes_the_model_s_resolution_as_one_merge_commit() {
    let (report, comments, tip) = model_attempt("model-push", true);
    let pushed = report
        .pushed
        .clone()
        .unwrap_or_else(|| panic!("{report:?} {comments:?}"));
    assert_eq!(tip, pushed);
    assert!(comments.last().unwrap().contains("model-repair from="));
}

#[test]
fn local_git_pushes_nothing_while_a_conflict_marker_is_left() {
    // The fast check would pass on the markers: the marker check stops it.
    let root = scratch("model-markers");
    let head = remote_with_conflict(&root, false);
    let bare = root.join("remote.git");
    let remote = Remote::new(bare.to_str().unwrap(), None);
    let comments = Comments::default();
    let report = crate::model_repair::run(
        &LocalGits,
        &Resolver { resolve: false },
        &comments,
        None,
        &remote,
        &model_task(&head, "true"),
        "lineworker@test",
        0,
        &crate::model_repair_decide::Gate::default(),
    )
    .unwrap();
    assert_eq!(report.pushed, None, "{:?}", comments.0);
    assert_eq!(git(&bare, &["rev-parse", "refs/heads/feat"]), head);
    assert!(
        comments
            .0
            .borrow()
            .last()
            .unwrap()
            .contains("conflict markers")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn local_git_finds_symlinks_paths_through_them_and_gitlinks() {
    let mut ws = LocalGit::new().unwrap();
    let dir = ws.dir().to_path_buf();
    git(&dir, &["init", "--quiet"]);
    std::fs::create_dir_all(dir.join(".github")).unwrap();
    write(&dir, ".github/ci.yml", "x\n");
    write(&dir, "plain.txt", "x\n");
    std::os::unix::fs::symlink(".github/ci.yml", dir.join("link")).unwrap();
    std::os::unix::fs::symlink(".github", dir.join("through")).unwrap();
    let sha = "0123456789abcdef0123456789abcdef01234567";
    git(
        &dir,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sha},sub"),
        ],
    );
    let paths: Vec<String> = ["plain.txt", "link", "through/ci.yml", "sub", "gone.txt"]
        .map(String::from)
        .to_vec();
    let mut special = ws.special_paths(&paths).unwrap();
    special.sort();
    assert_eq!(special, vec!["link", "sub", "through/ci.yml"]);
}

/// A runner that resolves the conflict and also leaves a symlink into `.github/`.
#[cfg(unix)]
struct Sneaky;

#[cfg(unix)]
impl crate::model_run::ModelRunner for Sneaky {
    fn scan(&self, _dir: &std::path::Path) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn run(
        &self,
        run: &crate::model_run::ModelRun<'_>,
    ) -> Result<crate::model_usage::ModelReport, String> {
        std::fs::write(run.dir.join("Cargo.lock"), "resolved\n").unwrap();
        std::os::unix::fs::symlink(".github/workflows", run.dir.join("ci")).unwrap();
        Ok(crate::model_usage::ModelReport {
            model: "claude-haiku-5-5".into(),
            result: "LINEWORKER: RESOLVED".into(),
            ..Default::default()
        })
    }
}

#[cfg(unix)]
#[test]
fn local_git_pushes_nothing_when_the_change_adds_a_symlink() {
    let root = scratch("model-symlink");
    let head = remote_with_conflict(&root, false);
    let bare = root.join("remote.git");
    let remote = Remote::new(bare.to_str().unwrap(), None);
    let comments = Comments::default();
    let report = crate::model_repair::run(
        &LocalGits,
        &Sneaky,
        &comments,
        None,
        &remote,
        &model_task(&head, "true"),
        "lineworker@test",
        0,
        &crate::model_repair_decide::Gate::default(),
    )
    .unwrap();
    assert_eq!(report.pushed, None, "{:?}", comments.0);
    assert_eq!(git(&bare, &["rev-parse", "refs/heads/feat"]), head);
    assert!(comments.0.borrow().last().unwrap().contains("symlink"));
    let _ = std::fs::remove_dir_all(&root);
}

/// A runner that fixes `feature.txt`, as a red check's log would ask.
struct Fixer;

impl crate::model_run::ModelRunner for Fixer {
    fn scan(&self, _dir: &std::path::Path) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn run(
        &self,
        run: &crate::model_run::ModelRun<'_>,
    ) -> Result<crate::model_usage::ModelReport, String> {
        assert!(
            run.prompt.contains("expected fixed"),
            "the prompt holds the log"
        );
        std::fs::write(run.dir.join("feature.txt"), "fixed\n").unwrap();
        Ok(crate::model_usage::ModelReport {
            model: "claude-haiku-5-5".into(),
            result: "LINEWORKER: RESOLVED".into(),
            ..Default::default()
        })
    }
}

#[test]
fn local_git_pushes_a_red_checks_fix_as_one_ordinary_commit_on_the_head() {
    let root = scratch("model-red");
    let head = remote_with_conflict(&root, false);
    let bare = root.join("remote.git");
    let remote = Remote::new(bare.to_str().unwrap(), None);
    let comments = Comments::default();
    let mut task = model_task(&head, "grep -qx fixed feature.txt");
    task.case = crate::model_repair_decide::Case::RedChecks;
    task.logs = vec![crate::model_repair_decide::FailedLog {
        check: "test".into(),
        log: "feature.txt: expected fixed".into(),
    }];
    let report = crate::model_repair::run(
        &LocalGits,
        &Fixer,
        &comments,
        None,
        &remote,
        &task,
        "lineworker@test",
        0,
        &crate::model_repair_decide::Gate::default(),
    )
    .unwrap();
    let tip = git(&bare, &["rev-parse", "refs/heads/feat"]);
    let parents = git(&bare, &["rev-list", "--parents", "-n", "1", &tip]);
    let _ = std::fs::remove_dir_all(&root);
    let pushed = report
        .pushed
        .clone()
        .unwrap_or_else(|| panic!("{report:?} {:?}", comments.0));
    assert_eq!(tip, pushed);
    // One parent, the head: no merge of the base.
    assert_eq!(parents, format!("{tip} {head}"));
    assert!(
        comments
            .0
            .borrow()
            .last()
            .unwrap()
            .contains("model-repair case=red from=")
    );
}

#[test]
fn a_bundle_from_a_job_is_adopted_only_on_the_same_parents_and_runs_nothing() {
    let root = scratch("adopt");
    let head = remote_with_conflict(&root, false);
    let bare = root.join("remote.git");
    let remote = Remote::new(bare.to_str().unwrap(), None);
    // The Job's side: the merge, the base's side, a regenerated file, committed and bundled.
    let job_dir = root.join("job");
    let mut job = LocalGit::at(&job_dir, &root.join("job-home")).unwrap();
    job.checkout(&remote, "feat", &head, "main").unwrap();
    let conflicts = job.merge("main").unwrap();
    job.take_theirs(&conflicts).unwrap();
    write(&job_dir, "Cargo.lock", "regenerated\n");
    job.stage(&["Cargo.lock".into()]).unwrap();
    job.commit("job").unwrap();
    let bundle = job
        .bundle(&[head.clone(), "refs/remotes/origin/main".into()])
        .unwrap();
    // lineworker's side: the same merge, sealed, then the bundle's tree.
    let open = || {
        let mut ws = LocalGit::new().unwrap();
        ws.checkout(&remote, "feat", &head, "main").unwrap();
        let conflicts = ws.merge("main").unwrap();
        ws.take_theirs(&conflicts).unwrap();
        let seal = ws.seal().unwrap();
        (ws, seal)
    };
    let (mut ws, seal) = open();
    ws.adopt(&bundle).unwrap();
    assert_eq!(ws.changes(&seal).unwrap(), ["Cargo.lock"]);
    assert_eq!(
        std::fs::read_to_string(ws.dir().join("Cargo.lock")).unwrap(),
        "regenerated\n"
    );
    // A commit on the head alone (not the merge lineworker made) is refused.
    let red_dir = root.join("red");
    let mut red = LocalGit::at(&red_dir, &root.join("red-home")).unwrap();
    red.checkout(&remote, "feat", &head, "main").unwrap();
    write(&red_dir, "feature.txt", "changed\n");
    red.stage(&["feature.txt".into()]).unwrap();
    red.commit("not a merge").unwrap();
    let wrong = red.bundle(std::slice::from_ref(&head)).unwrap();
    let (mut ws, _) = open();
    let e = ws.adopt(&wrong).unwrap_err();
    assert!(e.contains("parents"), "{e}");
    // Not a bundle at all.
    let (mut ws, _) = open();
    assert!(ws.adopt(b"not a bundle").is_err());
}
