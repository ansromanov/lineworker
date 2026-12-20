//! What the detector knows about a repository, in terms that do not depend on the forge.
//!
//! A forge adapter fills these types from the API of GitHub, Gitea or another forge; the
//! rest of lineworker reads only them.

/// Unix time in seconds.
pub type Time = i64;

/// Whether the forge can merge a pull request into the default branch cleanly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mergeable {
    Clean,
    Conflict,
    /// The forge has not computed it yet (it does so lazily after a push).
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckState {
    #[default]
    Pending,
    Success,
    Failure,
    Skipped,
}

/// One check of the head commit of a pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    /// Required by the rules of the default branch.
    pub required: bool,
    pub state: CheckState,
    pub completed_at: Option<Time>,
    /// How long it ran, when the forge says.
    pub duration: Option<Time>,
    /// The forge or a person cancelled it (it counts as failed).
    pub cancelled: bool,
    /// The forge's one line about it (a status description, a check run title).
    pub summary: String,
    /// What the adapter needs to read its log, when it can.
    pub log_ref: Option<String>,
    /// The check failed before the repository's own commands ran (the runner, a cache, a
    /// download): rerunning it once may be enough. Set by [`crate::infra::mark`].
    pub infrastructure: bool,
}

/// What failed, precisely enough to tell one failure from another: the job and the first
/// error line of its log.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Failure {
    pub job: String,
    pub first_error: String,
}

/// Why the merge queue removed a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalReason {
    FailedCheck,
    Conflict,
    NewCommits,
    Other,
}

/// Where a pull request is with respect to the merge queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Queue {
    NotQueued,
    Queued {
        since: Time,
    },
    /// The latest word of the queue about this pull request: it removed `head`.
    Removed {
        at: Time,
        head: String,
        reason: RemovalReason,
        failure: Option<Failure>,
    },
}

/// A review thread of a pull request: who opened it and whether it is resolved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewThread {
    /// The forge's node id, which resolves it (GitHub).
    pub id: String,
    pub author: String,
    pub resolved: bool,
    /// When its first comment was written.
    pub created_at: Option<Time>,
    /// The file it is on and the line (none for a thread on the whole file or an outdated one).
    pub path: String,
    pub line: Option<u64>,
    /// The text of its first comment.
    pub body: String,
}

/// One repair lineworker ran, read back from its marked comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repair {
    pub at: Time,
    /// The head the repair started from.
    pub from_head: String,
    /// The commit it pushed, if its check passed.
    pub pushed_head: Option<String>,
    /// Why it pushed nothing, when the marker says (`unfit`: a conflict outside the files the
    /// repository regenerates, which no retry on this head can fix).
    pub why: Option<String>,
}

/// One repair with a model, read back from its marked comment (`model-repair`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRepairRecord {
    pub at: Time,
    pub from_head: String,
    pub pushed_head: Option<String>,
    /// `unresolved` (the model could not; a person must), `usage-limit` (no attempt: the
    /// model's usage limit was hit), or none.
    pub why: Option<String>,
    /// With `usage-limit`: no model run starts before this time.
    pub until: Option<Time>,
}

/// One review lineworker wrote, read back from its marked comment (`review`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewRecord {
    pub at: Time,
    pub head: String,
    /// `usage-limit` (no review: the model's usage limit was hit), `failed` (the run gave no
    /// review), or none for a review that was posted.
    pub why: Option<String>,
    /// With `usage-limit`: no model run starts before this time.
    pub until: Option<Time>,
}

/// What lineworker already did for a pull request. It keeps no database: an adapter reads
/// this back from the marked comments lineworker left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    pub notified_author_at: Option<Time>,
    /// Heads whose infrastructure failure lineworker already reran.
    pub reruns: Vec<String>,
    pub repairs: Vec<Repair>,
    /// The repairs with a model.
    pub model_repairs: Vec<ModelRepairRecord>,
    /// The reviews with a model.
    pub reviews: Vec<ReviewRecord>,
    /// When lineworker handed the pull request to a person.
    pub handed: Vec<Handed>,
    /// The heads lineworker put into a label queue, and when.
    pub queued: Vec<QueueRecord>,
    /// The offers to the project's developers before a hand-over.
    pub offered: Vec<Offered>,
}

/// A stuck pull request offered to the project's developers before a hand-over (nobody worked
/// on its branch), read back from its marker (`offered`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offered {
    pub head: String,
    /// The class it was in (see `Class::slug`).
    pub class: String,
    /// When the offer's record was written: the grace before the hand-over counts from here.
    pub at: Time,
    /// Where the offer went, as chappe answered it.
    pub went: OfferWent,
}

/// Where an offer went: the `to` field of its record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferWent {
    /// To the project's developers (no `to`; also a record written before the field existed).
    Developers,
    /// chappe gave it to the owner, having no developer to offer it to (`to=owner`): the
    /// hand-over follows at once and sends no second notice.
    Owner,
    /// Nobody got it (`to=none`): chappe refused it or had told this head and reason before
    /// (the author's session has the same key). The hand-over follows at once, with its notice.
    Nobody,
}

/// A head lineworker put into a label queue (`merge_queue = "label"`), read back from its
/// marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueRecord {
    pub head: String,
    pub at: Time,
}

/// A hand-off to a person, read back from its marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handed {
    pub head: String,
    /// The class the pull request was in (see `Class::slug`); `None` from a marker without one,
    /// which counts for every class.
    pub class: Option<String>,
}

/// One open pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    /// Its web page; empty when unknown.
    pub url: String,
    pub title: String,
    pub draft: bool,
    pub author: String,
    pub labels: Vec<String>,
    /// A person asked for changes and has not withdrawn the request.
    pub changes_requested: bool,
    pub head: String,
    /// The branch of the head, in [`PullRequest::head_repo`].
    pub head_branch: String,
    /// The branch the pull request merges into; empty when the forge did not say.
    pub base_branch: String,
    /// `owner/name` of the repository the head branch lives in; `None` when the forge no longer
    /// knows it (a deleted fork).
    pub head_repo: Option<String>,
    pub head_pushed_at: Time,
    /// When the default branch last moved: a conflict is at least as old as that or the push.
    pub base_moved_at: Time,
    pub mergeable: Mergeable,
    /// The forge would merge it now if asked (GitHub's `clean` or `unstable` state): there is
    /// nothing to queue, and lineworker does not merge.
    pub merge_ready: bool,
    pub checks: Vec<Check>,
    pub queue: Queue,
    pub last_author_comment_at: Option<Time>,
    /// The author's comments: when, and the body.
    pub author_comments: Vec<(Time, String)>,
    /// Its review threads (GitHub; none on Gitea).
    pub review_threads: Vec<ReviewThread>,
    /// The handle of the author's working session on the head branch, when the notifier
    /// knows one (for example through chappe).
    pub author_session: Option<String>,
    pub history: History,
}

impl PullRequest {
    /// Whether the head branch lives outside `repo` (or nobody knows where), so lineworker
    /// cannot push to it with the repository's token.
    pub fn from_fork(&self, repo: &str) -> bool {
        self.head_repo
            .as_deref()
            .is_none_or(|r| !r.eq_ignore_ascii_case(repo))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A pull request that is clean, green and queued, pushed at `at`; tests change what
    /// they need.
    pub(crate) fn pull(at: Time) -> PullRequest {
        PullRequest {
            number: 7,
            url: String::new(),
            title: "fix: something".into(),
            draft: false,
            author: "agent".into(),
            labels: vec![],
            changes_requested: false,
            head: "h1".into(),
            head_branch: "fix/something".into(),
            base_branch: "main".into(),
            head_repo: Some("acme/shop".into()),
            head_pushed_at: at,
            base_moved_at: at - 100,
            mergeable: Mergeable::Clean,
            merge_ready: false,
            checks: vec![check("ci", CheckState::Success, Some(at + 60))],
            queue: Queue::Queued { since: at + 70 },
            last_author_comment_at: None,
            author_comments: vec![],
            review_threads: vec![],
            author_session: None,
            history: History::default(),
        }
    }

    pub(crate) fn check(name: &str, state: CheckState, completed_at: Option<Time>) -> Check {
        Check {
            name: name.into(),
            required: true,
            state,
            completed_at,
            ..Check::default()
        }
    }

    pub(crate) fn failure(job: &str, first_error: &str) -> Failure {
        Failure {
            job: job.into(),
            first_error: first_error.into(),
        }
    }
}
