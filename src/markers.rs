//! lineworker keeps no database. What it did is written as one hidden line at the start of
//! its comments on a pull request and read back from there:
//!
//! - `<!-- lineworker: notified head=SHA -->`: the author's working session was told about SHA;
//! - `<!-- lineworker: rerun head=SHA -->`: an infrastructure failure of SHA was rerun;
//! - `<!-- lineworker: repair from=SHA pushed=SHA -->` (`pushed=none` when nothing was
//!   pushed, then `why=unfit` when no retry on that head can help): a repair ran;
//! - `<!-- lineworker: model-repair [case=red] from=SHA pushed=SHA|none
//!   [why=unresolved|usage-limit] [until=UNIX] -->`: a repair with a model ran (of a conflict,
//!   or with `case=red` of failed checks; both count against the same limits);
//! - `<!-- lineworker: review head=SHA [findings=N] [why=failed|usage-limit] [until=UNIX] -->`:
//!   the model reviewed SHA (one advisory comment per head; `why` when it gave no review);
//! - `<!-- lineworker: handed head=SHA class=CLASS -->`: the pull request was handed to a person
//!   at SHA while it was in CLASS;
//! - `<!-- lineworker: queued head=SHA -->`: SHA was put into a label queue;
//! - `<!-- lineworker: offered head=SHA class=CLASS [to=owner|none] -->`: nobody worked on the
//!   branch, so SHA in CLASS was offered to the project's developers before a hand-over
//!   (`to=owner`: chappe gave it to the owner, as no developer could take it; `to=none`: nobody
//!   got it, refused or told before).

use crate::model::{
    Handed, History, ModelRepairRecord, OfferWent, Offered, QueueRecord, Repair, ReviewRecord, Time,
};

/// The marker line of a comment, for lineworker to write.
pub fn marker(kind: &str, fields: &[(&str, &str)]) -> String {
    let mut out = format!("<!-- lineworker: {kind}");
    for (k, v) in fields {
        out.push_str(&format!(" {k}={v}"));
    }
    out.push_str(" -->");
    out
}

/// `body` with one more field in its marker line (`k=v` before ` -->`); unchanged without one.
pub fn with_field(body: &str, k: &str, v: &str) -> String {
    let (first, rest) = body
        .split_once('\n')
        .map_or((body, None), |(f, r)| (f, Some(r)));
    match first.strip_suffix(" -->") {
        Some(head) if parse(first).is_some() => {
            let line = format!("{head} {k}={v} -->");
            rest.map_or(line.clone(), |r| format!("{line}\n{r}"))
        }
        _ => body.to_string(),
    }
}

/// Reads the history of a pull request from its comments: `(body, created_at)`.
pub fn history<'a>(comments: impl IntoIterator<Item = (&'a str, Time)>) -> History {
    let mut h = History::default();
    for (body, at) in comments {
        let Some((kind, fields)) = parse(body) else {
            continue;
        };
        let field = |name: &str| {
            fields
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        };
        match kind {
            "notified" => h.notified_author_at = h.notified_author_at.max(Some(at)),
            "rerun" => {
                if let Some(head) = field("head") {
                    h.reruns.push(head);
                }
            }
            "handed" => {
                if let Some(head) = field("head") {
                    h.handed.push(Handed {
                        head,
                        class: field("class"),
                    });
                }
            }
            "offered" => {
                if let (Some(head), Some(class)) = (field("head"), field("class")) {
                    let went = match field("to").as_deref() {
                        Some("owner") => OfferWent::Owner,
                        Some("none") => OfferWent::Nobody,
                        _ => OfferWent::Developers,
                    };
                    h.offered.push(Offered {
                        head,
                        class,
                        at,
                        went,
                    });
                }
            }
            "queued" => {
                if let Some(head) = field("head") {
                    h.queued.push(QueueRecord { head, at });
                }
            }
            "repair" => {
                if let Some(from_head) = field("from") {
                    h.repairs.push(Repair {
                        at,
                        from_head,
                        pushed_head: field("pushed").filter(|p| p != "none"),
                        why: field("why"),
                    });
                }
            }
            "model-repair" => {
                if let Some(from_head) = field("from") {
                    h.model_repairs.push(ModelRepairRecord {
                        at,
                        from_head,
                        pushed_head: field("pushed").filter(|p| p != "none"),
                        why: field("why"),
                        until: field("until").and_then(|u| u.parse().ok()),
                    });
                }
            }
            "review" => {
                if let Some(head) = field("head") {
                    h.reviews.push(ReviewRecord {
                        at,
                        head,
                        why: field("why"),
                        until: field("until").and_then(|u| u.parse().ok()),
                    });
                }
            }
            _ => {}
        }
    }
    h
}

/// The comments whose markers can be trusted: `(author, body, created_at)` written by `me`,
/// lineworker's own account, so that nobody else can stop a hand-off or a rerun by posting a
/// marker. When the account is not known, no comment counts: a marker is never trusted from an
/// unknown author (see [`own_account`], which makes an unknown account an error before this).
pub fn trusted<'a>(
    comments: &'a [(&'a str, &'a str, Time)],
    me: Option<&'a str>,
) -> impl Iterator<Item = (&'a str, Time)> + 'a {
    comments
        .iter()
        .filter(move |(author, _, _)| {
            me.is_some_and(|m| !m.is_empty() && m.eq_ignore_ascii_case(author))
        })
        .map(|(_, body, at)| (*body, *at))
}

/// The account lineworker acts as, whose markers are trusted: the app's login, else the account
/// named in the configuration, else the one the forge says the token belongs to. When none is
/// known the repository is refused: trusting every commenter would let anyone stop a hand-off or
/// a rerun by posting a marker.
pub fn own_account(
    app_login: Option<&str>,
    configured: Option<&str>,
    from_forge: impl FnOnce() -> Option<String>,
    setting: &str,
) -> Result<String, String> {
    let known = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_string());
    app_login
        .and_then(known)
        .or_else(|| configured.and_then(known))
        .or_else(|| from_forge().as_deref().and_then(known))
        .ok_or_else(|| {
            format!(
                "cannot tell which account lineworker acts as (the token cannot read it): \
                 name it with `{setting}` in the configuration, or give the forge a token that can"
            )
        })
}

/// Whether a comment was written by lineworker.
pub fn is_marked(body: &str) -> bool {
    parse(body).is_some()
}

/// The kind of a marked comment (`handed`, `notified`, `rerun`, `repair`), if it is one.
pub fn kind_of(body: &str) -> Option<String> {
    parse(body).map(|(kind, _)| kind.to_string())
}

/// The kind and head of a record that is only state (a rerun asked, the author told, a head
/// put into a label queue, an offer to the developers), which can live in a check run; `None`
/// for a hand-over or anything else.
pub fn record_of(body: &str) -> Option<(String, String)> {
    let (kind, fields) = parse(body)?;
    if !matches!(kind, "rerun" | "notified" | "queued" | "offered") {
        return None;
    }
    let head = fields.iter().find(|(k, _)| *k == "head")?.1;
    Some((kind.to_string(), head.to_string()))
}

fn parse(body: &str) -> Option<(&str, Vec<(&str, &str)>)> {
    let line = body.trim_start().lines().next()?.trim();
    let inner = line.strip_prefix("<!-- lineworker:")?.strip_suffix("-->")?;
    let mut words = inner.split_whitespace();
    let kind = words.next()?;
    let fields = words.filter_map(|w| w.split_once('=')).collect();
    Some((kind, fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_are_written_and_read_back() {
        let notified = marker("notified", &[]);
        let rerun = marker("rerun", &[("head", "abc")]);
        let failed = format!(
            "{}\nThe check still fails.",
            marker("repair", &[("from", "abc"), ("pushed", "none")])
        );
        let fixed = marker("repair", &[("from", "def"), ("pushed", "fed")]);
        let handed = marker("handed", &[("head", "def"), ("class", "threads")]);
        assert_eq!(notified, "<!-- lineworker: notified -->");
        let h = history([
            (notified.as_str(), 10),
            ("plain comment <!-- lineworker: notified -->", 99),
            (rerun.as_str(), 20),
            (failed.as_str(), 30),
            (fixed.as_str(), 40),
            ("<!-- lineworker: notified -->", 50),
            (handed.as_str(), 60),
        ]);
        assert_eq!(
            h.handed,
            vec![Handed {
                head: "def".into(),
                class: Some("threads".into())
            }]
        );
        assert_eq!(h.notified_author_at, Some(50));
        assert_eq!(h.reruns, vec!["abc".to_string()]);
        assert_eq!(h.repairs.len(), 2);
        assert_eq!(h.repairs[0].pushed_head, None);
        assert_eq!(h.repairs[1].pushed_head.as_deref(), Some("fed"));
        assert!(is_marked(&fixed) && !is_marked("plain comment"));
    }

    #[test]
    fn an_offer_is_read_back_with_its_head_class_and_time() {
        let offer = marker("offered", &[("head", "abc"), ("class", "conflict")]);
        let h = history([
            (offer.as_str(), 30),
            ("<!-- lineworker: offered class=conflict -->", 40),
        ]);
        assert_eq!(
            h.offered,
            vec![crate::model::Offered {
                head: "abc".into(),
                class: "conflict".into(),
                at: 30,
                went: crate::model::OfferWent::Developers,
            }]
        );
        // chappe gave the offer to the owner (no developer to offer it to).
        let owner = with_field(&offer, "to", "owner");
        assert_eq!(
            owner,
            "<!-- lineworker: offered head=abc class=conflict to=owner -->"
        );
        assert_eq!(
            history([(owner.as_str(), 50)]).offered[0].went,
            crate::model::OfferWent::Owner
        );
        let none = with_field(&offer, "to", "none");
        assert_eq!(
            history([(none.as_str(), 50)]).offered[0].went,
            crate::model::OfferWent::Nobody
        );
        // A marker of anybody else is not trusted, so nobody can skip the grace by posting one.
        let spoof = [("someone", owner.as_str(), 50)];
        assert!(
            history(trusted(&spoof, Some("lineworker-bot")))
                .offered
                .is_empty()
        );
        assert_eq!(kind_of(&offer).as_deref(), Some("offered"));
        // State only, like the author told: it may live in a check run.
        assert_eq!(record_of(&offer), Some(("offered".into(), "abc".into())));
    }

    #[test]
    fn a_model_repair_is_read_back_with_its_reason_and_reset() {
        let limited = marker(
            "model-repair",
            &[
                ("from", "abc"),
                ("pushed", "none"),
                ("why", "usage-limit"),
                ("until", "1800000000"),
            ],
        );
        let pushed = marker("model-repair", &[("from", "def"), ("pushed", "fed")]);
        let h = history([(limited.as_str(), 10), (pushed.as_str(), 20)]);
        assert_eq!(h.model_repairs.len(), 2);
        assert_eq!(h.model_repairs[0].why.as_deref(), Some("usage-limit"));
        assert_eq!(h.model_repairs[0].until, Some(1_800_000_000));
        assert_eq!(h.model_repairs[1].pushed_head.as_deref(), Some("fed"));
        // Not counted as a repair without a model.
        assert!(h.repairs.is_empty());
        // Red checks count as a model repair of their head, like a conflict.
        let red = marker(
            "model-repair",
            &[("case", "red"), ("from", "abc"), ("pushed", "none")],
        );
        let h = history([(red.as_str(), 30)]);
        assert_eq!(h.model_repairs.len(), 1);
        assert_eq!(h.model_repairs[0].from_head, "abc");
    }

    #[test]
    fn a_review_is_read_back_by_head_and_is_not_a_repair() {
        let done = marker("review", &[("head", "abc"), ("findings", "2")]);
        let limited = marker(
            "review",
            &[
                ("head", "def"),
                ("why", "usage-limit"),
                ("until", "1800000000"),
            ],
        );
        let h = history([(done.as_str(), 10), (limited.as_str(), 20)]);
        assert_eq!(h.reviews.len(), 2);
        assert_eq!(h.reviews[0].head, "abc");
        assert_eq!(h.reviews[0].why, None);
        assert_eq!(h.reviews[1].why.as_deref(), Some("usage-limit"));
        assert_eq!(h.reviews[1].until, Some(1_800_000_000));
        assert!(h.repairs.is_empty() && h.model_repairs.is_empty());
    }

    #[test]
    fn a_head_put_into_a_label_queue_is_read_back_with_its_time() {
        let queued = marker("queued", &[("head", "abc")]);
        let h = history([(queued.as_str(), 10), ("<!-- lineworker: queued -->", 20)]);
        assert_eq!(
            h.queued,
            vec![crate::model::QueueRecord {
                head: "abc".into(),
                at: 10
            }]
        );
        // Only state: it can live in a check run.
        assert_eq!(record_of(&queued), Some(("queued".into(), "abc".into())));
    }

    #[test]
    fn only_markers_of_lineworker_s_own_account_count() {
        let comments = [
            ("someone", "<!-- lineworker: handed head=abc -->", 10),
            ("LineBot", "<!-- lineworker: rerun head=abc -->", 20),
        ];
        let h = history(trusted(&comments, Some("linebot")));
        assert_eq!((h.handed.len(), h.reruns.len()), (0, 1));
        // An unknown account trusts nobody, and an empty one matches no author.
        let h = history(trusted(&comments, None));
        assert_eq!((h.handed.len(), h.reruns.len()), (0, 0));
        let nameless = [("", "<!-- lineworker: handed head=abc -->", 10)];
        assert_eq!(history(trusted(&nameless, Some(""))).handed.len(), 0);
    }

    #[test]
    fn the_own_account_comes_from_the_app_then_the_configuration_then_the_forge() {
        let forge = || Some("fromforge".to_string());
        let own = |app, conf, forge: fn() -> Option<String>| own_account(app, conf, forge, "x");
        assert_eq!(own(Some("app[bot]"), Some("c"), forge).unwrap(), "app[bot]");
        assert_eq!(own(None, Some(" conf "), forge).unwrap(), "conf");
        assert_eq!(own(None, None, forge).unwrap(), "fromforge");
        // Blank names do not count.
        assert_eq!(own(Some(" "), Some(""), forge).unwrap(), "fromforge");
    }

    #[test]
    fn an_unknown_own_account_is_an_error_naming_the_setting() {
        let e = own_account(None, None, || None, "[github] account").unwrap_err();
        assert!(e.contains("`[github] account`"), "{e}");
        assert!(own_account(None, Some(""), || Some("  ".into()), "x").is_err());
    }
}
