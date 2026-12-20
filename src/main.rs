use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use lineworker::act::Writer;
use lineworker::app::{AppTokens, RsaSigner};
use lineworker::app_http::UreqApp;
use lineworker::chappe::{Chappe, Ureq, read_file, read_token};
use lineworker::config::{File, ForgeKind, ForgeSection};
use lineworker::decide::Config;
use lineworker::discover::{Lister, Target};
use lineworker::forge::Forge;
use lineworker::gitea::Gitea;
use lineworker::github::GitHub;
use lineworker::serve::Flags;
use std::collections::HashMap;

const USAGE: &str = "usage: lineworker scan (--github | --gitea) OWNER/REPO [--config FILE]
       lineworker run --config FILE [--apply] [--metrics-file PATH]
       lineworker serve --config FILE [--apply] [--interval 5m] [--listen ADDR] [--allow-remote]
       lineworker repair-job (fetch | model | commands | finish)
       lineworker [--version | --help]

scan    What lineworker would do about each open pull request of a repository: which are
        stuck, why and for how long, and what it would do. It changes nothing.
        The token is read from GITHUB_TOKEN or GH_TOKEN; without one only public
        repositories can be read (60 requests an hour). GITHUB_API_URL sets another API.
        With --gitea the server is GITEA_URL (for example https://gitea.example.com) and the
        token GITEA_TOKEN. --config reads a TOML file with settings per repository
        (see docs/design.md).

run     For every repository of the configuration: the report of scan, then what lineworker
        would write (queue a green pull request, rerun an infrastructure failure once, repair
        a conflict in files a repository's [repository.repair] regenerates, hand the rest to
        a person with one label and one comment). With --apply it writes it.
        It never merges, approves, resolves a review thread or force-pushes.
        With [github.app] in the configuration lineworker acts as that GitHub App on every
        owner it is installed on (and skips a repository where it is not) instead of using
        GITHUB_TOKEN; the key is read from the section's private_key_file.
        With a [chappe] section in the configuration it first asks chappe who works on
        the pull request's branch, tells a working session and waits (see docs/design.md);
        the token is read from the section's token_file. Without --apply nothing is
        written, to the forge or to chappe. --metrics-file writes the metrics of the run in
        Prometheus text format (for node-exporter's textfile collector) after it.

serve   The same pass every --interval (default 5m; the configuration is read again each
        time) and, on --listen (default 127.0.0.1:9464), /metrics (Prometheus), /healthz and
        a page. A non-loopback address needs --allow-remote: the page has no authentication
        of its own. See docs/adr/0002-observability-and-serve-mode.md.

repair-job  One stage of a repair inside a Kubernetes Job that lineworker started; the task is
        read from LINEWORKER_TASK. Not for use by hand (see docs/design.md, \"An isolated
        runner\").";

/// A forge lineworker reads from and writes to.
trait Adapter: Forge + Writer {}
impl<T: Forge + Writer> Adapter for T {}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["--version" | "-V"] => {
            println!("lineworker {}", lineworker::version());
            ExitCode::SUCCESS
        }
        [] | ["--help" | "-h"] => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        [command @ ("run" | "serve"), "--config", path, rest @ ..] => {
            let flags = Flags::parse(rest).and_then(|f| {
                let serve_only = f.interval.is_some() || f.listen.is_some() || f.allow_remote;
                if *command == "run" && serve_only {
                    Err("--interval, --listen and --allow-remote belong to serve".to_string())
                } else if *command == "serve" && f.metrics_file.is_some() {
                    Err("--metrics-file belongs to run (serve has /metrics)".to_string())
                } else {
                    Ok(f)
                }
            });
            match flags {
                Ok(f) if *command == "run" => run(path, &f),
                Ok(f) => serve(path, &f),
                Err(e) => {
                    eprintln!("lineworker: {e}\n\n{USAGE}");
                    ExitCode::from(2)
                }
            }
        }
        ["repair-job", stage] => match lineworker::repair_stage::main(stage) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("lineworker repair-job: {e}");
                ExitCode::from(1)
            }
        },
        ["scan", forge, repo, rest @ ..] if matches!(*forge, "--github" | "--gitea") => {
            let setup = (|| {
                let config = match rest {
                    [] => File::default(),
                    ["--config", path] => {
                        let text = std::fs::read_to_string(path)
                            .map_err(|e| format!("cannot read {path}: {e}"))?;
                        let file = File::parse(&text)?;
                        if !file.names(repo) {
                            eprintln!(
                                "lineworker: {path} says nothing about {repo}; using the defaults"
                            );
                        }
                        file
                    }
                    _ => return Err(format!("unknown arguments {rest:?}\n\n{USAGE}")),
                };
                let forge = adapter(
                    if *forge == "--github" {
                        ForgeKind::GitHub
                    } else {
                        ForgeKind::Gitea
                    },
                    &config,
                    repo,
                    &forge[2..],
                )?;
                Ok((forge, config.for_repository(repo)))
            })();
            match setup {
                Ok((forge, config)) => scan(repo, forge, &config),
                Err(e) => {
                    eprintln!("lineworker: {e}");
                    ExitCode::from(2)
                }
            }
        }
        _ => {
            eprintln!("lineworker: unknown arguments {args:?}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// The GitHub App of the configuration: its tokens per installation.
type App = AppTokens<UreqApp, RsaSigner>;

/// Reads the app's key and sets up its tokens.
fn app_from(section: &lineworker::config::AppSection, url: Option<&str>) -> Result<App, String> {
    let pem = std::fs::read_to_string(&section.private_key_file).map_err(|e| {
        format!(
            "cannot read the app's key {}: {e}",
            section.private_key_file
        )
    })?;
    let api = url
        .map(str::to_string)
        .or_else(|| std::env::var("GITHUB_API_URL").ok())
        .unwrap_or_else(|| "https://api.github.com".into());
    Ok(AppTokens::new(
        section.app_id,
        UreqApp::new(&api),
        RsaSigner::from_pem(&pem)?,
    ))
}

/// The adapter of a repository; `None` when the GitHub App is not installed there. `legacy_app`
/// is the app of `[github.app]`, `apps` those of `[[forge]]` sections by lowercase name.
fn adapter_for(
    file: &File,
    repo: &Target,
    legacy_app: Option<&App>,
    apps: &HashMap<String, App>,
) -> Result<Option<Box<dyn Adapter>>, String> {
    let (kind, section) = file
        .resolve(&repo.forge)
        .ok_or_else(|| format!("unknown forge {:?}", repo.forge))?;
    let Some(section) = section else {
        // The default GitHub or Gitea of the environment.
        return match (kind, legacy_app) {
            (ForgeKind::GitHub, Some(app)) => with_app(app, None, &repo.name),
            _ => adapter(kind, file, &repo.name, &repo.forge).map(Some),
        };
    };
    match kind {
        ForgeKind::GitHub => {
            let api = section
                .url
                .clone()
                .or_else(|| std::env::var("GITHUB_API_URL").ok());
            if let Some(app) = apps.get(&section.name.trim().to_ascii_lowercase()) {
                return with_app(app, api.as_deref(), &repo.name);
            }
            let token = match &section.token_file {
                Some(path) => Some(read_token(path)?),
                None => std::env::var("GITHUB_TOKEN")
                    .ok()
                    .or_else(|| std::env::var("GH_TOKEN").ok()),
            };
            Ok(Some(Box::new(
                GitHub::new(api.as_deref(), token).with_account(section.account.clone()),
            )))
        }
        ForgeKind::Gitea => {
            let url = match &section.url {
                Some(url) => url.clone(),
                None => std::env::var("GITEA_URL").map_err(|_| {
                    format!(
                        "the forge {:?} has no url and GITEA_URL is not set",
                        section.name
                    )
                })?,
            };
            let token = match &section.token_file {
                Some(path) => Some(read_token(path)?),
                None => std::env::var("GITEA_TOKEN").ok(),
            };
            Ok(Some(Box::new(
                Gitea::new(&url, token)
                    .with_account(section.account.clone())
                    .with_gitea_mq(gitea_mq(file, &repo.name, &repo.forge)),
            )))
        }
    }
}

/// The GitHub App that serves `repo`, if any (as [`adapter_for`] picks it).
fn app_of<'a>(
    file: &File,
    repo: &Target,
    legacy_app: Option<&'a App>,
    apps: &'a HashMap<String, App>,
) -> Option<&'a App> {
    match file.resolve(&repo.forge)? {
        (ForgeKind::GitHub, None) => legacy_app,
        (ForgeKind::GitHub, Some(section)) => apps.get(&section.name.trim().to_ascii_lowercase()),
        _ => None,
    }
}

/// The lister of a forge section's owners.
fn lister_for(
    section: &ForgeSection,
    apps: &HashMap<String, App>,
) -> Result<Box<dyn Lister>, String> {
    if section.app.is_some() {
        let app = apps
            .get(&section.name.trim().to_ascii_lowercase())
            .ok_or("the app is not set up")?;
        let api = section
            .url
            .clone()
            .or_else(|| std::env::var("GITHUB_API_URL").ok());
        let list = app
            .installed(now())?
            .into_iter()
            .map(|auth| GitHub::new(api.as_deref(), Some(auth.token)))
            .collect();
        return Ok(Box::new(lineworker::discover_http::Installations(list)));
    }
    let from_file = |env: &[&str]| -> Result<Option<String>, String> {
        match &section.token_file {
            Some(path) => read_token(path).map(Some),
            None => Ok(env.iter().find_map(|v| std::env::var(v).ok())),
        }
    };
    Ok(match section.kind {
        ForgeKind::GitHub => {
            let api = section
                .url
                .clone()
                .or_else(|| std::env::var("GITHUB_API_URL").ok());
            Box::new(GitHub::new(
                api.as_deref(),
                from_file(&["GITHUB_TOKEN", "GH_TOKEN"])?,
            ))
        }
        ForgeKind::Gitea => {
            let url = match &section.url {
                Some(url) => url.clone(),
                None => {
                    std::env::var("GITEA_URL").map_err(|_| "no url and GITEA_URL is not set")?
                }
            };
            Box::new(Gitea::new(&url, from_file(&["GITEA_TOKEN"])?))
        }
    })
}

/// A GitHub adapter that signs in as the app installed on `repo`.
fn with_app(app: &App, api: Option<&str>, repo: &str) -> Result<Option<Box<dyn Adapter>>, String> {
    let env_api = std::env::var("GITHUB_API_URL").ok();
    let api = api.or(env_api.as_deref());
    Ok(app.for_repo(repo.trim(), now())?.map(|auth| {
        Box::new(GitHub::new(api, Some(auth.token)).with_login(auth.login)) as Box<dyn Adapter>
    }))
}

/// Whether `repo`, on the forge named `forge`, is configured with `merge_queue = "gitea-mq"`.
fn gitea_mq(file: &File, repo: &str, forge: &str) -> bool {
    file.for_repository_on(repo, forge).queue_enabled
}

fn adapter(
    kind: ForgeKind,
    file: &File,
    repo: &str,
    forge: &str,
) -> Result<Box<dyn Adapter>, String> {
    Ok(match kind {
        ForgeKind::GitHub => {
            let token = std::env::var("GITHUB_TOKEN")
                .ok()
                .or_else(|| std::env::var("GH_TOKEN").ok());
            let api = std::env::var("GITHUB_API_URL").ok();
            let account = file.github.as_ref().and_then(|g| g.account.clone());
            Box::new(GitHub::new(api.as_deref(), token).with_account(account))
        }
        ForgeKind::Gitea => {
            let url =
                std::env::var("GITEA_URL").map_err(|_| "Gitea needs GITEA_URL".to_string())?;
            let account = file.gitea.as_ref().and_then(|g| g.account.clone());
            Box::new(
                Gitea::new(&url, std::env::var("GITEA_TOKEN").ok())
                    .with_account(account)
                    .with_gitea_mq(gitea_mq(file, repo, forge)),
            )
        }
    })
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// What a pass over every repository came to.
struct Pass {
    failed: usize,
    errors: Vec<String>,
    started_at: i64,
    repositories: usize,
    cache_on: bool,
    fail_on_error: bool,
}

/// One pass over every repository of the configuration; `Err` when the configuration or the
/// setup is unusable (already printed).
fn pass(path: &str, apply: bool) -> Result<Pass, ()> {
    let file = match std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {path}: {e}"))
        .and_then(|text| File::parse(&text))
    {
        Ok(file) => file,
        Err(e) => {
            eprintln!("lineworker: {e}");
            return Err(());
        }
    };
    if file.repositories.is_empty()
        && !file
            .forges
            .iter()
            .any(|f| !f.owners.is_empty() || f.discover.is_some())
    {
        eprintln!("lineworker: {path} names no repository and no forge with owners");
        return Err(());
    }
    // The notifier is `none` without a [chappe] section.
    let chappe = match &file.chappe {
        None => None,
        Some(c) => match read_token(&c.token_file) {
            Ok(token) => Some(Chappe::with_slot(
                Ureq::new(&c.url, token),
                lineworker::chappe::process_slot(),
                &format!("{}\n{}", c.url, c.token_file),
            )),
            Err(e) => {
                eprintln!("lineworker: chappe: {e}");
                return Err(());
            }
        },
    };
    let hook = match &file.webhook {
        None => None,
        Some(w) => match read_file(&w.url_file, "URL") {
            Ok(url) => Some(lineworker::webhook::Webhook::new(
                lineworker::webhook::UreqPost::new(&url),
            )),
            Err(e) => {
                eprintln!("lineworker: webhook: {e}");
                return Err(());
            }
        },
    };
    let counted_chappe = chappe.as_ref().map(|c| lineworker::notify::Counted {
        inner: c,
        name: "chappe",
    });
    let counted_hook = hook.as_ref().map(|h| lineworker::notify::Counted {
        inner: h,
        name: "webhook",
    });
    let notifier = counted_chappe
        .as_ref()
        .map(|c| c as &dyn lineworker::notify::Notifier)
        .or(counted_hook
            .as_ref()
            .map(|h| h as &dyn lineworker::notify::Notifier));
    // A GitHub App wins over GITHUB_TOKEN when both are configured.
    let app = match file
        .github
        .as_ref()
        .and_then(|g| g.app.as_ref())
        .map(|a| app_from(a, None))
    {
        None => None,
        Some(Ok(app)) => Some(app),
        Some(Err(e)) => {
            eprintln!("lineworker: github app: {e}");
            return Err(());
        }
    };
    // The apps of [[forge]] sections.
    let mut apps = HashMap::new();
    for section in &file.forges {
        if let Some(section_app) = &section.app {
            match app_from(section_app, section.url.as_deref()) {
                Ok(a) => {
                    apps.insert(section.name.trim().to_ascii_lowercase(), a);
                }
                Err(e) => {
                    eprintln!("lineworker: forge {}: github app: {e}", section.name);
                    return Err(());
                }
            }
        }
    }
    let (targets, listing_errors) = lineworker::discover::targets(&file, &|s| lister_for(s, &apps));
    for e in &listing_errors {
        eprintln!("lineworker: {e}");
    }
    if file.state.as_deref() == Some("checks") {
        lineworker::github_checks::enable();
    }
    if let Some(cache) = &file.cache_file {
        lineworker::cache::install(cache);
    }
    // Only in a cluster: a repository that names a Job fails closed elsewhere.
    let kube = lineworker::kube_http::InCluster::from_env().ok();
    let mut failed = listing_errors.len();
    let started_at = now();
    let mut errors: Vec<String> = listing_errors.clone();
    lineworker::stats::global().set_config(lineworker::stats::config_rows(&file));
    // The state store: the limit of model repairs across repositories counts in it.
    let model = file.model.as_ref();
    let store: Box<dyn lineworker::store::Store> = match model.and_then(|m| m.store_file.as_ref()) {
        // A record that fails holds the model repairs of the rest of the pass.
        Some(path) => Box::new(lineworker::store::Latched::new(
            lineworker::store::FileStore::new(path),
        )),
        None => Box::new(lineworker::store::NoStore),
    };
    // The model repairs logged before this process, for the stats page (read once).
    if !lineworker::stats::global().repairs_loaded() {
        let logged = lineworker::repair_log::parse_lines(&store.repairs().unwrap_or_default());
        lineworker::stats::global().load_repairs(logged);
    }
    lineworker::stats::global().set_repair_limit(model.and_then(|m| m.repairs_per_day));
    lineworker::stats::global().set_spend_limits(
        model.and_then(|m| m.tokens_per_day),
        model.and_then(|m| m.cost_usd_per_day),
    );
    // A store that cannot be read or written holds every model repair: said once per pass.
    if model.is_some_and(|m| m.repairs_per_day.is_some())
        && let Err(e) = store.ready()
    {
        let e = format!("no model repair starts: {e}");
        eprintln!("lineworker: {e}");
        errors.push(e);
        failed += 1;
    }
    // (forge, owner) pairs that answered 401: the owner's other repositories use the same
    // credential and are not asked again in this pass.
    let mut rejected: std::collections::BTreeSet<(String, String)> = Default::default();
    for repo in &targets {
        let owner = (
            repo.forge.clone(),
            repo.name
                .split('/')
                .next()
                .unwrap_or_default()
                .to_lowercase(),
        );
        if rejected.contains(&owner) {
            lineworker::stats::global().repo_failed(
                &repo.name,
                "skipped: the token of its owner was rejected in this pass",
                now(),
            );
            continue;
        }
        let config = file.for_repository_on(&repo.name, &repo.forge);
        let a = match adapter_for(&file, repo, app.as_ref(), &apps) {
            Ok(Some(a)) => a,
            Ok(None) => {
                eprintln!(
                    "lineworker: {}: the GitHub App is not installed here; skipped",
                    repo.name
                );
                continue;
            }
            Err(e) => {
                eprintln!("lineworker: {}: {e}", repo.name);
                lineworker::stats::global().repo_failed(&repo.name, &e, now());
                errors.push(format!("{}: {e}", repo.name));
                failed += 1;
                continue;
            }
        };
        let repair = file.repair_for_on(repo.name.trim(), &repo.forge);
        // A repair in a Kubernetes Job: the cluster's API, and the repository's GitHub App to
        // mint its read token.
        let sleep = |d: std::time::Duration| std::thread::sleep(d);
        let clock = now;
        let jobs = kube.as_ref().map(|api| lineworker::repair_job_run::Jobs {
            api,
            tokens: app_of(&file, repo, app.as_ref(), &apps)
                .map(|a| a as &dyn lineworker::app::ReadTokens),
            sleep: &sleep,
            clock: &clock,
        });
        let claude = file
            .model
            .clone()
            .map(|section| lineworker::model_run::LocalClaude {
                section,
                program: "claude".into(),
            });
        let executor = lineworker::executor::InProcess {
            writer: a.as_ref(),
            notifier,
            reported: lineworker::store::reported(),
            workspaces: Some(&lineworker::workspace::LocalGits),
            runner: claude
                .as_ref()
                .map(|c| c as &dyn lineworker::model_run::ModelRunner),
            jobs: jobs.as_ref(),
        };
        let result = lineworker::pass::run_with(
            a.as_ref(),
            &executor,
            notifier,
            store.as_ref(),
            apply,
            repo.name.trim(),
            now(),
            &config,
            repair.as_ref(),
        );
        let pass_ok = result.is_ok();
        match result {
            Ok(outcome) => {
                print!("{}", outcome.report);
                if outcome.failures > 0 {
                    eprintln!(
                        "lineworker: {}: {} write(s) or notice(s) failed",
                        repo.name, outcome.failures
                    );
                    errors.push(format!(
                        "{}: {} write(s) or notice(s) failed",
                        repo.name, outcome.failures
                    ));
                    failed += 1;
                }
            }
            Err(e) => {
                eprintln!("lineworker: {}: {e}", repo.name);
                lineworker::stats::global().repo_failed(&repo.name, &e, now());
                errors.push(format!("{}: {e}", repo.name));
                failed += 1;
                if lineworker::forge::token_rejected(&e) && rejected.insert(owner.clone()) {
                    errors.push(format!(
                        "forge {}, owner {}: the token was rejected (HTTP 401); the owner's other repositories are skipped in this pass",
                        owner.0, owner.1
                    ));
                }
            }
        }
        // The review step: opt-in, one advisory comment per head, after the repair.
        if pass_ok && file.review_for(repo.name.trim()) {
            let reviewed = match (&repair, &claude) {
                (Some(repair), Some(claude)) => lineworker::review::pass(
                    a.as_ref(),
                    a.as_ref(),
                    &lineworker::workspace::LocalGits,
                    claude,
                    store.as_ref(),
                    repo.name.trim(),
                    now(),
                    &config,
                    repair,
                    jobs.as_ref(),
                    apply,
                    file.review_inline_for(repo.name.trim()),
                ),
                _ => Err("review = true, but its repair section or [model] is not usable".into()),
            };
            match reviewed {
                Ok(outcome) => {
                    print!("{}", outcome.report);
                    if outcome.failures > 0 {
                        let e =
                            format!("{}: {} review write(s) failed", repo.name, outcome.failures);
                        eprintln!("lineworker: {e}");
                        errors.push(e);
                        failed += 1;
                    }
                }
                Err(e) => {
                    eprintln!("lineworker: {}: {e}", repo.name);
                    errors.push(format!("{}: {e}", repo.name));
                    failed += 1;
                }
            }
        }
    }
    if let Some(Err(e)) = lineworker::cache::global().map(|c| c.save()) {
        eprintln!("lineworker: {e}");
    }
    let digest_every = match (&file.chappe, &file.webhook) {
        (Some(c), _) => Some(lineworker::owner_digest::period(
            c.digest_secs,
            lineworker::owner_digest::CHAPPE_PERIOD,
        )),
        (_, Some(w)) => Some(lineworker::owner_digest::period(w.digest_secs, 3_600)),
        _ => None,
    };
    if let Some(every) = digest_every {
        // The first digest comes a period after the start; a failed post is tried again next pass.
        static LAST: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
        let at = now();
        let last = LAST.load(std::sync::atomic::Ordering::Relaxed);
        if last == 0 {
            LAST.store(at, std::sync::atomic::Ordering::Relaxed);
        } else if lineworker::owner_digest::due(every, last, at) {
            let mut entries = lineworker::owner_digest::snapshot();
            if file.chappe.is_some() {
                // chappe holds 500 characters: send what fits, the rest stays pending.
                entries = lineworker::owner_digest::fit(entries, 500);
            }
            if !entries.is_empty() {
                let text = lineworker::owner_digest::render(entries.clone());
                let sent = match (&chappe, &hook) {
                    (Some(c), _) => lineworker::config::digest_project(&file.repositories)
                        .ok_or_else(|| "no repository without `*` names the project".to_string())
                        .and_then(|project| c.digest(&project, &text))
                        .map_err(|e| format!("chappe digest: {e}")),
                    (_, Some(h)) => h.digest(&text).map_err(|e| format!("webhook digest: {e}")),
                    _ => Ok(()),
                };
                match sent {
                    Ok(()) => {
                        lineworker::owner_digest::acknowledge(&entries);
                        LAST.store(at, std::sync::atomic::Ordering::Relaxed);
                    }
                    Err(e) => {
                        // chappe's once-per-20-hours limit: wait a period before the next try.
                        if lineworker::owner_digest::rate_limited(&e) {
                            LAST.store(at, std::sync::atomic::Ordering::Relaxed);
                        }
                        eprintln!("lineworker: {e}");
                    }
                }
            }
        }
    }
    Ok(Pass {
        failed,
        errors,
        started_at,
        repositories: targets.len() + listing_errors.len(),
        cache_on: file.cache_file.is_some(),
        fail_on_error: file.fail_on_repository_error.unwrap_or(true),
    })
}

/// Prints the summary of a pass, records it in the metrics and says whether it failed.
fn finish(p: &Pass, seconds: f64) -> bool {
    if let Some(line) = lineworker::exit::summary(p.failed, p.repositories) {
        eprintln!("lineworker: {line}");
    }
    eprintln!(
        "lineworker: {}",
        lineworker::metrics::process_summary(p.cache_on)
    );
    lineworker::metrics::pass_finished(p.failed == 0, seconds, p.failed, now());
    lineworker::metrics::publish_pull_requests();
    {
        let mut stats = lineworker::stats::global();
        stats.pass(lineworker::stats::PassRecord {
            at: p.started_at,
            seconds,
            repositories: p.repositories,
            failed: p.failed,
            errors: p.errors.clone(),
        });
        // A repository that was not read or failed in this pass (removed from the
        // configuration) leaves the page, as it leaves the metrics.
        stats.finish_pass(p.started_at);
    }
    lineworker::exit::fails(p.failed, p.fail_on_error)
}

/// `lineworker run`: one pass.
fn run(path: &str, flags: &Flags) -> ExitCode {
    lineworker::metrics::build_info(lineworker::version(), "run");
    lineworker::stats::global().started = now();
    let started = std::time::Instant::now();
    lineworker::serve::pass_started(now());
    let Ok(p) = pass(path, flags.apply) else {
        return ExitCode::from(2);
    };
    let failed = finish(&p, started.elapsed().as_secs_f64());
    if let Some(file) = &flags.metrics_file
        && let Err(e) = lineworker::serve::write_metrics_file(file, &lineworker::metrics::render())
    {
        eprintln!("lineworker: {e}");
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// `lineworker serve`: the same pass on a timer, and `/metrics`, `/healthz` and `/` over HTTP.
fn serve(path: &str, flags: &Flags) -> ExitCode {
    let setup = (|| {
        let interval = lineworker::serve::parse_interval(
            flags
                .interval
                .as_deref()
                .unwrap_or(lineworker::serve::DEFAULT_INTERVAL),
        )?;
        let addr = lineworker::serve::check_listen(
            flags
                .listen
                .as_deref()
                .unwrap_or(lineworker::serve::DEFAULT_LISTEN),
            flags.allow_remote,
        )?;
        let listener = std::net::TcpListener::bind(addr)
            .map_err(|e| format!("cannot listen on {addr}: {e}"))?;
        Ok::<_, String>((interval, addr, listener))
    })();
    let (interval, addr, listener) = match setup {
        Ok(s) => s,
        Err(e) => {
            eprintln!("lineworker: {e}");
            return ExitCode::from(2);
        }
    };
    lineworker::metrics::build_info(lineworker::version(), "serve");
    lineworker::stats::global().started = now();
    eprintln!(
        "lineworker: serving on http://{addr} every {} s",
        interval.as_secs()
    );
    std::thread::spawn(move || {
        lineworker::http::serve(
            listener,
            std::sync::Arc::new(move |p: &str| lineworker::serve::route(p, now(), interval)),
        )
    });
    let mut first = true;
    loop {
        let started = std::time::Instant::now();
        lineworker::serve::pass_started(now());
        match pass(path, flags.apply) {
            Ok(p) => {
                finish(&p, started.elapsed().as_secs_f64());
            }
            // A bad configuration at start is fatal; later (the file is read every pass) it is a
            // failed pass, and the server keeps the last good picture until it is fixed.
            Err(()) if first => return ExitCode::from(2),
            Err(()) => lineworker::metrics::pass_setup_failed(started.elapsed().as_secs_f64()),
        }
        first = false;
        std::thread::sleep(interval);
    }
}

fn scan(repo: &str, forge: Box<dyn Adapter>, config: &Config) -> ExitCode {
    match lineworker::scan::run(forge.as_ref(), repo, now(), config) {
        Ok(report) => {
            print!("{report}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("lineworker: {e}");
            ExitCode::FAILURE
        }
    }
}
