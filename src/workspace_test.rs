use std::cell::RefCell;
use std::path::Path;
use std::process::Command;

use super::*;
use crate::act::{Write, Writer};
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
    let ours: Vec<String> = std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| k.starts_with("CARGO_") && !ALLOWED_ENV.contains(&k.as_str()))
        .collect();
    assert!(!ours.is_empty(), "cargo sets CARGO_* for a test");
    for key in ours {
        assert!(
            !ran.output
                .lines()
                .any(|l| l.starts_with(&format!("{key}="))),
            "{key} reached the command"
        );
    }
    drop(ws);
    assert!(!dir.exists(), "the workspace is removed");
}

/// Runs git in `dir` for the test's own setup.
fn git(dir: &Path, args: &[&str]) -> String {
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
fn remote_with_conflict(root: &Path, other: bool) -> String {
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

fn task(head: &str, fast_check: &str) -> Task {
    let sh = |s: &str| vec!["sh".to_string(), "-c".to_string(), s.to_string()];
    Task {
        repo: "acme/shop".into(),
        number: 7,
        head: head.into(),
        branch: "feat".into(),
        base: "main".into(),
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
    }
}

/// A fresh directory for one test.
fn scratch(name: &str) -> std::path::PathBuf {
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
