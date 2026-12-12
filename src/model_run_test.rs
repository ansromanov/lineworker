use std::time::Duration;

use super::*;
use crate::model_access::{Auth, ModelSection};

fn run(dir: &Path) -> ModelRun<'_> {
    ModelRun {
        dir,
        prompt: "the prompt",
        model: "haiku",
        tools: TOOLS,
        max_turns: 20,
        timeout: Duration::from_secs(900),
    }
}

#[test]
fn claude_runs_headless_bounded_and_without_the_pull_request_s_settings() {
    let dir = Path::new("/work");
    let args = claude_args(&run(dir));
    let has = |a: &str| args.iter().any(|x| x == a);
    let after = |a: &str| {
        args.iter()
            .position(|x| x == a)
            .map(|i| args[i + 1].clone())
    };
    assert!(has("-p") && has("--restricted") && has("--safe-mode"));
    assert!(has("--strict-mcp-config") && has("--no-session-persistence"));
    assert_eq!(after("--output-format").as_deref(), Some("json"));
    assert_eq!(after("--model").as_deref(), Some("haiku"));
    assert_eq!(after("--max-turns").as_deref(), Some("20"));
    assert_eq!(
        after("--tools").as_deref(),
        Some("Read,Edit,Write,Glob,Grep")
    );
    assert_eq!(
        after("--allowedTools").as_deref(),
        Some("Read,Edit,Write,Glob,Grep")
    );
    // No shell, no network, never a bypass; the prompt goes on stdin, not in argv.
    for a in &args {
        assert!(!a.contains("Bash") && !a.contains("Web"), "{a}");
        assert!(!a.contains("dangerously") && !a.contains("bypass"), "{a}");
        assert_ne!(a, "the prompt");
    }
}

fn section(auth: Auth) -> ModelSection {
    ModelSection {
        auth,
        ..ModelSection::default()
    }
}

#[test]
fn the_credential_comes_from_the_file_else_the_environment_into_one_variable() {
    let read = |p: &str| -> Result<String, String> {
        if p == "/run/key" {
            Ok("placeholder-key\n".into())
        } else {
            Err(format!("cannot read {p}"))
        }
    };
    let env = |k: &str| (k == "ANTHROPIC_API_KEY").then(|| "from-env".to_string());
    let mut s = section(Auth::ApiKey);
    s.api_key_file = Some("/run/key".into());
    let c = credential(&s, &read, &env).unwrap();
    assert_eq!(
        (c.var(), c.value()),
        ("ANTHROPIC_API_KEY", "placeholder-key")
    );
    // Its Debug form never shows the value.
    assert!(!format!("{c:?}").contains("placeholder-key"));
    let c = credential(&section(Auth::ApiKey), &read, &env).unwrap();
    assert_eq!(c.value(), "from-env");
    let mut sub = section(Auth::Subscription);
    sub.token_file = Some("/run/key".into());
    let c = credential(&sub, &read, &env).unwrap();
    assert_eq!(c.var(), "CLAUDE_CODE_OAUTH_TOKEN");
    // Nothing there, an empty file, a file that cannot be read: an error that names no value.
    let none = |_: &str| None;
    assert!(credential(&section(Auth::Subscription), &read, &none).is_err());
    let empty = |_: &str| Ok("  \n".to_string());
    let mut s = section(Auth::ApiKey);
    s.api_key_file = Some("/x".into());
    assert!(credential(&s, &empty, &none).is_err());
    s.api_key_file = Some("/missing".into());
    let e = credential(&s, &read, &none).unwrap_err();
    assert!(e.contains("/missing"), "{e}");
}

#[test]
fn the_child_gets_the_cleaned_environment_and_only_its_one_credential() {
    let home = Path::new("/tmp/h");
    let env = child_env(
        home,
        None,
        &Credential::new("ANTHROPIC_API_KEY", "placeholder"),
    );
    let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    assert!(keys.contains(&"HOME") && keys.contains(&"ANTHROPIC_API_KEY"));
    assert_eq!(
        keys.iter()
            .filter(|k| k.contains("ANTHROPIC") || k.contains("CLAUDE"))
            .count(),
        1
    );
}

#[test]
fn the_repository_s_commands_never_get_a_model_credential() {
    for k in crate::workspace::allowed_env() {
        assert!(!k.contains("ANTHROPIC") && !k.contains("CLAUDE"), "{k}");
    }
}

#[cfg(unix)]
#[test]
fn local_claude_passes_the_prompt_on_stdin_and_the_credential_only_in_the_environment() {
    let root = std::env::temp_dir().join(format!("lineworker-test-claude-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let key = root.join("key");
    std::fs::write(&key, "placeholder-credential\n").unwrap();
    // A stand-in for `claude`: it records its argv, environment and input, and answers.
    let fake = root.join("claude");
    let out = root.join("out");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\necho \"$@\" > {o}.argv\nenv > {o}.env\ncat > {o}.stdin\n\
             echo '{{\"type\":\"result\",\"is_error\":false,\"num_turns\":2,\"result\":\"ok placeholder-credential\",\
             \"total_cost_usd\":0.01,\"modelUsage\":{{\"claude-haiku-5-5\":{{\"outputTokens\":5}}}}}}'\n",
            o = out.display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&fake).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&fake, perms).unwrap();
    let runner = LocalClaude {
        section: ModelSection {
            api_key_file: Some(key.to_string_lossy().into_owned()),
            ..ModelSection::default()
        },
        program: fake.to_string_lossy().into_owned(),
    };
    let report = runner.run(&run(&root)).unwrap();
    assert_eq!(
        (report.model.as_str(), report.turns),
        ("claude-haiku-5-5", 2)
    );
    // What the model printed is redacted.
    assert_eq!(report.result, "ok ***");
    let read = |ext: &str| std::fs::read_to_string(format!("{}.{ext}", out.display())).unwrap();
    assert_eq!(read("stdin"), "the prompt");
    assert!(!read("argv").contains("placeholder-credential"));
    assert!(read("argv").contains("--restricted"));
    let env = read("env");
    assert!(
        env.lines()
            .any(|l| l == "ANTHROPIC_API_KEY=placeholder-credential")
    );
    // Its own fresh home, removed afterwards.
    let home = env
        .lines()
        .find_map(|l| l.strip_prefix("HOME="))
        .unwrap()
        .to_string();
    assert!(home.contains("lineworker-model-"), "{home}");
    assert!(!Path::new(&home).exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn local_claude_is_not_ready_without_a_readable_credential() {
    let runner = LocalClaude {
        section: ModelSection {
            api_key_file: Some("/nonexistent/lineworker-test-key".into()),
            ..ModelSection::default()
        },
        program: "claude".into(),
    };
    let e = runner.ready().unwrap_err();
    assert!(e.contains("/nonexistent/lineworker-test-key"), "{e}");
}

#[test]
fn local_claude_finds_its_credential_in_the_working_copy_and_names_only_the_file() {
    let root = std::env::temp_dir().join(format!("lineworker-test-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let work = root.join("work");
    std::fs::create_dir_all(work.join("src")).unwrap();
    let key = root.join("key");
    std::fs::write(&key, "placeholder-credential\n").unwrap();
    let runner = |file: &Path| LocalClaude {
        section: ModelSection {
            api_key_file: Some(file.to_string_lossy().into_owned()),
            ..ModelSection::default()
        },
        program: "claude".into(),
    };
    let runner_ok = runner(&key);
    std::fs::write(work.join("src/lib.rs"), "fn main() {}\n").unwrap();
    assert_eq!(runner_ok.scan(&work), Ok(None));
    // An untracked file on an allowed path, with the credential inside text.
    std::fs::write(work.join("src/notes.txt"), "key: placeholder-credential\n").unwrap();
    assert_eq!(runner_ok.scan(&work), Ok(Some("src/notes.txt".into())));
    // Fails closed: a credential that cannot be read is an error, not "nothing found".
    let missing = runner(&root.join("absent"));
    assert!(missing.scan(&work).unwrap_err().contains("absent"));
    let _ = std::fs::remove_dir_all(&root);
}
