//! The adapters (merge queue, notifier, review bots) seen from the outside: a configuration
//! like one in production keeps its decisions and plans (a golden file), and a configuration
//! with nothing set reaches none of the optional tools.
//!
//! To accept a deliberate change of the golden file, run the tests with
//! `LINEWORKER_BLESS=1` and review the diff of `src/testdata/adapters_golden.txt`.

use crate::claim::{Target, claim, release};
use crate::config::File;
use crate::decide::Config;
use crate::forge::{Forge, Snapshot};
use crate::mainline::MainInput;
use crate::model::tests::{check, pull};
use crate::model::{CheckState, Mergeable, PullRequest, Queue, ReviewThread, Time};
use crate::notify::{Notice, Notifier, Sent};
use crate::pass::{Item, plan};

const T: Time = 1_800_000_000;
const LATER: Time = T + 7200;
const GOLDEN: &str = "src/testdata/adapters_golden.txt";

/// A configuration shaped like a production one: a GitHub App discovering its installations,
/// a Gitea forge whose repository queues through `gitea-mq`, chappe and a review bot.
const PRODUCTION: &str = r#"
label = "lineworker: needs a person"
review_bots = ["review-bot"]
state = "checks"

[[forge]]
name = "github"
kind = "github"
app = { app_id = 1, private_key_file = "/etc/lineworker/app.pem" }
discover = "installations"

[[forge]]
name = "home"
kind = "gitea"
url = "https://gitea.example.com"
token_file = "/etc/lineworker/gitea-token"

[[repository]]
name = "acme/infra"
forge = "home"
merge_queue = "gitea-mq"
review_marker = "<!-- code-review: done -->"

[chappe]
url = "https://chappe.example.com"
token_file = "/etc/lineworker/chappe-token"
wait_secs = 600
"#;

struct Repo(Snapshot);

impl Forge for Repo {
    fn snapshot(&self, _repo: &str) -> Result<Snapshot, String> {
        Ok(self.0.clone())
    }
}

/// A notifier that knows a working session on every branch under `session/`.
struct Sessions;

impl Notifier for Sessions {
    fn working_session(&self, _project: &str, branch: &str) -> Result<Option<String>, String> {
        Ok(branch
            .strip_prefix("session/")
            .map(|b| format!("handle-{b}")))
    }

    fn notice(&self, _notice: &Notice) -> Result<Sent, String> {
        Ok(Sent::Session)
    }
}

/// Pull requests of every kind the adapters touch, all stuck since `T`.
fn pulls(repo: &str) -> Vec<PullRequest> {
    let base = |number: u64, branch: &str| {
        let mut pr = pull(T);
        pr.number = number;
        pr.title = format!("feat: change {number}");
        pr.url = format!("https://forge.example.com/{repo}/pulls/{number}");
        pr.head = format!("head{number}000000");
        pr.head_branch = branch.into();
        pr.head_repo = Some(repo.into());
        pr.queue = Queue::NotQueued;
        pr
    };
    // The author's review marker, for a repository that asks for one.
    let reviewed = |mut pr: PullRequest| {
        pr.author_comments = vec![(T + 10, "<!-- code-review: done -->".into())];
        pr.last_author_comment_at = Some(T + 10);
        pr
    };
    let green = reviewed(base(1, "feat/one"));
    let green_told = reviewed(base(2, "session/two"));
    let mut threads = base(3, "feat/three");
    threads.review_threads = vec![ReviewThread {
        author: "review-bot".into(),
        resolved: false,
        created_at: Some(T),
        ..Default::default()
    }];
    let mut red = base(4, "feat/four");
    red.checks = vec![check("ci", CheckState::Failure, Some(T + 60))];
    let mut conflict = base(5, "session/five");
    conflict.mergeable = Mergeable::Conflict;
    let mut fork = base(6, "feat/six");
    fork.head_repo = Some("someone/fork".into());
    fork.mergeable = Mergeable::Conflict;
    vec![green, green_told, threads, red, conflict, fork]
}

/// The decisions and plan of one repository, as text.
fn rendered(repo: &str, config: &Config, notifier: Option<&dyn Notifier>) -> String {
    let forge = Repo(Snapshot {
        repo: repo.into(),
        default_branch: "main".into(),
        pulls: pulls(repo),
        main: MainInput::default(),
        can_queue: true,
        warnings: vec![],
    });
    let planned = plan(&forge, notifier, repo, LATER, config, true).unwrap();
    let mut out = format!("== {repo}\n{}\n", planned.report);
    for item in &planned.items {
        match item {
            Item::Pull { pr, writes } => {
                out.push_str(&format!("-- #{}\n{writes:#?}\n", pr.number));
            }
            other => out.push_str(&format!("{other:#?}\n")),
        }
    }
    out
}

#[test]
fn a_production_like_configuration_keeps_its_decisions_and_plans() {
    let file = File::parse(PRODUCTION).unwrap();
    let github = file.for_repository_on("acme/shop", "github");
    let gitea = file.for_repository("acme/infra");
    // The adapter settings the plans below depend on.
    for config in [&github, &gitea] {
        assert!(config.queue_enabled);
        assert_eq!(config.queue_label, None);
        assert_eq!(config.rules.review_bots, ["review-bot"]);
        assert_eq!(config.label, "lineworker: needs a person");
        assert_eq!(config.merge_method, "squash");
        assert_eq!(config.author_wait_secs, 600);
    }
    assert_eq!(
        github.notify.as_ref().map(|n| n.project.as_str()),
        Some("shop")
    );
    assert_eq!(
        gitea.notify.as_ref().map(|n| n.project.as_str()),
        Some("infra")
    );
    assert_eq!(github.rules.review_marker, None);
    assert_eq!(
        gitea.rules.review_marker.as_deref(),
        Some("<!-- code-review: done -->")
    );
    let actual = format!(
        "{}{}",
        rendered("acme/shop", &github, Some(&Sessions)),
        rendered("acme/infra", &gitea, Some(&Sessions)),
    );
    if std::env::var_os("LINEWORKER_BLESS").is_some() {
        std::fs::write(GOLDEN, &actual).unwrap();
    }
    // A checkout may turn line ends into CRLF (Windows).
    let golden = include_str!("testdata/adapters_golden.txt").replace("\r\n", "\n");
    assert!(
        actual == golden,
        "the plans changed; review and rerun with LINEWORKER_BLESS=1:\n{actual}"
    );
}

/// The names of the optional tools, as they would appear in a plan or a claim.
const NICHE: [&str; 5] = ["chappe", "gitea-mq", "kilo", "agent-lock", "review-bot"];

#[test]
fn a_configuration_with_nothing_set_reaches_none_of_the_optional_tools() {
    let file = File::parse("").unwrap();
    for (repo, config) in [
        ("acme/shop", file.for_repository_on("acme/shop", "github")),
        ("acme/infra", file.for_repository_on("acme/infra", "gitea")),
    ] {
        assert_eq!(config.notify, None, "{repo}");
        assert!(config.rules.review_bots.is_empty(), "{repo}");
        let out = rendered(repo, &config, None).to_lowercase();
        for name in NICHE {
            assert!(!out.contains(name), "{repo} mentions {name}:\n{out}");
        }
        // Without a review bot named, an unresolved bot thread is no class of its own.
        assert!(!out.contains("unresolved review threads"), "{out}");
    }
    // No queue on Gitea unless one is named; on GitHub only the forge's own auto-merge, which
    // the repository itself has to allow.
    assert!(!file.for_repository_on("acme/infra", "gitea").queue_enabled);
}

/// A notifier that can hold a branch but is not chappe (a webhook, say).
struct Holder;

impl Notifier for Holder {
    fn working_session(&self, _: &str, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn notice(&self, _: &Notice) -> Result<Sent, String> {
        Ok(Sent::Owner)
    }

    fn hold(&self, _: &str, _: &str, _: &str, _: &str) -> Result<String, String> {
        Ok("held-1".into())
    }

    fn leave(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Default)]
struct Comments(std::cell::RefCell<Vec<String>>);

impl crate::act::Writer for Comments {
    fn write(&self, _repo: &str, write: &crate::act::Write) -> Result<(), String> {
        if let crate::act::Write::Comment { body, .. } = write {
            self.0.borrow_mut().push(body.clone());
        }
        Ok(())
    }

    fn can_rerun(&self) -> bool {
        false
    }
}

#[test]
fn only_chappe_makes_a_claim_an_agent_lock() {
    let forge = Comments::default();
    let target = Target {
        repo: "acme/shop".into(),
        number: 7,
        branch: "fix/login".into(),
        agent: "lineworker@ci".into(),
        project: Some("acme/shop".into()),
    };
    let held = claim(&forge, Some(&Holder), target, T).unwrap();
    release(&forge, Some(&Holder), held, "done", T + 60).unwrap();
    let comments = forge.0.borrow();
    assert!(
        comments[0].starts_with("<!-- lineworker: claimed -->\n"),
        "{comments:?}"
    );
    assert!(
        comments[1].starts_with("<!-- lineworker: released -->\n"),
        "{comments:?}"
    );
}
