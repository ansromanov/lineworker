//! The parts of the stats page that answer what the owner opens it for (issue #140): which pull
//! requests are stuck now, and each distinct problem once instead of on every pass. Everything
//! here is a pure function of what the passes already recorded in [`crate::stats::Stats`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as FmtWrite;

use crate::act::{Write, describe};
use crate::executor::{Done, Refused};
use crate::model::Time;
use crate::notify::{Sent, To};
use crate::stats::{
    ActionRecord, OwnerRow, PassRecord, PullRow, RepoStatus, esc, safe_link, short,
};
use crate::time::{human, utc};

/// Renders the live owner-stage snapshot. The caller supplies only rows from the last successful
/// pass, so a resolved or moved pull request disappears with that pass.
pub fn owner_section(owners: &[OwnerRow], now: Time) -> String {
    let mut out = String::from("<h2>Needs owner</h2>");
    if owners.is_empty() {
        out.push_str("<p class=\"none\">nothing needs you</p>");
        return out;
    }
    out.push_str(
        "<table><thead><tr><th>pull request</th><th>title</th><th>class</th><th>why</th><th>waiting</th><th>link</th></tr></thead><tbody>",
    );
    for owner in owners {
        let _ = write!(
            out,
            "<tr><td>{}#{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>",
            esc(&owner.repo),
            owner.number,
            esc(&owner.title),
            esc(&owner.class),
            esc(&owner.reason),
            esc(&human(now.saturating_sub(owner.since)))
        );
        if let Some(url) = safe_link(&owner.url) {
            let _ = write!(out, "<a href=\"{}\">open</a>", esc(url));
        } else {
            out.push_str("unavailable");
        }
        out.push_str("</td></tr>");
    }
    out.push_str("</tbody></table>");
    out
}

/// One distinct error of the passes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The text as it was last seen.
    pub text: String,
    pub first: Time,
    pub last: Time,
    /// The passes it was seen in.
    pub passes: usize,
    /// The repositories that had this error in the pass it was last seen in, when the error is the
    /// same for many of them (a rejected token, a forge that is down).
    pub repos: BTreeSet<String>,
}

/// How many passes a server error (5xx) must be seen in before it is a problem:
/// one failed request that the next pass does not repeat is not.
const TRANSIENT_PASSES: usize = 3;

/// `acme/app: GET /repos/acme/app: HTTP 401 ...` is `("acme/app", "HTTP 401 ...")`: the error of
/// one request about one repository, whose cause is what the repositories share.
fn repo_error(error: &str) -> Option<(String, String)> {
    let (repo, rest) = error.split_once(": GET /repos/")?;
    let (path, cause) = rest.split_once(": ")?;
    (path == repo && !repo.contains(' ') && cause.starts_with("HTTP "))
        .then(|| (repo.to_string(), cause.to_string()))
}

/// What makes two errors the same problem: the text with its spacing collapsed, and without the
/// count of `N write(s) or notice(s) failed`, which changes from pass to pass.
pub fn problem_key(error: &str) -> String {
    let text = error.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((_, cause)) = repo_error(&text) {
        return format!("GET /repos/*: {cause}");
    }
    const FAILED: &str = " write(s) or notice(s) failed";
    if let Some(head) = text.strip_suffix(FAILED)
        && let Some((repo, count)) = head.rsplit_once(' ')
        && !count.is_empty()
        && count.chars().all(|c| c.is_ascii_digit())
    {
        return format!("{repo}{FAILED}");
    }
    text
}

/// Adds the errors of `pass` to `problems` (each once per pass), keeping at most `max`: the ones
/// seen most recently.
pub fn track(problems: &mut BTreeMap<String, Problem>, pass: &PassRecord, max: usize) {
    let mut keys: BTreeMap<String, Vec<&String>> = BTreeMap::new();
    for e in &pass.errors {
        keys.entry(problem_key(
            &e.split_whitespace().collect::<Vec<_>>().join(" "),
        ))
        .or_default()
        .push(e);
    }
    for (key, texts) in keys {
        let p = problems.entry(key).or_insert(Problem {
            text: String::new(),
            first: pass.at,
            last: pass.at,
            passes: 0,
            repos: BTreeSet::new(),
        });
        p.repos = texts
            .iter()
            .filter_map(|t| repo_error(t).map(|(repo, _)| repo))
            .collect();
        p.text = match (p.repos.len(), texts.first().and_then(|t| repo_error(t))) {
            (n, Some((_, cause))) if n > 1 => short(
                &format!("{cause} ({n} repositories, e.g. {})", example(&p.repos)),
                300,
            ),
            _ => short(texts[0], 300),
        };
        p.last = pass.at;
        p.passes += 1;
    }
    while problems.len() > max {
        let Some(oldest) = problems
            .iter()
            .min_by_key(|(_, p)| p.last)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        problems.remove(&oldest);
    }
}

fn example(repos: &BTreeSet<String>) -> String {
    repos.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
}

/// A server error seen in few passes: the next request may well have worked.
fn transient(p: &Problem) -> bool {
    p.passes < TRANSIENT_PASSES && (p.text.starts_with("HTTP 5") || p.text.contains(": HTTP 5"))
}

/// The errors of `current` that `previous` did not have (all of them without a previous pass).
pub fn new_errors<'a>(previous: Option<&PassRecord>, current: &'a PassRecord) -> Vec<&'a str> {
    let before: BTreeSet<String> = previous
        .map(|p| p.errors.iter().map(|e| problem_key(e)).collect())
        .unwrap_or_default();
    current
        .errors
        .iter()
        .filter(|e| !before.contains(&problem_key(e)))
        .map(String::as_str)
        .collect()
}

/// A stuck pull request and the last thing lineworker did about it.
pub struct Attention<'a> {
    pub repo: &'a str,
    pub pull: &'a PullRow,
    pub last: Option<&'a ActionRecord>,
}

/// The stuck pull requests of every repository, stuck longest first (unknown age last).
pub fn needs_attention<'a>(
    repos: &'a BTreeMap<String, RepoStatus>,
    actions: &'a VecDeque<ActionRecord>,
) -> Vec<Attention<'a>> {
    let mut rows: Vec<Attention> = repos
        .iter()
        .flat_map(|(repo, r)| {
            r.pulls.iter().map(move |pull| Attention {
                repo,
                pull,
                last: actions
                    .iter()
                    .rev()
                    .find(|a| a.number == pull.number && a.repo == *repo),
            })
        })
        .collect();
    rows.sort_by_key(|a| (a.pull.since.is_none(), a.pull.since));
    rows
}

/// The cards at the top of the page: what is stuck now, how the last pass went, what lineworker
/// did in the last 24 hours and how many problems are open.
pub fn summary(
    attention: &[Attention],
    actions: &VecDeque<ActionRecord>,
    passes: &VecDeque<PassRecord>,
    problems: &BTreeMap<String, Problem>,
    now: Time,
) -> String {
    let mut classes: BTreeMap<&str, usize> = BTreeMap::new();
    for a in attention {
        *classes.entry(a.pull.class.as_str()).or_default() += 1;
    }
    let by_class = classes
        .iter()
        .map(|(c, n)| format!("{} {n}", esc(c)))
        .collect::<Vec<_>>()
        .join(", ");
    let recent = |outcome: &str| {
        actions
            .iter()
            .filter(|a| now - a.at < 86_400 && a.outcome == outcome)
            .count()
    };
    // The hand-over adds lineworker's label (the only label it adds); see `act::describe`.
    let handed = actions
        .iter()
        .filter(|a| {
            now - a.at < 86_400 && a.outcome == "did" && a.what.starts_with("add the label")
        })
        .count();
    let open_problems = problems.values().filter(|p| !transient(p)).count();
    let pass = match passes.back() {
        Some(p) if p.failed > 0 => format!(
            "<span class=\"bad\">{} ago, {} of {} failed</span>",
            esc(&human(now - p.at)),
            p.failed,
            p.repositories
        ),
        Some(p) => format!("{} ago, {:.1} s", esc(&human(now - p.at)), p.seconds),
        None => "no pass yet".into(),
    };
    let card = |label: &str, value: String, note: String| {
        format!(
            "<div class=\"card\"><div class=\"k\">{}</div><div class=\"v\">{value}</div>\
             <div class=\"n\">{note}</div></div>",
            esc(label)
        )
    };
    let stuck_value = if attention.is_empty() {
        "0".to_string()
    } else {
        format!("<span class=\"bad\">{}</span>", attention.len())
    };
    let problems_value = if open_problems == 0 {
        "0".to_string()
    } else {
        format!("<span class=\"bad\">{open_problems}</span>")
    };
    format!(
        "<div class=\"cards\">{}{}{}{}</div>",
        card("stuck now", stuck_value, by_class),
        card("last pass", pass, String::new()),
        card(
            "last 24 h (of the last 200 actions)",
            format!("{} done", recent("did")),
            format!("{} failed, {handed} handed to a person", recent("failed")),
        ),
        card("open problems", problems_value, String::new()),
    )
}

/// A plain-text digest for one reader: what is stuck now, grouped by repository and oldest first,
/// then how many things lineworker did and failed in the last 24 hours, and the open problems.
/// It is what a daily message would say, instead of one comment per event.
pub fn digest_text(
    attention: &[Attention],
    actions: &VecDeque<ActionRecord>,
    problems: &BTreeMap<String, Problem>,
    now: Time,
) -> String {
    let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = format!("lineworker digest, {}\n\n", utc(now));
    if attention.is_empty() {
        out.push_str("Nothing is stuck.\n");
    } else {
        out.push_str(&format!("{} pull request(s) stuck:\n", attention.len()));
        let mut by_repo: BTreeMap<&str, Vec<&Attention>> = BTreeMap::new();
        for a in attention {
            by_repo.entry(a.repo).or_default().push(a);
        }
        for (repo, list) in by_repo {
            out.push_str(&format!("\n{repo}\n"));
            for a in list {
                let age = a.pull.since.map(|s| human(now - s)).unwrap_or_default();
                let last = a.last.map_or("nothing done yet".to_string(), |l| {
                    format!("{} ({})", flat(&short(&l.what, 80)), l.outcome)
                });
                out.push_str(&format!(
                    "  #{} {} - {} for {age}; {last}; {}\n",
                    a.pull.number,
                    flat(&short(&a.pull.title, 60)),
                    a.pull.class,
                    a.pull.url
                ));
            }
        }
    }
    let count = |o: &str| {
        actions
            .iter()
            .filter(|a| now - a.at < 86_400 && a.outcome == o)
            .count()
    };
    out.push_str(&format!(
        "\nLast 24 h (of the actions kept): {} done, {} failed.\n",
        count("did"),
        count("failed")
    ));
    let open: Vec<&Problem> = problems.values().filter(|p| !transient(p)).collect();
    if !open.is_empty() {
        out.push_str(&format!("\n{} open problem(s):\n", open.len()));
        for p in open {
            out.push_str(&format!("  {} ({} passes)\n", flat(&p.text), p.passes));
        }
    }
    out
}

/// Who a batch of writes told. `sent` is what the notifier said about the notice, when it was
/// sent; without it (a dry run, a notice that failed) the addressee is the planned one: the
/// session the notice is for, the working session the planner found on the branch
/// (`session`), or the owner when nobody works there.
pub fn addressee(writes: &[Write], session: Option<&str>, sent: Option<Sent>) -> Option<String> {
    let to = writes.iter().find_map(|w| match w {
        Write::Notice { notice, .. } => Some(&notice.to),
        _ => None,
    })?;
    let handle = match to {
        To::Session(handle) => Some(handle.as_str()),
        To::Branch(_) => session,
    };
    Some(match (sent, handle) {
        (Some(Sent::Owner), Some(h)) if matches!(to, To::Session(_)) => {
            format!("owner: session {h} is gone")
        }
        (Some(Sent::Owner), _) | (None, None) => "owner: nobody on the branch".to_string(),
        (Some(Sent::Developers), _) => "developers: offered, nobody on the branch".to_string(),
        (Some(Sent::Dormant), _) => "its session was asked to resume".to_string(),
        (Some(Sent::Nobody), _) => "nobody: no one to deliver to".to_string(),
        (Some(Sent::AlreadyTold), _) => "nobody now: told before".to_string(),
        (Some(Sent::Session) | None, Some(h)) => format!("session {h}"),
        (Some(Sent::Session), None) => "a session on the branch".to_string(),
    })
}

/// What the notifier said about the notice of a batch that ran: its line is exactly
/// `did <the notice> (<what became of it>)`, written by [`crate::act::execute`].
pub fn sent_of(writes: &[Write], result: &Result<Done, Refused<'_>>) -> Option<Sent> {
    let (lines, _) = result.as_ref().ok()?;
    writes.iter().zip(lines).find_map(|(w, line)| {
        let Write::Notice { .. } = w else {
            return None;
        };
        [
            Sent::Session,
            Sent::Owner,
            Sent::Developers,
            Sent::Dormant,
            Sent::Nobody,
            Sent::AlreadyTold,
        ]
        .into_iter()
        .find(|s| *line == format!("did {} ({})", describe(w), s.describe()))
    })
}

/// Why a batch failed: the parts that failed without stopping the rest (their lines start with
/// `failed to `; a label left out for a configuration problem is not a failure), then the error
/// of the write that stopped the rest.
pub fn reason_of(result: &Result<Done, Refused<'_>>) -> Option<String> {
    let ((lines, _), stopped) = match result {
        Ok(done) => (done, None),
        Err(r) => (&r.done, Some(r.error.as_str())),
    };
    let failed: Vec<&str> = lines
        .iter()
        .map(String::as_str)
        .filter(|l| l.starts_with("failed to "))
        .chain(stopped)
        .collect();
    (!failed.is_empty()).then(|| failed.join("; "))
}

fn pull_link(repo: &str, number: u64, url: &str) -> String {
    let code = format!("<code>{}</code>", esc(repo));
    match (number, safe_link(url)) {
        (0, _) => code,
        (n, Some(url)) => format!("{code} <a href=\"{}\">#{n}</a>", esc(url)),
        (n, None) => format!("{code} #{n}"),
    }
}

fn bad(text: &str) -> String {
    format!("<span class=\"bad\">{}</span>", esc(text))
}

/// The rows of "Needs attention now".
pub fn attention_rows(rows: &[Attention], now: Time) -> Vec<Vec<String>> {
    rows.iter()
        .map(|a| {
            let age = a
                .pull
                .since
                .map(|s| format!("{} (since {})", human(now - s), esc(&utc(s))))
                .unwrap_or_default();
            let (last, to) = match a.last {
                None => ("none yet".to_string(), String::new()),
                Some(l) => {
                    let mut last = format!(
                        "{}: {} — {}",
                        esc(&utc(l.at)),
                        esc(&short(&l.what, 120)),
                        esc(&l.outcome)
                    );
                    if let Some(r) = &l.reason {
                        last.push_str(&format!("<br>{}", bad(&short(r, 300))));
                    }
                    (last, l.to.as_deref().map(esc).unwrap_or_default())
                }
            };
            vec![
                pull_link(a.repo, a.pull.number, &a.pull.url),
                esc(&short(&a.pull.title, 80)),
                esc(&a.pull.class),
                age,
                last,
                to,
            ]
        })
        .collect()
}

/// The rows of "Problems": the ones of the last pass first, then by when they were last seen.
pub fn problem_rows(
    problems: &BTreeMap<String, Problem>,
    last_pass: Option<Time>,
) -> Vec<Vec<String>> {
    let mut list: Vec<&Problem> = problems.values().filter(|p| !transient(p)).collect();
    list.sort_by_key(|p| (std::cmp::Reverse(p.last), std::cmp::Reverse(p.passes)));
    list.iter()
        .map(|p| {
            let now = Some(p.last) == last_pass;
            vec![
                if now { bad(&p.text) } else { esc(&p.text) },
                esc(&utc(p.first)),
                if now {
                    "in the last pass".to_string()
                } else {
                    esc(&utc(p.last))
                },
                p.passes.to_string(),
            ]
        })
        .collect()
}

/// The rows of the passes, newest first, with only the errors that were new in each.
pub fn pass_rows(passes: &VecDeque<PassRecord>) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = passes
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let previous = i.checked_sub(1).and_then(|j| passes.get(j));
            let new = new_errors(previous, p)
                .into_iter()
                .map(bad)
                .collect::<Vec<_>>()
                .join("<br>");
            vec![
                esc(&utc(p.at)),
                format!("{:.1} s", p.seconds),
                p.repositories.to_string(),
                if p.failed > 0 {
                    format!("<span class=\"bad\">{}</span>", p.failed)
                } else {
                    "0".into()
                },
                new,
            ]
        })
        .collect();
    rows.reverse();
    rows
}

#[cfg(test)]
#[path = "stats_view_test.rs"]
mod tests;
