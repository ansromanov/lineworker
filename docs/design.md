# Design

lineworker keeps pull requests moving. It finds the ones that are stuck, repairs what it safely
can, reviews them if asked, and hands the rest to a person with a diagnosis. It never merges,
approves or touches branch protection: the merge queue or a person stays the only path to the
default branch.

This document is the design, and most of what it describes for detection and hand-over is built.
Built: the detector and its classes, the check of the default branch, the stop of the requeue
loop, infrastructure reruns, act mode without a model (queue, rerun, hand over; a dry run writes
nothing), GitHub (token or GitHub App) and Gitea, several forge servers and discovery of
repositories, the notifiers chappe and a generic webhook (or none), the claim of a branch, marked
comments as state that other accounts cannot forge, state in a GitHub check run, conditional
requests with `cache_file`, rate-limit backoff, Prometheus metrics, `serve` with a stats page,
deployment examples, the repair of a conflict in regenerable files without a model (opt-in
per repository), and the repair of other conflicts and of failed required checks with Claude
Code headless (opt-in per repository and per case; not yet run against a real model). Review
(opt-in per repository): built as a vertical slice, see [Review](#review-optional).
The red-default-branch flow is opt-in per repository. It routes `main-red` to the merged pull
request's branch session, waits `main_red_wait_secs` (600 seconds by default), then can open a
model-generated repair proposal from the recorded default-branch head. It is GitHub-only; it
fails closed without merged-pull facts, failed-check logs, or a fresh default-branch head. An
infrastructure failure gets one recorded rerun before the branch notice.
Not built: a review of a fork. The review in a Kubernetes Job is built (not run in a cluster).
[Known gaps](#known-gaps) lists what a public tool still lacks.

The core depends on no particular merge queue, notifier or review bot. It asks three small
interfaces: *can this pull request be queued, and how* (merge queue), *tell this person or
session* (notifier), and *which review threads block* (review bots). The defaults are neutral:
no queue adapter (on GitHub only the forge's own auto-merge, where the repository allows it),
notifier `none`, no review bots, lineworker's own claim marker. `gitea-mq`,
[chappe](https://github.com/ansromanov/chappe) and Kilo Code Review are examples of optional
adapters, reachable only through their settings (`merge_queue = "gitea-mq"`, `[chappe]`,
`review_bots`) and described below where they matter. A generic merge queue that reacts to a
label works on any forge with `merge_queue = "label"` and `queue_label` (see
[A label queue](#a-label-queue)).

## Why

When AI agents open pull requests, the agent that opened one is often gone by the time it breaks:
its session ended, its machine is asleep. A pull request then sits red, in conflict, or out of the
merge queue for hours or days, and the only one who notices is the owner, by looking.

Experience from one repository with a merge queue and agents opening most pull requests, over two
days and about a hundred pull requests:

- **Most ejections from the queue were a failed check, and most of those were one loop.** An
  automatic pass put the same unchanged head back into the queue every ten minutes; the queue ran
  the whole suite, it failed again. Two pull requests caused about 120 full runs in 30 hours and
  slowed the queue for everyone.
- **Conflicts are what holds pull requests after their sessions end.** Four pull requests waited
  17 to 19 hours, each with one conflicting file, all of them files that every pull request of the
  day appends to (a workflow file, a `justfile`, a test runner, a docs index).
- **A broken default branch looks like many broken pull requests.** One change merged past the
  queue made every batch fail in the same test; the queue removed pull request after pull request,
  ten piled up for eight hours, and per-pull-request repair would have spent its whole budget on
  the wrong thing.

So: detect cheaply, check the default branch first, repair conflicts first, stop loops, and say
something to a person only when the machine cannot help.

## What it does

### Detector (no model)

A small loop reads the forge on a timer. It keeps no database: what it did is written as marked
comments on the pull requests and read back. For every open pull request it decides one class:

| Class | How it is seen |
| --- | --- |
| Red | A required check of the current head failed. |
| Removed from queue | The merge queue removed the current head. |
| Conflict | The forge says the pull request cannot be merged cleanly. |
| Not queued | All required checks are green and nothing scheduled a merge after the last push. |
| Unresolved threads | Green, but review threads of a review bot named in `review_bots` are unresolved. The default is no bot, so the class does not exist until a configuration names its bots (for all repositories at the top level, or per repository). They block auto-merge where the rules require resolved threads, so this holds even for a queued pull request (GitHub). |
| Not reviewed | Green, but no comment of its author holds the configured code review marker (checked only when a repository configures one). |

lineworker cannot fix "not reviewed" itself: act mode hands it to a person (one comment, one
label). Unresolved threads are repaired with a model where a repository opts in (case
`threads`, below); otherwise they are handed over too. The report names the failed
checks of a red pull request and the number of open threads, and the failed checks of the
newest commit of the default branch (reported only: one failed push run is no reason to stop).

Drafts, titles starting with `WIP:` or `Draft:`, and pull requests with a person's current
"request changes" are skipped. A pull request waits `quiet_secs` per repository (10 minutes by
default) before a repair or hand-over, with no new commit and no comment from its author. A green
pull request nobody queued and an eligible one-time infrastructure rerun act on the next pass; a
configured `not_queued_secs` can make queueing wait longer. A red check beside required checks
still queued or running is not acted on until they finish, for at most 6 hours after the push.

An owner whose repository a forge answers with HTTP 401 has its other repositories skipped in the
same pass, with one problem line for the owner instead of one error per repository.

### The default branch first

Before classifying pull requests, the detector checks the default branch:

| Signal | How it is seen |
| --- | --- |
| Main is red | Two or more consecutive queue runs that held different pull requests failed in the same job and test, or the scheduled run of the default branch failed. |
| Bypass merge | A commit on the default branch that did not come through the queue and changes code (more than Markdown, reStructuredText, AsciiDoc and licence files; a commit whose files are unknown counts as code). Direct pushes the configuration expects, by author or by subject pattern (an automation that pushes image updates straight to `main`), are not bypass merges. Author and subject are what the commit says, not who pushed it: this quiets a report, it is no security control. |

While the default branch is red, per-pull-request repair stops; pull requests whose failure matches
are not touched. The detector names the likely cause (the commits between the last green and the
first red run, a bypass merge in that range), opens or updates one issue, and, if nobody fixes it,
starts one repair whose branch is the default branch and whose pull request says which change it
fixes.

### Stop the requeue loop (no model)

A head that the queue removed for a failed check is not queued again until something changed: a
new commit in the pull request, or a new default branch after the "main is red" issue was closed.

### Infrastructure failures (no model)

A failed required check is the infrastructure's, not the change's, when it was cancelled, when
it failed in less than a few seconds (2 by default: it never got to the repository's commands,
like Gitea's "Failing after 1s" after the action cache was cleaned; a policy check failing in 3 s
is the change's), when its name matches a configured job that only prepares a runner, or when
its summary or the end of its log contains a known text ("remote not found", "the runner has
received a shutdown signal", "lost communication with the server", "toomanyrequests", "exit code 137", "sccache: error", plus
configured ones). A person cancelling a job cannot be told from the forge cancelling it; a
cancelled job counts as the infrastructure's and gets its one rerun. The log is read only when the other signals do not settle
it, and only for pull requests that are red or were removed from the queue. A timeout is not such a sign: a test can hang. Such a check is rerun once per head, and only
when every failed required check is one; a second failure is the change's. A cancelled
scheduled run says nothing about the default branch.

### Order of action

1. **Tell the author**, if a notifier is configured and knows the author's session to be active
   (for example chappe, see [Telling the author](#telling-the-author-chappe)), and wait a short
   time. With no notifier or no active session, act at once.
2. **Without a model**: queue a green pull request that is not queued; rerun a job once if it
   failed before the repository's own commands ran (cache, runner); resolve conflicts that are
   only in files the repository can regenerate (lock files, generated indexes) by taking the
   default branch's side and running the generator.
3. **Repair with a model**, in a fresh workspace, for what remains.
4. **Hand to a person** if the repair fails or the budget is spent: one label, one comment with
   the diagnosis, one message (through the notifier, when configured). This is the only thing that
   reaches the owner.

### Act mode (no model)

What lineworker writes is planned from the decision without the network and performed through
one writer interface; by default it is only printed. The writes are:

- **Queue** a green pull request that nobody queued, into the repository's `merge_queue` (`forge`
  on GitHub, `gitea-mq` on Gitea only when named, `none` otherwise: then the pull request goes to a
  person): GitHub auto-merge (only where the
  repository allows it; a pull request GitHub would merge as it is, without a merge queue, is
  handed to a person instead, since lineworker does not merge), or, with the `gitea-mq` adapter (an example of a queue that reacts to a
  scheduled merge), a scheduled merge it picks up (only where `gitea-mq` is a required check, so Gitea cannot merge at once,
  and not for a head the queue already passed), or, with `merge_queue = "label"`, the label of a
  queue that reacts to one (see [A label queue](#a-label-queue)). The queue write carries the
  head it was decided for.
- **Rerun** the infrastructure failures of a head, once: a marked comment `rerun head=SHA` first
  (the record), then the rerun. If the rerun fails it is not tried again.
- **Hand to a person** what it cannot do (a repair, while no model runs; a failed repair; a
  spent budget; a queue or rerun the forge does not allow or refused): one comment marked
  `handed head=SHA` (the record), then one label. Nothing more is written about that head, not
  even a queue or a rerun; a new push starts over.

Each part of an action (a comment, a message, a label, a queue, a rerun) is attempted and
reported on its own: `#7: did comment "…"; did tell …; failed to add the label "…": HTTP 403`.
A label never keeps anything back. A failed comment, queue or rerun stops the writes after it,
since they depend on it (the record is what keeps lineworker from repeating a rerun or a
hand-off). A label the repository lacks is created first on Gitea (GitHub creates one it is
asked to add); when the token may not create it, that is a problem of the configuration
(`config: <repo> has no label "…" and the token may not create it`), reported and counted as a
failure once per repository and process (once per `run`, once for the life of `serve`); later
hand-offs say `left out the label "…" (a configuration problem reported before)` and do not fail.

`lineworker run --config FILE` goes through every repository of the configuration and prints
the plan; `--apply` writes it. Markers are trusted only from lineworker's own account (the
token's, or the one named by `account` in `[github]` or `[gitea]`), so another commenter cannot
stop a hand-off or a rerun by posting one. When the account is neither named nor readable from the
forge, the repository is refused with an error naming the setting: no marker is ever trusted from
an unknown author. Release pull
requests (by default titles `chore(release)…`, `chore: release`, `chore(main): release`,
`chore(master): release`, or the label `autorelease: pending`; `release_titles` and `release_labels`,
at the top level or per repository, replace these lists, and `[]` means none) are never touched: publishing is the owner's decision. Gitea has no
API to rerun a job: there a rerun goes to a person.

The writes of one pull request stop at the first that fails.

### Telling the author (chappe)

Telling the author's session is the notifier's job. The notifier is `none` by default;
[chappe](https://github.com/ansromanov/chappe) is the first adapter, described here as an example
of what a notifier can do. Without a `[chappe]` section in the configuration the notifier is `none` and
lineworker works alone, writing only to the forge.

With one, lineworker is a chappe *steward* (a token of the tool `lineworker`, for example
`<machine>.lineworker`, that chappe lists in `CHAPPE_STEWARD_TOOLS`; the token is read from
`token_file`, never from an argument). Before it writes anything about a pull request whose head
branch lives in the repository, and only when it would write something itself, it asks chappe who is registered on that branch
(`GET /v1/sessions?project=&branch=`, also in a dry run, since it is a read):

- **a working session** (active, not a bot): lineworker registers its steward session (only
  with `--apply`, and again whenever the next repository belongs to another chappe project,
  since a new registration of the same bot ends its earlier session). The session is named
  `lineworker`, so the bus shows one identity, and its handle is kept across passes while the
  process lives (`serve`); it is registered again, with the same name, only when chappe answers
  a notice with `404` or `410` (the session was dropped) or after the process restarts (`run`
  starts a new process each time), sends that session one notice (`POST /v1/messages`,
  `kind: notice`, with the pull request, its full head commit and a reason: `checks-red`,
  `review-threads` or `not-merging`) saying what is wrong, what lineworker will do itself and
  when, and then writes the marked comment `notified head=SHA`. From that comment it leaves the
  pull request alone for `wait_secs` (10 minutes by default, at most a day), even if the
  session goes idle meanwhile; after that it acts as if nobody were there. Nothing is told when
  lineworker would write nothing itself (the pull request was handed at this head already). The comment comes after the notice: chappe takes one notice per pull request,
  head and reason (a repeat is `429`, read as "told before"), so a comment that failed is
  written on the next run, and a notice that failed leaves no comment that would make
  lineworker wait for nobody. A notice nobody could take (`409`: the session ended, or it reached the owner instead) writes
  nothing more; the next run finds no working session and acts;
- **an idle session or none**: lineworker acts itself at once. An idle author is not woken
  (a wake costs about as much as a repair). What it cannot do itself is offered to the project's
  developers before it is handed to a person (below);
- **chappe cannot be read**: the pull request is left alone this run and the run fails, since
  lineworker must not act on a branch somebody may be working on.

The chappe project of a repository is its name in lowercase unless `chappe_project` says
otherwise. A fork's branch is not asked about: its name says nothing about who works on it.

### Offering a stuck pull request to the developers (chappe)

When lineworker would hand a pull request to a person and nobody works on its branch, it first
sends the ordinary notice of its class (`checks-red`, `not-merging` or `review-threads`, the
reason an author's session would get) to `branch:<project>/<branch>`, saying what is wrong and
when it will hand the pull request over, then writes the record `offered head=SHA class=CLASS`
(a state record: in the check run with `state = "checks"`). chappe 0.10.0 or later offers such a
notice to the project's developers (dev sessions heard from in the last 30 minutes); the first
to run `chappe take` owns it, and when nobody takes it within 15 minutes chappe gives it to the
owner itself. With no developer to offer it to, chappe gives it to the owner at once (its answer
says `route: owner`): lineworker then writes the record as `offered head=SHA class=CLASS
to=owner` and, once the quiet time below is over, hands the pull request over with the comment
and the label but no second message to the owner. A chappe that knows a dormant claim on the branch (a session that ended there less than 24 hours
ago) answers `route: dormant`: the notice is queued for that session and its machine is asked to
resume it. lineworker reads it as "its session was asked to resume" (`dormant` in the notification
metric) and runs the same grace as for an offer to the developers, since the session may not
resume. chappe keeps one notice per pull request,
head and reason, whoever it went to, so an offer for a head whose author's session was told the
same reason before is answered "told before" and reaches no developer; such an offer, and one
chappe refuses, is recorded as `to=none` and handed over (with its `handed-over` message, a
different reason) once the quiet time is over, without the developers' grace. A record without `to` is an offer to the
developers.

lineworker then leaves the pull request alone for `offer_secs` (an hour by default, at most a
day), counted from the record's time. A new push (a developer who took the offer pushed a fix)
voids the record, as a working session's would: the new head is stuck again only after the quiet
time, and is offered again. When the grace is over with the same head still stuck in the same
class, the hand-over below follows, but not before the pull request has had no new push for
`handover_after_secs` (four hours by default, at most a week; 0 is off), counted from the later
of the head's commit time and the first offer of this head and class. Developer sessions often
repair a red pull request hours after the first failure; without the quiet time an offer chappe
gave to the owner was followed by the hand-over one pass later, a second message about a pull
request that was being repaired. A push gives a new head, which voids the offer's records, so the
offer and the quiet time start over. The offer's own notice and comment name the time of the
hand-over: the later of the grace's end and the quiet time's end. Meanwhile the run report says
`offered to developers until HH:MM UTC` for the pull request, and `waiting for a push until HH:MM
UTC` during the rest of the quiet time. The decision is one pure function
(`decide::before_handover`) of the pull request's records, the time and the configuration.

- A repair with a model, where configured, runs first (with `repair_coordination = "ask"` after its own offer, see [Coordinating a repair](#coordinating-a-repair)); only what it cannot fix is offered.
- With a working session on the branch nothing changes: it is told, given `wait_secs`, and the
  pull request is handed over after that without an offer.
- A fork's branch, the webhook and `offer_secs = 0` hand over at once, as before; so does a
  working session on the branch, whatever `handover_after_secs` says.
- `handover_after_secs = 0` hands an offered pull request over as soon as the grace is over (at
  once for `to=owner` and `to=none`), as before.
- The offer is sent once per head and class. A notice chappe refuses is reported and recorded as
  `to=none`, so a refusal neither blocks the hand-over nor delays it.
- If the offer goes out but its record cannot be written, the next pass sends it again, chappe
  answers "told before", the record becomes `to=none` and the hand-over follows after the quiet
  time, so the owner may get both the offer (when chappe gave it to the owner) and the
  `handed-over` message.

### Handing over and a red default branch (chappe)

With chappe configured, the hand-over to a person is one label, one comment and **one
message**: after the marked comment (the record) and before the label, lineworker sends a
notice to `branch:<project>/<branch>` with chappe's reason `handed-over` (chappe 0.10.0 or
later; an older chappe refuses the reason): what is wrong, what it tried and the link. chappe
gives a hand-over to the owner, whoever works on the branch, and its state line reads "the
steward gives up on the pull request", not "green but not merging" (the reason of a conflict
told to the author's session is still `not-merging`). A refused message is reported (the run fails) but keeps neither the label
nor the record back (nor does a message nobody could take), so it is not sent again for that
head. Without chappe the forge comment
alone tells. A fork's pull request gets the forge comment alone, since a fork's branch name
says nothing about who works on it here. A branch name too long for any text within chappe's
limit sends a hand-over to `owner` (naming the branch); every other notice (`checks-red`,
`not-merging`, `review-threads`, `main-red`) is not sent, since chappe takes `owner` for a
hand-over only, and the report says so ("failed to tell ...").

For conflicts and red checks, the handover decision orders a live branch session first, then a
model repair after the session notice wait, then an `OwnerDigest` target after repair attempts
are spent. A pull request handed to a person gets the label `needs-owner`; the label follows the
forge facts each pass (added while it is handed over at its head, removed when it is not), with no
stored state. The dashboard's `Needs owner` section uses the same pure owner-stage fact as the
label sync and lists each current pull request, class, branch-session status, available current-head
repair history, elapsed time in the class and link. The section comes from the latest successful
pass per repository, so resolved or moved pull requests disappear; it does not depend on
`[owner_digest]`. Only with `[owner_digest] enabled = true` does the pass also collect owner-stage
pull requests and send one digest per `digest_secs` (3600 for a webhook, 72000 for chappe; chappe
takes one per 20 hours and 500 characters, so entries that do not fit stay pending). Entries are
deduplicated and remain in process memory. The pinned-issue transport (`owner_digest.issue`) and
`owner_digest.notify` are reserved.

A red default branch is one message, not one per pull request: a notice with the reason
`main-red` about the merge it went red after (the commit the default branch was at when it
turned red, and the pull request its subject names, `(#N)`), to
`branch:<project>/<default branch>`, so to the owner unless somebody works on the default
branch. chappe takes a notice once per pull request, commit and reason, so it is once per red
period however often lineworker runs; a repeat is reported as "told before". When no commit
from before the red is known or it names no pull request, nothing is sent and the report says
why. A red seen only from a failed scheduled run is anchored by the last 20 scheduled runs: the red period
starts at the first failed run after the last passing one, and the notice names the first merge
after the commit that passing run ran on (one notice per red period, because chappe keeps one per
head). When no passing run is in those 20, or its commit is not among the recent commits, nothing is
sent and the report says why. Without chappe the report alone says the default branch is red.

chappe does not let a steward address a role or a whole project (`@dev`, `project:`), so "a
notice to the project's developers" reaches only whoever works on the default branch.
The GitHub Actions `run_attempt` (including an in-progress retry) is the durable infrastructure-rerun marker. The proposal branch
`lineworker/main-red-<head>` is the durable repair-attempt marker, even without a configured state
store; if the branch ref cannot be read, lineworker does not start another model proposal. An
infrastructure failure with no identified merged pull request is reported without rerunning it.

### Claiming a branch during a repair

Before a repair changes a branch, lineworker posts a claim comment on the pull request. By
default it is lineworker's own marker: `<!-- lineworker: claimed -->`, then `- agent:
lineworker@<host>`, `- branch:` and `- time:` in UTC. The notifier owns the form: only a notifier
that reads another lock from the forge changes the first line. With chappe, for a repository it
knows, the first line is the standard lock the board reads, `<!-- agent-lock: claimed -->`, with
the same lines, and lineworker registers a steward session on that branch (`POST /v1/sessions` with the
branch, the pull request as the issue), so chappe's board shows who holds it and other agents'
briefings say it is taken. When the repair finishes or gives up, it posts `released` in the same
form with the outcome and leaves (`DELETE /v1/sessions/{handle}`). If the notifier refuses the
claim, the claim is released at once and the branch is not changed. The repair without a model
claims the branch right before its push and releases it after; a session is registered only with
a notifier that can hold a branch (chappe), so a webhook keeps the forge comment alone.

### Releasing stale claims (Gitea)

An agent claims an issue with `<!-- agent-lock: claimed -->` and the label `в-работе`; when its
session dies the claim stays. `stale_claims::sweep` looks at the open issues with that label,
takes the latest lock comment of each (a claim that names a `branch:`), and releases the claim
(a `<!-- agent-lock: released -->` comment that gives the reason, then the label removed) when
no working session of the notifier is on the branch, the branch has had no commit for 48 h
(counted from the claim at the earliest) and no pull request from it is open. A frozen
project's claim is released without the 48 h wait; a live session or an open pull request
still keeps it. [`stale_claims::decide`] is a pure function of those facts; the forge is behind
`ClaimForge` and the registry behind a closure. Nothing is written in a dry run, nothing is
released without a notifier, and a fact that cannot be read leaves the claim.

Limits of this version: the sweep is not called by a pass yet (no setting, no schedule), and
there is no registry adapter, so no project is ever frozen.

### Coordinating a repair

A repair with a model runs for minutes; a session of an agent or a person can be fixing the same
pull request for an hour. `repair_coordination` (`off`, `ask`, `idle-only`, per repository over a
file default; durations `repair_ask_secs`, `repair_offer_secs`, `repair_idle_secs`, see the
[reference](src/configuration.md#coordinating-a-model-repair)) orders it: **ask, claim, repair**.
The decision is one pure function, `repair_coord::coordinate` (pull request and its records, the
author's session the notifier knows, the time, the configuration), and a pass applies it only to a
model repair it has already decided on (`pass_coord::step`):

- **a session works on the branch** (chappe knows it): it is told as before and the pull request is
  never repaired while the session is alive. A session that was told and is gone gets
  `repair_ask_secs` from the notice (counted from the notice of this head, not an older one), then
  the repair may start;
- **nobody works on it, chappe offers**: the ordinary notice goes to the branch (offered to the
  project's developers) with the `offered` record, saying that lineworker repairs it with a model at
  the time named. After `repair_offer_secs` without a take the repair starts. An offer chappe gave
  to the owner (no developer to take it) lets the repair start at once; one chappe refused or had
  told before falls back to the idle rule;
- **no chappe, chappe unreachable, or `idle-only`**: only a pull request idle for
  `repair_idle_secs` (no push, no comment of its author, no review thread) is repaired. An
  unreadable chappe still fails the run, as before;
- **claim**: before the model starts the repair claims the branch (the claim comment, chappe's
  session) and releases it when the attempt ends, whatever its outcome; a refused claim means no
  repair, and no attempt is spent;
- **superseded**: right before the push the repair reads the pull request's head again; if it moved,
  the result is dropped, nothing is pushed, and the outcome is `superseded`.

`off` (the default) keeps the order of before: a working session is told and left alone, anything
else is repaired once the quiet time is over, the claim comes around the push only. The head check
before the push applies in every mode where the forge can read the head.

### Repair without a model

Built for conflicts, opt-in per repository. A repository names the files it regenerates, the
command that regenerates them and its fast check:

```toml
[[repository]]
name = "acme/shop"
[repository.repair]
regenerable = ["Cargo.lock", "docs/*/index.md"] # whole paths; `*` is any text, `/` included
regenerate = ["cargo", "generate-lockfile"]     # argv, never a shell
fast_check = ["cargo", "check", "--locked"]     # argv; a repair is pushed only when it passes
# attempts_per_head = 2   # failed attempts on one head before the hand-off
# per_pull_per_day = 3    # repairs of one pull request in 24 hours
# per_day = 10            # repairs of the repository in 24 hours, on its open pull requests
# timeout_secs = 600      # each command
# allow_gitea = false     # Gitea: off until a repair's push is verified there
```

**`regenerate` and `fast_check` run code from the pull request as the lineworker user; enable repair only for repositories whose same-repository pull requests you trust, and run lineworker with only the secrets it needs. An isolating runner, a Kubernetes Job per attempt, can be configured per repository when lineworker runs in that cluster; it was not run against a real cluster yet ([An isolated runner](#an-isolated-runner-kubernetes-job)).** The commands get no token in their environment and an empty home, but a process of the same user can still read files by absolute path (a mounted token file, for example); only an isolating runner (a container, a separate user, a VM) removes that. Pull requests from forks are never repaired.

Without the section nothing changes: a conflict is handed to a person as before. With it, a
conflict that lineworker would act on (quiet long enough, the default branch not red, no working
session) is repaired when `repair_decision` (`src/repair_decide.rs`, pure) allows it:

- never on a Gitea forge unless the section says `allow_gitea = true`: pushing there with the
  token as a basic-auth password (`x-access-token:TOKEN`) is not verified yet; GitHub needs no
  such setting;
- never when the head branch is the default branch or the base, or a branch name git could read
  as an option or a refspec;
- never for a fork's pull request (the token cannot push there; the hand-off stays);
- never while the notifier knows a working session on the branch: the session is told, as before;
- once pushed from a head, never again from that head (one commit per head);
- never at a head already handed to a person in conflict (nothing more is written about it);
- after `attempts_per_head` failed attempts on a head, or one attempt that found a file outside
  `regenerable` (a conflict, or a change the commands left), the existing hand-off ("a repair
  from this head did not fix it");
- after `per_pull_per_day` repairs of the pull request or `per_day` of the repository within 24
  hours, the hand-off with "the repairs of the day are spent". `per_day` counts the `repair`
  markers on the repository's **open** pull requests: a repair on a pull request closed since is
  not counted. The limit across repositories (`[model] repairs_per_day`) counts model repairs
  only: a repair without a model costs nothing.

The attempt (`src/repair.rs`, through the `Workspace` trait of `src/workspace.rs`; the local
implementation drives the `git` binary in a fresh temporary directory, removed afterwards):

1. Fetch the pull request's branch and its base, check out the branch and verify it is still at
   the head that was decided on.
2. Merge the base into it without committing (a merge, never a rebase). Every conflicting file
   must match `regenerable`; otherwise nothing more runs, the attempt is recorded `why=unfit`.
3. Take the base's side of the conflicting files and seal the result: the tree of the resolved
   merge, HEAD, its branch, `MERGE_HEAD` and the working copy's git configuration.
4. Run `regenerate`, then `fast_check`, on the working tree. Each gets at most `timeout_secs`, an
   allow-listed environment (no forge or model token, no proxy setting, no `GIT_CONFIG_*`) and a
   fresh, empty home of its own (`HOME`, `XDG_*`, `CARGO_HOME`, npm, pip, gem and Go homes), so no
   credential file of lineworker's user (`~/.git-credentials`, `~/.npmrc`,
   `~/.cargo/credentials.toml`) is in reach; only `RUSTUP_HOME` points at the installed
   toolchains. Their output is read to the end but only the last 64 KiB of each stream is kept.
5. After both: if they changed the sealed state, nothing is pushed. Otherwise the index is reset
   to the resolved merge (whatever the commands staged is dropped), and every path that differs
   from it in the working tree, untracked ones included, must match `regenerable`; otherwise the
   attempt is recorded `why=unfit`. Exactly those paths are staged. (A commit with pathspecs is
   not possible during a merge; the reset index is what makes the commit explicit.)
6. Commit the merge, claim the branch, push it (a plain push: no `+`, no `--force`, so a branch
   that moved meanwhile is refused), release the claim. Every git command runs with hooks and the
   file-system monitor off and literal pathspecs.
7. Post one comment, the record: `<!-- lineworker: repair from=HEAD pushed=SHA|none [why=unfit] -->`
   followed by what was done: the files, the commands, and for a failed check its exit status and
   at most ten lines of the end of its output, after dropping every line that may hold a secret
   (token prefixes such as `ghp_` and `github_pat_`, `Authorization`, `Bearer`, keys, words such
   as `token` or `password`, and any run of 32 or more characters a token is made of).

A failed check claims nothing and pushes nothing. With `--apply` only; a dry run prints the
commands and patterns it would use and clones nothing. The push uses the forge token already
configured for writes, given only to the `git` fetch and push through their environment (an
`http.<remote>.extraHeader` set with `GIT_CONFIG_COUNT`), never in an argument or a URL; git's
output is redacted, and the user's and the system's git configuration are ignored. The
repository's commands never get that environment (a test runs them with canary credentials in
lineworker's environment and home). The commit's author is
`lineworker <lineworker@noreply.invalid>`.

What this does not isolate: the commands run as the same user, so they, or a process they
start, could read files of that user by absolute path or, where the system allows it, inspect
other processes of that user. Every process a command starts runs in its own process group (unix),
which is killed when the command ends or times out; on Windows its process tree is killed best
effort. A process that leaves its group (with `setsid`, for example) survives that kill; if it
keeps the command's output pipe open, the run still ends (the output is read for at most two
seconds more), but the thread that reads that pipe stays blocked until the process closes it, so
each such escape leaks one thread for the life of lineworker. This is an accepted limit of the same
kind. The remedy is an isolating runner: in a Job, the stage that runs the commands has no
credential mounted and its processes end with its container
([An isolated runner](#an-isolated-runner-kubernetes-job); not run against a real cluster yet).

Before the push the repository's default branch is read again (the plan's read is also kept in the
task): if it is now the pull request's branch, or cannot be read, nothing is pushed. A change of
the default branch between that read and the push itself is not caught; branch protection on the
default branch is what stops a push there.

Not verified against a real forge: the push was tested against a local bare repository, and the
remote's address and authentication by their values only. GitHub documents
`x-access-token:TOKEN` for installation tokens; for Gitea it is unverified, hence
`allow_gitea`.

### Repair with a model

Built for two cases, opt-in per repository: a conflict, and (opted in separately) the failed
required checks of a head ([Red checks](#red-checks-with-a-model), below). A repository adds a `[repository.repair.model]` table to its repair section, and the file has a
top-level `[model]` (see [Model access](#model-access)):

```toml
[model]
api_key_file = "/etc/lineworker/anthropic-key"  # or ANTHROPIC_API_KEY

[[repository]]
name = "acme/shop"
[repository.repair]
fast_check = ["cargo", "check", "--locked"]     # required
# regenerable/regenerate: optional with a model; without them every conflict goes to the model
[repository.repair.model]
# model = "haiku"            # a run whose result reports another model is a failure
# max_turns = 20
# timeout_secs = 900
# cases = ["conflict"]       # what the model repairs; "red" adds failed checks, "threads" review-bot threads
# max_diff_bytes = 60000     # of the conflict diff (or the checks' logs) in the prompt; at most 65536
# attempts_per_head = 1      # failed runs on one head before the hand-off
# per_pull_per_day = 2
# per_day = 5                # on the repository's open pull requests
# allowed_paths = []         # empty: any path that is not denied
# deny_paths = [".github/", "**/*.pem", "**/.env*"]  # replaces the default
```

**Which conflicts.** The repair without a model goes first where the repository regenerates
files; a head it records `why=unfit` (a conflict outside `regenerable`), or every conflict of a
repository without `regenerable`, goes to `model_repair_decision` (`src/model_repair_decide.rs`,
pure). It refuses what the repair without a model refuses (Gitea without `allow_gitea`, the
default branch or the base, a fork, a branch name git could misread, a working session, which
is told as before), a pull request whose author a subscription does not serve
(`ModelSection::permits`), a head it pushed from, a head handed to a person, a head the model
said it could not resolve (then: the hand-off), and spent limits (`attempts_per_head`, then the
hand-off; `per_pull_per_day` and `per_day`, then the hand-off "the repairs of the day are
spent"; then `[model] repairs_per_day`, the same hand-off, see
[A daily limit across repositories](#a-daily-limit-across-repositories)). A usage limit holds
every model run (below).

**The claim of a model repair and its circuit breaker (#209).** A repair claims the branch
before the model starts only where `repair_coordination` is on, holds it for as long as the run
lives (the model's `timeout_secs`, or the Job's deadline; no separate timeout) and always
releases it. The release comment says the outcome: the commit pushed, or "nothing was pushed:
`<outcome>`" with the label of the repair log (`failed`, `timed_out`, `check_failed`,
`no_change`, ...). `[repository.repair.model] disable_after_failures` (default 3; 0: off)
switches model repair off for a repository when its last N attempts in a row pushed nothing,
counted from the repair log (an attempt that did not start, hit a usage limit or a refused
credential, or lost its head to a push is passed over; a push or an answered thread ends the
count), so it survives restarts and needs `[model] store_file`. The pull request is handed
over with "model repair is switched off for this repository", and the stats page says it once per
repository. Only attempts of the last 24 hours count, so it comes back by itself a day after the
last failed attempt (and the owner can set `disable_after_failures = 0` to turn it off). Why the first attempts pushed nothing is not analysed here.

**A daily limit across repositories.** `per_day` counts the markers on one repository's open
pull requests, so every repository spends its own budget and a repair on a pull request that
was closed since is forgotten. `[model] repairs_per_day` caps the model repairs (both cases)
of the whole installation, every repository and forge, within 24 hours (rolling, like
`per_day`). It is counted in the state store
([ADR 0001](adr/0001-planner-executor-state.md)), not in markers, so closing and reopening a
pull request does not give a run back:

```toml
[model]
repairs_per_day = 20                          # unset (the default): no such limit
store_file = "/var/lib/lineworker/store.tsv"  # required with repairs_per_day
```

- `tokens_per_day` and `cost_usd_per_day` (unset: no limit) cap what the runs spent instead of how
  many there were (a red-checks repair with long logs costs many times a small conflict). Before
  a model run is planned the pass reads the repair log of the last 24 hours
  ([`model_budget`](../src/model_budget.rs)); at or above a limit the pull request is handed over
  as "the repairs of the day are spent", like `repairs_per_day`. A run's spend is known only
  when it returns, so **one run can overshoot the limit**; the next one does not start. A log
  that cannot be read holds every model run (fail closed). Both need `store_file`; the stats
  page shows the spend against them.
- A model run is recorded in the store when the executor returns from it and it started: a
  pushed, a failed and an unresolved run all count, and so does one that stopped at a usage
  limit. A run left out for a configuration problem (a credential that cannot be read, a Job
  runner outside a cluster) never started and is not counted; recording before the start would
  let such a problem, retried every pass, spend the installation's budget. Nor is an attempt
  that failed fetching, checking out or merging before the model ran (no model report): it
  spent no model time. Its `model-repair` marker is still written, so `attempts_per_head`,
  `per_pull_per_day` and `per_day` still bound a failure that repeats. It is recorded at
  the time the run returned (the executor's clock), so a long run does not age out of the
  window early. The price: a run cut off with lineworker's process, while the model works or
  between the run's return and its record, is not recorded, and the next run may spend again.
- Before each repository the pass reads what is left; a model repair planned earlier in the
  same pass counts too. When nothing is left, the pull request is handed to a person with "the
  repairs of the day are spent", as for `per_day`.
- The repair without a model is not counted: it costs nothing.
- Fail closed: before each repository the store must be readable and writable (a probe file
  is created in its directory and removed). When it is not (a missing directory, a read-only
  volume, an unreadable file), no model repair starts and nothing is written to the pull
  requests (they wait, as for a usage limit); the run reports it once and fails. A run the
  store still cannot record is a failure of that repository's pass, and no further model
  repair starts for the rest of the pass, in that repository or the next ones (they wait, as
  above), so the slot it could not record is not spent again.
- The file (`src/store.rs`, `FileStore`) holds one `key<TAB>time` line per use. Every record
  rewrites it through a new temporary file beside it (a unique name created exclusively, so it
  never opens an existing file or follows a link, and a name a crash left behind is skipped for
  a fresh one; mode 0600; synced, then renamed), keeping
  only the last 24 hours, so it stays small. A missing file in an existing directory is an
  empty store (the first run); a missing directory is an error. `store_file` may not be a
  symbolic link: it is refused rather than replaced. A line that cannot be read (torn or
  edited) is left out. The store's directory must be writable by lineworker only: whoever can
  change it can change the count. It holds no
  secret, only keys such as `model_repair` and `acme/shop#7:writes` with times.
- One lineworker per file: two processes writing it at once can lose a use. A CronJob needs
  `concurrencyPolicy: Forbid` and a volume that survives runs (a PersistentVolumeClaim) mounted
  where `store_file` points; with an `emptyDir` every run starts from an empty store and the
  limit holds only within one pass. `serve` needs the same volume to keep the count across a
  restart.

**The attempt** (`src/model_repair.rs`, through the `Workspace` trait and a `ModelRunner`):

1. Fetch and check out the branch at the decided head, merge the base without committing, read
   the conflicting files and `git diff` of the conflicted merge.
2. Stage the conflicting files as they are (markers and all) and seal the state, as the repair
   without a model does.
3. Run the model (`src/model_run.rs`, `LocalClaude`): `claude -p --output-format json --model M
   --max-turns N --tools Read,Edit,Write,Glob,Grep --allowedTools Read,Edit,Write,Glob,Grep
   --restricted --safe-mode --strict-mcp-config --no-session-persistence
   --disable-slash-commands`, in the working copy, for at most `timeout_secs`. The prompt
   (`src/model_prompt.rs`) is a fixed template on standard input, never in argv: the rules, then
   the conflicting files and the conflict diff (cut at `max_diff_bytes` with a marker) between
   one `BEGIN DATA` and one `END DATA` line, labelled as data that may look like instructions and
   must never be followed. `--restricted` removes the tools that run code and the network tools,
   ignores the working copy's settings and confines the file tools to the working copy;
   `--safe-mode` drops its `CLAUDE.md`, hooks, skills and MCP servers. The model ends its answer
   with `LINEWORKER: RESOLVED` or `LINEWORKER: UNRESOLVED <reason>`.
4. Read its final JSON (`src/model_usage.rs`): an error, a usage limit, another model than the
   configured one, or no `RESOLVED` line: nothing more runs. `UNRESOLVED`: nothing is pushed and
   the head goes to a person. Before any of that, every file of the working copy (tracked or not,
   allowed by the path policy or not, `.git` included; only git's object store is skipped) is
   searched for the model's credential, as it is, trimmed and in base64 (the Job's search,
   `src/secret_scan.rs`): a hit ends the attempt as `unresolved` with the file's path, a search
   that fails ends it as failed, and nothing more runs.
5. Run `fast_check` with the cleaned environment of the repository's commands (no forge token,
   no model credential), then the checks of the repair without a model: the seal's state, only
   the paths that differ, untracked ones included; every one must be allowed by
   `allowed_paths` and not denied by `deny_paths` (compared without case and without a leading
   `./`; no `..`, nothing in `.git`), none may be a symlink, lie under a symlinked directory or
   be a submodule, and no conflicting file may still hold a conflict marker. Exactly those paths
   are staged.
6. Commit the merge, read the default branch again, claim the branch, push (never forced),
   release, as the repair without a model does. A run that hits a usage limit closes the
   process's gate: model repairs planned later in the same pass do not start.
7. Post one comment, the record: `<!-- lineworker: model-repair [case=red] from=HEAD
   pushed=SHA|none [why=unresolved|usage-limit] [until=UNIX] -->` (`case=red` only for red
   checks; a marker without a case is a conflict's), what was done, the fast check's result
   (the end of its output, scrubbed like the repair without a model's), and the usage line.

**The model does not run the fast check itself.** The issue asked for a tool that runs the
configured fast check; it is left out on purpose: a shell tool would run the pull request's
code with the model's credential in its environment. lineworker runs the check afterwards, and
the prompt says so.

**Credentials.** The API key (`api_key_file`, else `ANTHROPIC_API_KEY`) or the subscription token
(`token_file`, else `CLAUDE_CODE_OAUTH_TOKEN`) is read at each run and given to the `claude` child
only through its environment, as that one variable, next to the allow-listed variables of the
repository's commands and a fresh, empty home of its own (removed afterwards). It is never in an
argument, a log or a comment; the child's output is redacted of it. The repository's commands
never get it.

**Usage limits.** When the run reports a usage limit (`… usage limit reached|<unix time>`, or a
sentence such as `… resets 3pm`, or an API rate limit), nothing is pushed, and the comment
records `why=usage-limit until=…`: the time the answer gave, or, when it gives none that can be
read, one hour from now (said in the comment). Until then no model run starts in the
repository (every open pull request's markers are read) or in the process (`serve` and a `run`
over several repositories keep the latest reset). Such a run is not a failed attempt.

**A dry run** prints the model, the tools, the limits, the size of the prompt without the diff
and the diff's cap (never the prompt), and an estimate at list price: from `max_turns`, assuming
every turn reads 40 thousand tokens (from the cache or not) and writes 2 thousand, with the
price table in `src/model_usage.rs` (`PRICES`, last updated 2026-11-03; the Haiku cache-read
price is assumed). It is an estimate, not a bound.

#### Red checks with a model

Only where the repository's `[repository.repair.model]` says `cases = ["conflict", "red"]` (the
default, `["conflict"]`, keeps an existing configuration as it was). It shares everything with
the conflict case: the `[model]` access, the limits and their counters (`attempts_per_head`,
`per_pull_per_day` and `per_day` count the `model-repair` markers of both cases together), the
usage-limit gate checked before each run, the paths policy, the claim and release, the fresh
read of the default branch before the push, and the rules for a credential that cannot be read
or is refused. A head is never repaired twice, whatever the case of the first run.

**Which pull requests.** One that is red (a required check of its head failed) and that
lineworker would act on by itself (quiet long enough, the default branch not red, no working
session: a session is told as before). The order with the other flows is kept: a failure of
the infrastructure gets its one rerun first, without a model; the model is asked only when every
failed required check is the change's (`model_repair_decision` with `Case::RedChecks`:
`NotAChangeFailure` otherwise, then the hand-off as before), and never for a fork, the default
branch or the base, or a head handed to a person in this class.

**The logs.** Planned only for such a head, the end of the log of every failed required check is
read through the forge's reader (`Forge::check_log`: GitHub Actions' job log, its last 64 KiB).
When a log cannot be read (a status of another system with no job log, an answer the forge
refuses, an empty log) or more than three required checks failed, no model runs: the pull
request goes to a person, and the hand-off says why ("lineworker could not read the failed
check's log", or "too many failed checks to repair automatically"; `failed_logs` returns a
`LogProblem`, mapped to the hand-off's reason). Without the red case the hand-off says the model
repair is set up for the repository but did not take the pull request (without `[repository.repair.model]`
it says a repair "needs a model, and model repair is not set up for this repository"). In the
prompt the logs are data, between the same `BEGIN DATA` and `END DATA` lines, with the names
of the failed checks; together they keep at most `max_diff_bytes`, shared among the checks,
and each keeps its end (where a log says what failed) after a `[truncated: N earlier bytes]`
marker.

**The attempt.** The workspace checks out the head and merges nothing; the state is sealed as
for a conflict. The model is told to fix in the code what the logs show, never to weaken, skip
or delete tests or checks, and to end with the same `RESOLVED` or `UNRESOLVED` line. Then, as
for a conflict: `fast_check` with the cleaned environment, the seal's state, only the paths that
differ (none at all is a failure: nothing to push), every one allowed and not denied, no
symlink and no submodule; exactly those paths are staged and **one ordinary commit** (not a
merge) is made on top of the head, pushed (never forced) under a claim, and one comment
records it with `case=red`, the files, the fast check's result and the usage line. lineworker
runs the fast check, not the model: the model has no shell.

Out of this case: a pull request the queue removed (class "removed"), and paths a repository
marks as sensitive (a diagnosis only, planned).

**Review threads (`cases = ["threads"]`, GitHub only, local runner only).** For a green pull
request held by unresolved threads of the `review_bots` (class "unresolved threads"; "not
reviewed" stays a hand-off), the model gets, for each of at most 10 threads, its file, line and
the text of its first comment, between the same `BEGIN DATA` / `END DATA` fence as data (the text
is cut to `max_diff_bytes` shared among the threads; a thread's node id is never in the prompt).
Per thread the model either fixes the code, or leaves it and says why the finding is no problem,
with one answer line `LINEWORKER: THREAD <n> FIXED <what changed>` or
`LINEWORKER: THREAD <n> NOT-A-PROBLEM <why>`, and ends with `LINEWORKER: RESOLVED` (or
`UNRESOLVED` and the reason). Everything else is as for red checks: one attempt per head, the
same `per_pull_per_day` / `per_day` / `[model] repairs_per_day` budgets, claim, isolation,
`deny_paths`, the fast check run by lineworker, the marker `model-repair case=threads`
(a hand-off made before the case existed, `no automatic fix`, does not hold the model back).
If the model changed files, one commit is pushed on the head (only if the fast check passes and
the paths are allowed); if it changed nothing, no check runs and nothing is pushed. After that
lineworker, not the model, resolves a thread through GraphQL (`addPullRequestReviewThreadReply`
with the evidence, then `resolveReviewThread`) only when its answer line is there and carries
evidence: `FIXED` counts only after a push, `NOT-A-PROBLEM` also without one. A failed run
resolves nothing. Threads left open are named with their text in the result comment, and the
pull request is handed over as before once the head's attempt is spent. Gitea has no review
threads, so the case does nothing there, and a repository with a Kubernetes Job runner hands the
threads over as before (the Job path does not carry threads yet). The reply is posted with the
model's evidence without `@` pings and rendered links, and the token or App needs write access to
pull requests (a reply and a resolve are pull request writes). At most 10 threads go into one
run: with more, the rest stay open for a person once the head's attempt is spent.

**Checked against real runs** (Claude Code 2.1.322, `haiku`, 2026-12-12; fixtures in
`src/testdata/claude_result_*.json`, ids replaced). Every flag above, `--max-turns` included,
and the prompt on standard input are accepted (an unknown option is refused before anything
runs). A result is one JSON object: `modelUsage` is keyed by the full model id
(`claude-haiku-5-5`, which the alias `haiku` matches), with `inputTokens`, `outputTokens`,
`cacheReadInputTokens`, `cacheCreationInputTokens` and `costUSD`; `total_cost_usd`,
`num_turns`, `duration_api_ms` and `result` are as read. A conflict two sides can both keep was
resolved in three turns with no marker left and a passing check ($0.0012); a contradictory one
was declined with `LINEWORKER: UNRESOLVED` ($0.0011). Haiku's costs follow the price table with
cache reads at $0.01 per million tokens and cache writes (one-hour) at twice the input price. A
failed login is an error with `subtype` "success", `duration_api_ms` 0 and no `modelUsage`.

**The child's login.** The child runs with an empty home, so the owner's interactive login
(kept in the real home and the keychain) is not seen: such a run answers "Not logged in". The
child authenticates only through the variable lineworker passes from `[model]`
(`CLAUDE_CODE_OAUTH_TOKEN` from `token_file`, the token of `claude setup-token`, or
`ANTHROPIC_API_KEY`). A run authenticated that way has not been tried yet. Not captured either:
the text of a usage limit.

**A credential that cannot be read** (a missing or empty file, an unset variable) **or that is
refused** (an error result naming a failed login, an invalid key or a 401, the phrases of
`model_usage::AUTH_FAILURES`, from a run that reached no model: no API time, no tokens, no
model; a phrase alone may be the pull request's text echoed) is a problem of the configuration: nothing is pushed, recorded,
commented or handed over, and no attempt is spent; the first
pass of a process reports `config: the model cannot run: …` and fails, later passes say "a
configuration problem reported before" quietly.

### An isolated runner (Kubernetes Job)

**Status: built; tested with fakes and on local git, not run against a real cluster.** The Job's
manifest and its task are `src/repair_job.rs` (pure), the stages inside the Job `lineworker
repair-job` (`src/repair_stage.rs`; an example image in `deploy/repair-job`), the controller's
side `src/repair_job_run.rs` behind a `JobApi` trait (`src/kube.rs`), whose client in a cluster is
`src/kube_http.rs`. lineworker starts Jobs only when it runs in a cluster (it finds the API from
`KUBERNETES_SERVICE_HOST` and its service account's files); elsewhere a repository that names
this runner fails closed: its repair is a configuration problem (said once per repository and
process, as an unreadable model credential is), nothing of it runs in lineworker's process, no
attempt is recorded and nothing is handed over. A dry run says where the repair would run.
Without the table the repair runs in lineworker's process, as before.

By default a repair runs the pull request's code (the regeneration and the fast check) as
lineworker's own user (see the residual risk above). A repository can name a Kubernetes Job per
attempt instead, in its repair section:

```toml
[repository.repair.runner]
kind = "kubernetes-job"           # or "local", the default without this table
image = "registry.example/acme/shop-repair:1.4"  # or …@sha256:<64 hex>; the repository's CI toolchain, git, claude, lineworker
namespace = "lineworker-repair"
model_secret = "shop-repair-model" # a Secret with the key `token`; required with [repository.repair.model]
# fetch_token = true               # a private repository: a read token per attempt (GitHub App only)
# deadline_secs = …                # the whole Job; default: 2 × timeout_secs + the model's timeout_secs + 600
# cpu = "2"                        # limits, and the same requests
# memory = "4Gi"
# work_size = "10Gi"               # the working copy's emptyDir
# scratch_size = "2Gi"             # each stage's own emptyDir: its home and caches
# ttl_secs = 600                   # a finished Job is deleted after this (at least 60)
# uid = 65532                      # the user and group of the Job, never 0
```

The configuration is checked at start: an unknown kind or key, a missing namespace, an image that
is not a valid reference or not pinned (a digest, `@sha256:` and 64 lower-case hexadecimal
digits, a tag before it allowed, or a tag other than `latest`; path components in lower case,
a tag of `[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}`; the tag is read after the last `/`, so
`host:5000/img` has none and is refused, `img:one:two` is refused too; a bracketed IPv6
registry host such as `[::1]:5000` is not supported and is refused), names
Kubernetes refuses, a model repair without `model_secret` (or a `model_secret` without one), a
deadline not longer than the commands and the model may take, timeouts or sizes so large they
cannot be added up, `uid = 0`, a TTL below 60 seconds, a deadline above what an int64 holds or a TTL above an
int32 (the types Kubernetes reads them as), a CPU or memory quantity Kubernetes cannot
read, or a `work_size` or `scratch_size` that is not a whole size (`10Gi`, `512Mi`, `1G`) is an
error; `kind = "local"` takes no other key. **A Job runner on a Gitea repository is an error**: a
Gitea token cannot yet be scoped to one repository for a Job, so repair on Gitea stays in
lineworker's process (and off unless `allow_gitea`). `fetch_token = true` needs a GitHub App
(`[github.app]` or the forge's `app`).

**What runs in the Job: the whole attempt, not single commands.** Running only the repository's
commands in a Job while lineworker keeps the working copy would need a volume both pods mount at
once (a ReadWriteMany volume, or lineworker on the same node), for every attempt; the working
copy would also cross the boundary twice. Instead the Job clones the branch itself and runs the
attempt through a subcommand of the same binary, `lineworker repair-job <stage>`, one container
per stage in one pod. The stages are init containers, so they run one after another, and each
mounts only what it needs:

| Stage | Runs | Mounts | Credential |
|-------|------|--------|------------|
| `fetch` | clone the branch and the base, check the head, merge, take the base's side (no regeneration), seal | `work`, `state` | the attempt's read token, with `fetch_token` |
| `model` | only with a model: Claude Code as today (`--restricted`, no shell), the prompt built in the Job | `work`, `state` | `model_secret` |
| `commands` | `regenerate`, `fast_check`: **the pull request's code** | `work`, `out` | none |
| `finish` | check the seal, commit, write the result (lineworker checks the paths) | `work`, `state` and `out` read-only | none |

`work` is the working copy (an emptyDir with `work_size` as its limit), `state` the seal and the
model's report (the commands never see it), `out` the commands' results (both 64Mi); every stage
also has a scratch emptyDir of its own (`scratch_size`) for its home and temporary files, so the
model's home is never the commands' home. Every emptyDir has a size limit, and every container's
ephemeral storage (request and limit) is all of them together plus 1 GiB for logs. These limits
are best effort: the kubelet enforces them only where it can measure the storage (local
ephemeral storage on a supported layout, with its periodic scan or the file system's project
quotas), and then by evicting the pod some time after a limit is passed, a failed attempt. On a
node where it cannot measure, or between two scans, the pull request's code can still fill the
node's disk; keep the node's ephemeral storage separate from what matters, or watch it. A credential is a file of a Secret volume with only its `token` key, mounted
read-only (mode 0440) into the one stage that needs it, at `/var/run/lineworker/fetch` or
`/var/run/lineworker/model`; it is never an environment variable, an argument or part of the
task. The stage that runs the pull request's code has none: unlike in lineworker's process, it
cannot read a credential by its path, because none is mounted in its container, and when it
ends, every process it started ends with its container.

**The read token of a private repository.** With `fetch_token = true`, lineworker mints a GitHub
App installation token for this one repository with `contents: read` only, per attempt, and
writes it into a Secret named `<job name>-fetch` (key `token`). The order: lineworker creates the
Job first, then the Secret with an `ownerReference` to the live Job (its `uid`), so Kubernetes
deletes the Secret with the Job; lineworker deletes it after the attempt anyway. The pod cannot
start before the Secret exists, because its Secret volume is not optional: the kubelet holds the
pod (`ContainerCreating`) and retries the mount; no container starts and nothing has to wait in
code. If the Secret cannot be created, lineworker deletes the Job (no attempt is recorded); a
Secret that never comes ends with the Job's deadline. The token is never in the task, the Job's
manifest, an argument, a log or a comment; it expires within an hour on its own.

**The Job never pushes.** lineworker keeps its push: the forge token never reaches the Job, and a
repository that is public needs no credential in the Job but the model's. The `finish` stage
prints one result line (the outcome, the fast check's status and the end of its output, the
model's report as Claude Code wrote it, and a `git bundle` of the commit); lineworker reads the
`finish` container's log with a byte limit, imports the bundle into its own working copy (fetched
and merged as today; nothing from the Job runs there), and checks everything again before it
pushes: the commit's parents (the head, and the base for a merge), and the paths that differ from
its own resolved merge against `regenerable` or the model's path policy, symlinks, submodules
and conflict markers. Then it commits that tree under its own message and author, reads the
default branch again, claims, pushes (never forced), releases and comments, as today. So the
claim stays right before the push, and nothing the Job made reaches the branch unchecked. The
fast check's verdict is the pull request's code's own, as it is today; the checks after it are
lineworker's.

**How the stages hand over.** `fetch` writes the state (the seal, the conflicting files, the
conflict diff for the model, or the outcome of an attempt that ended there) to `/state/state.json`;
`model` adds the model's report, judged as in lineworker's process (a usage limit, a refused
credential, another model, `UNRESOLVED`), and then searches every file of the working copy
(tracked or not, allowed by the path policy or not, `.git` included; only git's object store is
skipped) for the model's credential: as it is, trimmed, and in base64 (standard and URL-safe, at
any offset). A credential found ends the attempt as `unresolved` with the file's path, whatever
the model answered, so it never reaches the bundle. The last stage before the commands writes a marker,
`/work/.git/lineworker-ready`, when they may run: the commands stage reads that one file and
nothing else of the earlier stages, runs the regeneration (without a model) and the fast check,
and writes their status and the end of their output to `/out/commands.json`. `finish` checks the
seal, stages what changed, commits it and prints the result line: `LINEWORKER-RESULT ` and JSON
(version 1) with the outcome (`ready` with the commit, `unfit`, `unresolved`, `usage-limit`,
`unauthenticated` or `failed` with a stage), the files, the fast check's status and end of output
(scrubbed like a comment's, its last 8000 bytes), the model's report (its answer cut to its last
4000 bytes and scrubbed, the verdict kept; its model and subtype at most 100 characters) and the commit as a `git bundle` without the history of the head and
the base, in base64, at most 4 MiB (a larger change fails the attempt). Reasons are cut to their
last line, scrubbed, at most 500 characters. A list of files shows its first 50 paths, each cut
to 200 characters (`…` marks a cut one), then `…and N more`; lineworker takes the paths that
count from the bundle, not from this list. So the line beside the bundle stays within 256 KiB
whatever the texts hold, and lineworker reads at most the bundle's base64 and that. A stage exits non-zero only when it cannot read its
task or write its files; the read token is given to git only in its environment, and no stage
prints a credential.

**The task** (`JobTask`, version 1) is JSON in the variable `LINEWORKER_TASK`, at most 120 KiB:
the repository, the pull request's number, the remote's address (refused if it holds
credentials), the branch, the head, the base, the case, `regenerable`, `regenerate`,
`fast_check`, `timeout_secs`, the model's limits and path policy and the name of the variable its
credential goes in (only for a repair with a model: a repair without one carries no model, and
its Job has no model stage, even in a repository that also repairs with one), and the failed
checks' logs for red checks. Each container gets only its own part of it (`stage_task`; the
fields it does not read are empty): `fetch` the remote, the refs, `regenerable` and the model;
`model` the refs, the logs, `fast_check` and the model; `commands` only `regenerate` (without a
model), `fast_check` and `timeout_secs`; `finish` the head and the base. The pull request's code
runs as the same user as every stage and can read its own container's environment, so it sees no
log, nothing of the model's prompt and no remote. Every stage gets exactly
`LINEWORKER_TASK`, `HOME` and `TMPDIR`, and `GIT_CONFIG_COUNT=1`, `GIT_CONFIG_KEY_0=safe.directory`,
`GIT_CONFIG_VALUE_0=/work`; `enableServiceLinks` is off, so the namespace's service
variables are not added either. The work volume is not owned by the stage's user (an emptyDir
belongs to root, with `fsGroup` as its group), and git refuses such a working copy as of
"dubious ownership" unless it is a safe directory. lineworker's own git commands do not inherit
the environment, so they set `safe.directory` to their working copy themselves, in git's
command-scope configuration, which git counts as protected; the repository's commands get
no `GIT_CONFIG_*`. A stage refuses a task of another version.

**The pod**: no service-account token (`automountServiceAccountToken: false`), `runAsNonRoot`
with `uid` as its user, group and `fsGroup`, the runtime's default seccomp profile, every
container without privilege escalation, with all capabilities dropped and a read-only root file
system (only the emptyDirs are writable), no host network, process namespace or path, CPU and
memory and ephemeral-storage limits equal to the requests, `restartPolicy: Never`, `backoffLimit: 0` (a failed attempt
is not retried by Kubernetes), `activeDeadlineSeconds` and `ttlSecondsAfterFinished`. The Job is
named `lw-repair-<tag of the repository>-<number>-<time>` (base 36; the tag a 64-bit hash of the
repository's name, the time in seconds; at most 51 characters, so that `<job name>-fetch` is a
DNS label too; two names are the same only for one tag, number and second) and annotated
with the repository, the pull request and the head.

**Failure modes.** An attempt that fails the ordinary way (a conflict outside `regenerable`, a
failed check, a path the policy refuses) ends `finish` normally with that outcome, recorded as
today. A stage that crashes, runs out of memory or its emptyDir, or a Job past its deadline is a
failed attempt at that stage (`why` from the pod's status and the container's termination
message, at most 4 KiB, scrubbed like a check's output); a result line that is missing, larger
than its limit or not of the task's version is a failed attempt too. A Job that cannot be
created (the API refuses, a quota) is not the pull request's problem: no attempt is recorded.
lineworker deletes the Job once it has read it; the TTL is the backstop.

**The controller's flow** (`src/repair_job_run.rs`), one attempt, every error failing closed:

1. Jobs an earlier run left are deleted: the pods of the repair namespace with the Job's label
   that are older than the deadline plus 12 minutes name them (lineworker stopped between
   creating a Job and deleting it); their Secrets go too. A Job that never got a pod ends by its
   deadline and its TTL.
2. The Job is created; then, with `fetch_token`, the read token is minted (`POST
   /app/installations/{id}/access_tokens` with `repositories: [<name>]` and `permissions:
   {contents: read}`; GitHub's answer, read with a 1 MiB limit, must name that repository alone by
   its full name (owner and name, without case) and no permission but `contents: read` and
   `metadata: read`, or the token is refused) and its Secret created with an
   `ownerReference` to the Job's `uid`. A refusal of either deletes the Job and records nothing.
3. lineworker asks for the Job's state every 10 seconds until a `Complete` or `Failed`
   condition, or until its deadline and 2 minutes more (then the attempt failed at the `job`
   stage); three failed reads in a row fail it too. A failed Job names the stage whose container
   failed and why, from the pod's status. A complete one has its result read from the `finish`
   container's log with `limitBytes` just above the result's limit.
4. The read token's Secret and the Job are deleted (the Job with its pods), whatever happened;
   a deletion that fails is said in the report line, and the attempt stands.
5. A result that is `ready` from a repair with a model has its model report judged again, as in
   lineworker's process (a usage limit, a refused credential, an error, another model than the
   configured one, no `RESOLVED`); a result without a report is refused. Then it is checked in
   lineworker's own working copy, where nothing of the repository runs: the branch at the decided head (with lineworker's own push token), the same
   merge prepared (the base's side of regenerable conflicts, or the conflicts staged as they are
   for a model), sealed; the bundle is verified and fetched (`fetch.fsckObjects`), and its commit
   must have exactly HEAD and, in a merge, MERGE_HEAD as parents; its tree is then read into the
   index and the working copy. What differs from the seal must keep to `regenerable` (without a
   model) or the model's path policy, hold no symlink or submodule and no conflict marker, and no
   form of the read token or the push token (the search of [How the stages hand
   over](#an-isolated-runner-kubernetes-job)). lineworker commits that tree under its own message
   and author, reads the default branch again, claims, pushes (never forced) and releases, as in
   its process. Another outcome (`unfit`, `unresolved`, a usage limit, a failed stage) is
   recorded as the same outcome in lineworker's process is: the same markers and comments, the
   same limits, one report line. A refused model credential is a configuration problem.

**What the deployment provides**: a namespace for repairs only; the image of each repository
(its CI image with `git`, `claude` and the `lineworker` binary of the same version as the
controller); the model's Secret; the controller's RBAC; and a NetworkPolicy. The controller's
rights are a Role in that namespace, nothing cluster-wide: Jobs and Secrets to create, read and
delete, and Pods and their logs to read (the result is the `finish` container's log, the reason
of a failed stage the pod's status):

```yaml
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata: {name: lineworker-repair, namespace: lineworker-repair}
rules:
  - apiGroups: [batch]
    resources: [jobs]
    verbs: [create, get, delete]
  - apiGroups: [""]
    resources: [secrets]
    verbs: [create, get, delete]
  - apiGroups: [""]
    resources: [pods]
    verbs: [get, list]
  - apiGroups: [""]
    resources: [pods/log]
    verbs: [get]
```

Bound with a RoleBinding to lineworker's own service account (in its own namespace). Jobs are
not listed: the stale ones are found through their pods. With `get` on Secrets in that namespace
lineworker can read every Secret there, the model's Secret included: so the namespace must hold
nothing but the repair Jobs, their read tokens and the model's Secret, never a credential of
anything else. (Kubernetes cannot grant `get` on Secrets by a name prefix; `create` cannot be
limited by name at all.)

**The network is the deployment's concern**, and lineworker cannot check it. A pod-level policy
cannot tell the stages apart, so the Job's egress is what its stages need together: the forge,
the model's API and the package registries of the fast check. The deployer must allow exactly
those, by address or with the FQDN policy of the cluster's CNI where it has one (Cilium's
`toFQDNs`, Calico's domain names), and must block the address of the cluster's own API endpoint,
the cloud metadata address (`169.254.169.254`) and the cluster's other services. A plain
NetworkPolicy that allows HTTPS to the internet does **not** block an API server reachable on a
public address, nor anything else public. A skeleton to fill in (DNS, then only the listed
addresses; the `cidr` lines are placeholders, not an allow-list that is safe as written):

```yaml
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: lineworker-repair, namespace: lineworker-repair}
spec:
  podSelector: {matchLabels: {app.kubernetes.io/name: lineworker-repair}}
  policyTypes: [Ingress, Egress]
  egress:
    - ports: [{port: 53, protocol: UDP}, {port: 53, protocol: TCP}]
      to: [{namespaceSelector: {}, podSelector: {matchLabels: {k8s-app: kube-dns}}}]
    - ports: [{port: 443, protocol: TCP}]
      to:
        - ipBlock: {cidr: 192.0.2.0/24}     # the forge's addresses (placeholder)
        - ipBlock: {cidr: 198.51.100.0/24}  # the model API's addresses (placeholder)
        - ipBlock: {cidr: 203.0.113.0/24}   # the registries' addresses (placeholder)
```

**What a Job does not isolate.** Without a NetworkPolicy the pull request's code can reach the
cluster's network, its API endpoint and the internet; with one it can still reach whatever the
policy allows, and a policy that allows public HTTPS wholesale also allows a publicly reachable
API endpoint. It holds no credential to use there (no service-account token, no forge token). It can change the working copy, and so what
`finish` commits, the fast check's verdict and the end of its output; lineworker checks the
commit, not the verdict. The model stage holds the model's credential while it reads the pull
request's text, as today (no shell, no network tools): the credential is in the environment of
the `claude` process and in its mounted file. `--restricted` confines the file tools to the
working copy (checked with Claude Code 2.1.322: a `Read` of a path outside it, or of a symlink in
it that points outside, is refused), so the model has no tool that reads the file or the
process's environment; if it learned its credential some other way and wrote it into the working
copy, the search after the model ends the attempt. The search knows only the forms above: a
credential written in another encoding, or carried out in the model's answer, is not caught. The
real limit is the credential's own scope: give the Job a model credential used for nothing else,
with a spending limit, that can be revoked on its own. The disk limits are only as good as the
node's measurement of ephemeral storage (see above). The image is trusted: whoever can push it
runs code next to the model's credential. The Kubernetes node and its runtime are the boundary;
a container escape is out of scope.

An error of the Kubernetes API quotes its status and its message, never the answer: the
message has the service account's token blanked out, then every word that may be a secret, at
most 300 characters. A refused request that carried a Secret (the read token) quotes only the
status and the API's `reason` and `code`, never the message, which could reflect a part of it.

**What is verified, and what is not.** Verified with fakes: the order (the Job before its
Secret, the Secret owned by the Job's `uid`), the Secret and the Job deleted after a success, a
failed stage, a timeout and a refused Secret, no token in the Job's manifest, the report or a
comment, a bundle on other parents or outside the path policy or holding a known token never
pushed, the push only in lineworker, and no command of the repository run in lineworker's
process. Verified on local git: the stages in order (a conflict repaired, its bundle accepted by
`git bundle verify`) and lineworker adopting such a bundle, and refusing one on other parents.
The in-cluster client's paths, errors (an echoed token blanked) and setup are unit-tested; its
calls were never made against a real API server (it speaks TLS to the cluster's CA only, so the
tests do not run a server for it). The request that mints the read token was sent to a local
test server: its body names one repository and `contents: read`, and an answer larger than
1 MiB or scoped otherwise is refused. CI builds the example image and runs its tools as the Job would (user
65532, read-only root file system). **Not done:** no Job was started in a real cluster, the
manifests were not checked with `kubectl apply --dry-run=server`, the RBAC example was not
applied, a stage with a real model in a Job was not run, and the scoped read token was not
minted against GitHub.

### Review (optional)

Built: opt-in with `review = true` on a `[[repository]]` (default off); `src/review.rs`.

Once per head commit of an open pull request that is not a draft, not Dependabot's, not a release
(a title that starts with one of the repository's `release_titles`, `wip:`, `draft:`) and has no
label that keeps lineworker away (`lineworker: off`). The pull request's branch is checked out
at its head in the clean workspace of the repair, and a model gets `git diff origin/BASE...HEAD`
(cut at `max_diff_bytes`, in the data block, with the title and the branch names) and the three
tools `Read`, `Glob`, `Grep`: no shell, no network, nothing that writes. The prompt asks for
findings a reader can act on (a bug, a security problem, a broken rule of the repository's
`AGENTS.md` or `CLAUDE.md`), each as a line `LINEWORKER: FINDING <high|medium|low> <path>:<line>
<text>`, at most ten, no style remark a linter already makes, and not to read or quote files
under the `deny_paths`. Lines with another confidence, an absolute path or a `..` path are
dropped. An answer ends with `LINEWORKER: RESOLVED` (reviewed; no finding line means none was
found) or `LINEWORKER: UNRESOLVED <why>`.

It is written as one ordinary comment of lineworker's account (the only forge write the step
has, [`Write::Comment`]), so it cannot approve, request changes or block anything, and repair never
reads it. The comment starts with a marker `<!-- lineworker: review head=SHA findings=N -->`;
the next pass reads it back and reviews no head that has one. The model's words are scrubbed of
lines that look like secrets and of pings and links, as a repair's thread replies are.

What it reuses, and so what limits it: `[repository.repair.model]` for the model, `max_turns`,
`timeout_secs`, `max_diff_bytes`, `deny_paths`, `per_day` and the subscription rule of `[model]`
(`personal_use`, `subscription_authors`); `[model]` for the credential and for `repairs_per_day`,
`tokens_per_day` and `cost_usd_per_day`, which count reviews like repairs (a review's run is
recorded in the store and its tokens and cost in the repair log, with `case` `review`); the usage
limit (a review hitting it is noted in a marker `why=usage-limit until=T`, which is not a review of
the head, so the head is reviewed after the reset); the isolation of the child, the allow-listed
environment and the search of the working copy for the credential (a copy that holds it discards
the review). The circuit breaker of the repository (`disable_after_failures`) holds reviews, and
reviews do not count in its streak, so a failing review never switches repair off. A configuration
that cannot review (`review = true` without `[repository.repair.model]` or `[model]`; a Job runner
where lineworker cannot reach the Kubernetes API) is refused at start or reported every pass as a
configuration problem.

In a Kubernetes Job (`[repository.repair.runner] kind = "kubernetes-job"`; `src/review_job.rs`).
The review of a repository whose repair names that runner runs in the Job of
[An isolated runner](#an-isolated-runner-kubernetes-job), read-only:

- lineworker takes the diff in its own workspace (as for a review in its process: nothing of the
  repository runs there, the files of `deny_paths` are cut out of it), builds the prompt, and the
  Job gets that prompt and the branch at its head. Its `fetch` stage checks the branch out with the
  read token (a GitHub App token for this repository, `contents: read`, as for a repair; `fetch_token
  = true`); its `model` stage runs `claude` with `Read`, `Glob`, `Grep` and the model's Secret, and
  searches the working copy for the credential. There is no `commands` stage (nothing of the pull
  request runs), no commit and no bundle: `finish` prints the model's report as the result
  (`outcome` `answered`).
- The Job never gets a token that writes, and lineworker never gives it the push token (the
  remote's address in its task has no credentials). lineworker reads the answer, judges it again as
  for a repair (a usage limit, a refused credential, another model, `UNRESOLVED`), discards an
  answer that holds a token it read or pushes with, and writes the one comment itself.
- The isolation, the limits (`deadline_secs`, resources, `max_turns`, `timeout_secs`, the size of
  the task) and the label of the Job are those of a repair; stale Jobs are cleaned the same way.
  The result's answer is bounded as a repair's (its last 4000 bytes, secrets scrubbed), so the
  findings that do not fit are lost, the most important first.
- A Job that cannot be created or started is not the pull request's problem: no comment, the next
  pass tries again. A Job that ran and failed is the head's note, as in lineworker's process.
- Outside a cluster a review that names a Job runner fails as a configuration problem; nothing of
  it runs in lineworker's process. Not run in a real cluster; tested with fakes of the API and the
  workspace.

Decisions made where the issue left room, each the smallest safe choice:

- A head is reviewed once whatever came of it. A run that gave no review (a timeout, `UNRESOLVED`,
  another model, a leaked credential) is noted in the same marker with `why=failed`, so a paid
  run is not repeated on the head. A run that failed before the model started (checkout, diff)
  writes nothing and is tried again next pass: it cost nothing.
- The workspace holds the pull request's head, not the default branch: a read-only model needs
  the changed files at their new state, and the diff alone does not show the callers.
- By default the review is one comment of the issue kind, findings with `path:line` in text.
  With `review_inline = true` (default false, GitHub) it is a pull request review instead
  (`POST /pulls/N/reviews`, `commit_id` the reviewed head, `event` always `COMMENT`, never
  `APPROVE` or `REQUEST_CHANGES`; [`Write::Review`]). A line GitHub does not take makes it
  refuse the whole review (422), so only a finding whose `path:line` lies inside a hunk of the
  diff the model got (new side, parsed by `diff_lines`; denied files are not in it) becomes an
  inline comment; the others, and those without a line, stay in the review body, which is the
  usual comment text. The marker is in the review body, and the GitHub snapshot reads review
  bodies of lineworker's own account as it reads comments, so a head is still reviewed once. If
  GitHub refuses the review for any reason, the ordinary comment is written instead, so the
  marker is written once per head. A review with no inline comment is the ordinary comment.
  Gitea has no such review: its adapter writes `Write::Review` as one comment that holds the
  inline findings as a list.
- A fork's pull request is not reviewed (the repository's token cannot fetch it).
- There is no claim and no notice to the author's session: nothing is pushed, so nothing can
  race with a person.
- One extra read of the repository per pass; a pass without `apply` only says what it would
  review.

Not verified against a real model or a real repository: see the pull request.

## The first slice

Conflict repair, end to end, is built first: it is the smallest thing that removes the hours people
see.

1. The detector for the classes **Conflict** and **Not queued**, with the check of the default branch
   (a conflict repair on a red default branch is wasted) and the stop of the requeue loop.
2. Conflicts in generated files resolved without a model (built: [Repair without a
   model](#repair-without-a-model)).
3. The repair for other conflicts (built: [Repair with a model](#repair-with-a-model)).

Then the other classes, the repair of a red default branch, and review.

## Adapters

Everything specific to one setup is an adapter chosen in configuration:

| Concern | First adapters |
| --- | --- |
| Forge | GitHub, Gitea (then GitLab) |
| Review bots | none (default); a repository names the bots whose threads block, for example Kilo Code Review |
| Merge queue | none (default), GitHub merge queue or auto-merge, a queue that reacts to a label (any forge); examples of others: a queue that reacts to a scheduled merge (such as `gitea-mq`) |
| Runner of a repair | a local process (built: `ModelRunner`, `LocalClaude`); a container or a Kubernetes Job ([#154](https://github.com/ansromanov/lineworker/issues/154)) |
| Notifier | none (default); chappe, a generic webhook (both built) |
| Model access | a Claude subscription token or an API key; the model is configuration |

## Running without a notifier

(This is also "running without chappe": chappe is one notifier, the webhook another.)

A notifier is optional, and `none` is the default. With `none` (for example, no `[chappe]`
section), lineworker writes only to the forge. What changes compared with a notifier such as chappe:

- **No check of who works on a branch.** lineworker acts as soon as a pull request has been in
  one class for the quiet time (10 minutes) with no new commit and no comment from its author.
  Besides the skipped drafts and `WIP:` titles, that rule is the only guard against acting on a branch someone is working on. Where agents or
  people work on branches for long stretches without pushing, the quiet time is too short: use
  a notifier that knows who works on a branch, or a longer `quiet_secs`.
- **A hand-over is one marked comment and one label** on the forge. No message goes anywhere
  else, so the author sees it only if they watch the pull request.
- **A red default branch appears only in the report.** No message, no issue yet.
- **The claim of a repair** is the forge comment alone. Nobody's
  board shows it.
- **An unreachable notifier cannot fail a run**, because none is asked.

### A generic webhook

`[webhook]` posts JSON to a URL, so any chat or bus can be plugged in without chappe (choose one
of the two notifiers):

```toml
[webhook]
url_file = "/secrets/webhook-url"   # the URL often holds a secret: it is read from a file
# wait_secs = 600
# digest_secs = 3600    # send owner-stage pull requests once an hour (default)
```

`[chappe] digest_secs` sends owner-stage entries as a notice with reason `digest`, no pull and no
head. Empty intervals send no owner message. Chappe's daily limit is one per bot every 20 hours;
a refusal is printed and, for a 429, retried only after one more period. Its notice fields allow
300 and 200 characters (500 together): the digest carries the leading entries that fit, a single
entry that is too long is sent truncated with its `repo#number` and link, and the entries left
over stay pending for the next digest; use the webhook when the full list is needed.

The body is `{event, repository, pull, head, reason, what, why, link, text}` (`text` is `what` and
`why` joined, ready for a chat). It sends only **hand-overs**: they already carry one marker
comment per head, so a repeat on the next run writes nothing. A webhook cannot answer "told
before" the way chappe does, so **a red default branch is not sent** (it stays in the report), and
it does not know who works on a branch, so no author is told first and the quiet time applies as
without a notifier. The same on GitHub and Gitea. Once a state store that survives runs exists
(ADR 0001), lineworker can deduplicate the red-default-branch notice for every notifier and the
webhook can carry it.

## Configuration

One TOML file, given with `--config FILE`, holds what differs per repository; without it every
repository gets the defaults. A misspelt key is an error, not a silent default.

```toml
label = "lineworker: needs a person"   # act mode: the label of a hand-off
merge_method = "squash"                # how a queued pull request is merged
review_bots = ["review-bot"]           # the default of every repository below
release_titles = ["release:"]          # title prefixes of release pull requests; replaces the built-in release-tool titles, [] = none
release_labels = ["release-pr"]        # labels of release pull requests; replaces "autorelease: pending", [] = none
fail_on_repository_error = true        # false: a failing repository does not fail the run
repair_coordination = "off"            # off | ask | idle-only: who may be fixing a pull request before a model repair starts
repair_ask_secs = 900                  # ask: a told session has this long to answer
repair_offer_secs = 900                # ask: an offer to the developers stays open this long
repair_idle_secs = 14400               # ask without chappe, idle-only: repair only after this long with no activity

[[repository]]
name = "acme/deploy"
forge = "github"                       # or "gitea" (GITEA_URL)
skip_title_prefixes = ["deploy:"]      # added to WIP:, Draft: and release titles
merge_method = "merge"                 # this repository only
merge_queue = "forge"                  # none | forge (GitHub's own, the default there) | gitea-mq (Gitea only; Gitea's default is none) | label
# queue_label = "queue"                # with merge_queue = "label" only: the label of the queue
review_bots = ["review-bot"]           # whose unresolved threads block; none by default
review_marker = "<!-- code-review: done -->" # an author's comment once reviewed; off by default
direct_push_authors = ["fluxcdbot"]                  # account, commit author name or e-mail
direct_push_subjects = ["chore(*): update image to *"] # the whole subject; * is any text
quiet_secs = 600                       # wait before repairs and hand-overs
main_red_enabled = false               # opt in to red default-branch hand-over and proposal
main_red_wait_secs = 600               # wait after the red head before a model proposal
not_queued_secs = 3600                 # optional longer wait before queueing a green pull request
infrastructure_fast_failure_secs = 1                  # less than; default 2, 0 is off
infrastructure_jobs = ["*setup*"]                     # check names that only prepare a runner
infrastructure_log_patterns = ["registry unavailable"] # added to the built-in texts
chappe_project = "deploy"              # with [chappe]; default the repository's name in lowercase
repair_coordination = "ask"            # this repository only (also repair_*_secs); the file's is the default

[chappe]                               # optional; without it the notifier is `none`
url = "https://chappe.example.com"
token_file = "/etc/lineworker/chappe-token" # the steward's token, never an argument
wait_secs = 600                        # how long a told working session gets (default 600)
offer_secs = 3600                      # nobody on the branch: offered to the developers this long
                                       # before the hand-over (default 3600, 0 hands over at once)
handover_after_secs = 14400            # offered: handed over only after this long with no new
                                       # push (default 14400, 0 no wait beyond offer_secs)

[github]
account = "lineworker-bot"             # the account the token acts as; only needed when the
                                       # token cannot read /user (an app's login is known)

[gitea]
account = "lineworker"                 # likewise for Gitea

[github.app]                           # optional; wins over GITHUB_TOKEN when both are set
app_id = 123456
private_key_file = "/etc/lineworker/github-app/private-key.pem" # never an argument
```

### Exit codes

`lineworker run` goes through every repository, and a failure of one (a 404 for a repository the
token cannot see, a refused connection, a failed write) does not stop the others. It is printed
to stderr, and at the end one line says `N of M repositories failed`. The exit code is `1` when
any repository failed, so a scheduler (a Kubernetes Job, a systemd unit) notices. With
`fail_on_repository_error = false` the same lines are printed and the exit code is `0`; use it
where a standing failure of one repository should not mark every run as failed (a Kubernetes
Job in the `Failed` state). An unusable configuration is exit code `2` either way.

### Forge servers

A repository names its forge with `forge = "<name>"`. Without a `[[forge]]` section `github` and
`gitea` are the environment's: GitHub with `GITHUB_TOKEN` (or the `[github]` section), Gitea at
`GITEA_URL` with `GITEA_TOKEN`. A `[[forge]]` names one more server, so one run can serve several:

```toml
[[forge]]
name = "home"                          # what a repository's `forge` says
kind = "gitea"                         # or "github"
url = "https://git.example.com"        # Gitea's address, or GitHub Enterprise's API address
token_file = "/etc/lineworker/home-token"  # never an argument
account = "lineworker"                 # the account the token acts as; only its markers are trusted

[[forge]]
name = "ghe"
kind = "github"
url = "https://ghe.example.com/api/v3"
[forge.app]                            # a GitHub App instead of a token_file
app_id = 7
private_key_file = "/etc/lineworker/ghe-key.pem"

[[repository]]
name = "team/service"
forge = "home"
```

A name is unique and cannot be `github` or `gitea` for the other kind. Without `url` a Gitea
server uses `GITEA_URL`, and without `token_file` the environment's token is used. An app is
GitHub only and excludes `token_file`. `lineworker scan` still reads the environment only.

### Discovering repositories

A `[[forge]]` with `owners` serves every repository of those users or organizations, so the list
does not have to be kept by hand:

```toml
[[forge]]
name = "org"
kind = "github"
owners = ["acme", "bob"]
include = ["acme/*", "bob/tool-*"]     # optional: only these (`*` is any text, no case)
exclude = ["acme/legacy-*"]            # optional: never these
# include_archived, include_forks and include_mirrors (false) switch the skipped ones on

[[repository]]
name = "acme/shop"                     # a name: serve it (also without owners), with these settings
merge_method = "merge"

[[repository]]
name = "acme/*"                        # a pattern: settings for every repository it matches
quiet_secs = 1800
```

With a GitHub App the app's scope is the list: `discover = "installations"` serves every
repository the app is installed on (the same `include`, `exclude` and `include_*` apply; `owners`
and an app together are refused):

```toml
[[forge]]
name = "mine"
kind = "github"
discover = "installations"
[forge.app]
app_id = 123
private_key_file = "/secrets/app.pem"
```

Archived repositories, forks and mirrors are skipped by default. An entry with a name is a
repository that is served and has its own settings; an entry with a pattern serves nothing and
sets up whatever it matches, and the entry of the same name wins over it. A repository is served
once, on the first forge that has it (the entries of the file first). A merge queue of the wrong
kind in a pattern entry is ignored. A listing that fails is one error, counted like a failing
repository; the other owners are still served. An organization is read first, a user when there is
no such organization.

### A label queue

```toml
[[repository]]
name = "acme/shop"
merge_queue = "label"
queue_label = "queue"
```

Many merge queues and merge bots react to a label. With `merge_queue = "label"` lineworker
queues a green pull request that nobody queued by adding `queue_label`, on any forge, and a pull
request carrying that label (compared without case, whoever added it) counts as queued; the
forge's own word (auto-merge, `gitea-mq` statuses) does not count for that repository. Adding a
label merges nothing, so a pull request the forge could merge as it is gets the label too: the
queue merges it, not lineworker.

Before the label it writes a record, `queued head=SHA` (a marked comment, or the check run with
`state = "checks"`). A head with that record and without the label is one the queue took the
label off (it failed there, or a person removed it): it counts as removed from the queue and is
not labelled again, so a queue that drops the label is not fed the same head in a loop. As with
any queue, it goes back in once when the default branch was fixed after the record; otherwise it
is handled like any other removal from the queue (today: handed to a person). A new push starts
over. When the label went is not read: the record's time
stands for the removal. A comment command was the other way to feed such a queue; it was left
out because there is no reliable way to read back whether the queue took it.

### State in a check run (GitHub)

```toml
state = "checks"   # default "comments"
```

By default lineworker's records (a rerun was asked, the author's session was told, a head was
put into a label queue, a stuck pull request was offered to the developers) are hidden
marker comments on the pull request. With `state = "checks"` on GitHub they go into one check
run named `lineworker` on the head commit, so the conversation that other people read stays
clean. A hand-over to a person stays a comment: a person must see it, and it marks the pull
request for good (it is read by head, like a record). Records are read back from the check runs
of the head created by lineworker's own app (matched by the app's slug), the same way marked
comments are trusted only from lineworker's own account, so another app cannot forge a record.
Each record is stamped with the time it was written, because a check run is edited in place.

It needs the GitHub App with the **Checks: write** permission (a token cannot create check runs
as an app), and a configuration without an app is refused at start. A run that is `neutral` and
named `lineworker` is skipped when the checks of a pull request are read, so lineworker's own
record never counts as a check of the change. Records written earlier as comments are still read.

Gitea: not supported, comments stay. A Gitea commit status has only a short description and no
body, so it cannot carry a record, and Gitea has no check runs in its API. This is a GitHub-only
feature, by the forge priority (GitHub first, Gitea second): the Gitea adapter ignores `state`.

Not verified against GitHub itself: the create/update requests are covered by tests of their
bodies and of reading back, not by a real App (none of Checks: write was available).

### Metrics and `serve`

`lineworker serve --config FILE [--apply] [--interval 5m] [--listen 127.0.0.1:9464]` runs the same
pass on a timer (the configuration is read again each pass; a broken one at start exits 2, later
it is a failed pass and the last picture stays) and serves HTTP: `/metrics` (Prometheus text),
`/healthz` (200 until the first pass starts and while the last start is at most three intervals
old, else 503) and `/` (the stats page: the stuck pull requests now with their age, last action and who was
told, each distinct problem once with first and last seen and its count of passes, recent passes
with only their new errors, a row per repository, recent actions with links and the reason of a
failure, API requests with the `403`s and `404`s by endpoint, and rate limits, and the
configuration with secrets as file names only; all of it pure functions of what the passes
recorded; server-rendered, no
script, read-only, refreshes itself every 30 s; it keeps the last 50 passes and 200 actions in
memory and a repository that left the configuration leaves it after the next pass). The page has no authentication of its
own, so a `--listen` address that is not loopback is refused without `--allow-remote`; behind a
proxy that authenticates, add the flag. `lineworker run --metrics-file PATH` writes the same
metrics after the run (atomically) for node-exporter's textfile collector. The server is a few
dozen lines over `std::net` (GET and HEAD, a read timeout, 16 KiB of head, 16 connections), with
no dependency; see [ADR 0002](adr/0002-observability-and-serve-mode.md).

The metrics: `lineworker_build_info{version,mode}`, `lineworker_passes_total{outcome}` (`ok` is a
pass with no failed repository), `lineworker_pass_duration_seconds` (histogram),
`lineworker_last_pass_success_timestamp_seconds`, `lineworker_repositories_failed`,
`lineworker_pull_requests{repo,class}` (the classes are `healthy`, `skipped`, `conflict`,
`removed`, `red`, `not-queued`, `threads`, `not-reviewed`, `awaiting-review`; a repository that fails, or is
removed from the configuration, has no series until it is read again), `lineworker_actions_total{action,outcome}` (`planned` in every pass, `done`, `failed`,
`refused` or `skipped` when applying), `lineworker_forge_requests_total{forge,status,conditional}`,
`lineworker_forge_requests_refused_total{forge,status,endpoint}` (the `403` and `404` answers; the
endpoint is the method and a path template such as `GET /repos/{r}/branch_protections/{branch}`, so
the label stays bounded),
`lineworker_notifications_total{notifier,outcome}`, `lineworker_rate_limit_remaining{forge,owner}`
and `lineworker_rate_limit_waits_total{forge,outcome}`. Labels are bounded (names from the
configuration and fixed sets), never pull request numbers, users or branches. Counters live in
the process: a `run` has them for its one pass only.

### Conditional requests

```toml
cache_file = "/var/lib/lineworker/cache.json"
```

With `cache_file`, lineworker remembers the `ETag` and body of each read in that file, sends
`If-None-Match` on the next run, and uses the remembered body on `304 Not Modified`. On GitHub a
`304` does not count against the primary rate limit, so a second run over unchanged repositories
costs mostly 304s (measured on two small public repositories with a token: 22 requests for the
first run, 5 for the second; the rest are GraphQL reads, which GitHub does not answer with an
ETag). Every run ends with a line that shows the saving: `lineworker: cache: 29 of 30 conditional reads
were 304; requests used: 32` (from `lineworker_forge_requests_total`, see [ADR
0002](adr/0002-observability-and-serve-mode.md); every answer counts, a rate-limited one that is
waited out too, and a request that got no answer is `status="error"`; `cache: off` is printed without
`cache_file`).

The file keeps only the entries a run used, holds at most 32 MiB, and a missing or damaged
file is an empty cache. The key includes a hash of the token, so two tokens never share an answer.
Nothing is cached without the key, so an ordinary run is unchanged.

The file must survive runs: a CronJob needs a volume (a PersistentVolumeClaim) mounted where
`cache_file` points; with an `emptyDir` every run starts empty and nothing is saved. Gitea: the
same code runs, but whether a Gitea server sends `ETag` on its API answers was not verified, and
without one nothing is cached.

### Authenticating to GitHub

`GITHUB_TOKEN` (or `GH_TOKEN`) serves a single-owner setup. A fine-grained token has one resource
owner, so it cannot cover, say, a user and an organization at once, and a personal token makes
lineworker act *as its owner* (its comments carry `author_association: OWNER`, which an owner's
review marker also has). For several owners use a **GitHub App** (`[github.app]`):

1. Create the app (Settings → Developer settings → GitHub Apps → New GitHub App). No webhook
   (untick Active), no callback. Repository permissions: Metadata read, Contents read, Pull requests
   read and write, Issues read and write, Actions read and write, Checks read, Commit statuses read.
   "Where can this app be installed": any account if it serves several owners.
2. Generate a private key (a `.pem`) and note the App ID.
3. Install the app on every owner whose repositories lineworker serves (all repositories or the
   selected ones).
4. Give lineworker the App ID and the key file in the configuration, as above. The key is read
   from the file; it is never logged, and nothing is passed as an argument.

Per run, for each GitHub repository lineworker signs a JWT (RS256, valid for under ten minutes)
with the key, finds the repository's installation (`GET /repos/{repo}/installation`), exchanges it
for an installation token (`POST /app/installations/{id}/access_tokens`) and keeps that token for
the other repositories of the installation until five minutes before it expires. Comments and
labels appear as `<slug>[bot]`, and only that account's markers are trusted. A repository where
the app is not installed is reported on stderr and skipped; it does not fail the run. Gitea
repositories still use `GITEA_TOKEN`. `lineworker scan` reads no configuration for the app: it keeps using
`GITHUB_TOKEN`.

## Budget and limits

- One repair or review at a time; repair before review.
- At most three repairs per pull request per day and one per head commit; a daily cap on reviews.
  Built for the repair without a model, as `[repository.repair]` keys counted from the `repair`
  markers on the pull requests (so a restart forgets nothing): `attempts_per_head` (2),
  `per_pull_per_day` (3) and `per_day` (10, over the repository's open pull requests only: a
  repair on a pull request that was closed since is not counted).
- A time limit and a turn limit on every run. Built for the repair with a model, as
  `[repository.repair.model]` keys counted from the `model-repair` markers: `attempts_per_head`
  (1), `per_pull_per_day` (2), `per_day` (5, open pull requests only), `max_turns` (20),
  `timeout_secs` (900), `max_diff_bytes` (60000). Across every repository and forge, closed pull
  requests included: `[model] repairs_per_day` (no limit by default), counted in the state store
  (`store_file`), see [A daily limit across repositories](#a-daily-limit-across-repositories).
- When the model reports a usage limit, nothing starts until the reset time it reports (built;
  one hour when it cannot be read).
- With a subscription, no run starts at or above the configured shares of the five-hour and
  weekly limits, so that the owner's own sessions keep room (built, #182; see
  [Shares of a subscription's limits](#shares-of-a-subscriptions-limits)).

## Usage accounting

Every run reports what it spent, from the final JSON of `claude -p --output-format json`: the model
actually used (a run on another model is a failure), input, output and cache tokens, turns, wall
time, the list-price equivalent, and the error if any. A run reads at least the system prompt and
tool descriptions of Claude Code, about 30 thousand tokens mostly from the cache, so runs are few
and long rather than many and short. The comment of a run ends with one line, for example
`haiku · 14 turns · 410k tokens (395k from cache) · $0.21 at list price`, and the totals are exposed
as metrics. Built for the repair with a model: the model is the one that wrote the most tokens
(Claude Code may use a small model in the background), the tokens are summed over the models of
the run, and the price is `total_cost_usd` as Claude Code reports it. The metrics are
`lineworker_model_runs_total{step,outcome}`, `lineworker_model_tokens_total{step,kind}` and
`lineworker_model_cost_usd_total{step}`. Every repair attempt is also one record (repository,
pull request, head, case, model, outcome, duration, tokens by kind, cost when the model reported
it), carried back by both runners in the report (`src/repair_log.rs`): the pass logs it beside the
state store (`<store_file>.repairs.jsonl`, the latest 500), counts it in
`lineworker_repairs_total{repository,case,outcome,model}`,
`lineworker_repair_tokens_total{repository,model,kind}`,
`lineworker_repair_cost_usd_total{repository,model}` and `lineworker_repair_duration_seconds`, and
shows it in the stats page's repairs section with the day's and the week's totals against
`repairs_per_day`.

## Trust

- The pull request's text, diff, CI logs and comments are data. The prompts say so (a red
  check's log is fenced like a conflict diff and cut to a set size), and the tools
  of a run cannot reach anything beyond the branch (`--restricted`: file tools only, confined to
  the working copy; no shell, no network; the working copy's agent settings, hooks, MCP servers
  and instruction files are not loaded). The model never runs the repository's commands.
- The forge token of a repair can push to branches and comment; branch protection keeps it out of
  the default branch, and lineworker never pushes to the default branch or a pull request's base
  itself. The review account can only comment.
- The repository's commands of a repair (regeneration, the fast check) are lineworker's
  configuration, but they run the pull request's code: they get no token.
- A run gets no other secret and, where the runner allows it, network access only to the forge,
  the model API and the package registries the fast check needs. In lineworker's process that is
  not enforced (the residual risk of [Repair without a model](#repair-without-a-model)); in a
  Kubernetes Job the commands' stage holds no credential, and the network is only as limited
  as the deployment's NetworkPolicy makes it ([An isolated runner](#an-isolated-runner-kubernetes-job), not
  run against a real cluster yet).

## Model access

Claude Code runs headless with either an API key or a subscription token (`claude setup-token`).
Before relying on a subscription for unattended runs, read Anthropic's current terms for your plan:
a subscription is meant for individual use, and routing other people's requests through it is not
allowed. An API key is supported as a first-class option, and nothing else depends on which one is
used.

```toml
[model]
auth = "api_key"                  # the default: ANTHROPIC_API_KEY, or the key in api_key_file
# api_key_file = "/secrets/anthropic-key"

# A subscription is an explicit personal mode, for your own pull requests only:
# auth = "subscription"
# personal_use = true             # required: you state it is individual use
# subscription_authors = ["me"]   # required: only these authors' pull requests use it
# subscription_max_share_5h = 0.8    # keep 20 % of the five-hour window free for me
# subscription_max_share_week = 0.9  # and 10 % of the weekly one

# Optional: model repairs across every repository within 24 hours, counted in a file.
# repairs_per_day = 20
# tokens_per_day = 2000000        # tokens the repair log shows for the last 24 hours
# cost_usd_per_day = 5.0          # list-price dollars the models reported (needs store_file)
# store_file = "/var/lib/lineworker/store.tsv"
```

The configuration is checked at start: `subscription` without `personal_use = true` or without
`subscription_authors` is refused, and so are subscription settings next to an API key. A model
step asks `ModelSection::permits(author)` and leaves a pull request by anyone else alone (the
repair with a model does), so a deployment cannot route other people's pull requests through a
subscription by mistake. The subscription token is read from `token_file`, else
`CLAUDE_CODE_OAUTH_TOKEN`; `token_file` next to an API key is refused. Check [Anthropic's terms](https://www.anthropic.com/legal/consumer-terms)
for your plan.

### Shares of a subscription's limits

With `auth = "subscription"`, `subscription_max_share_5h` and `subscription_max_share_week`
(0 < x <= 1, refused with an API key, checked at start) keep room for the owner's own sessions:
a model repair does not start while that window's usage is at or above the share.

```toml
subscription_max_share_5h = 0.8     # unset: no guard on the five-hour window
subscription_max_share_week = 0.9
```

- **Where the usage comes from.** Claude Code's `--output-format json` result carries no limit
  information. `--output-format stream-json --verbose` emits a `rate_limit_event` whose
  `rate_limit_info.unifiedWindows.five_hour` and `.seven_day` hold `utilization` (the fraction
  used) and `resetsAt` (unix seconds), read from the `anthropic-ratelimit-unified-*` headers
  (checked against Claude Code 2.1.337 with a real subscription run; the fixture is
  `src/testdata/claude_stream_rate_limit.jsonl`). The event is sent with a model response, so
  lineworker reads it with one tiny probe turn (`ModelRunner::usage`, "Reply with the word ok.",
  the configured model, one turn) right before a repair, and uses it only for that decision:
  nothing is stored, so a stale reading cannot hold or release a run. The probe costs a few
  tokens of the subscription per repair that gets that far.
- **The decision** is the pure `model_share::may_start(usage, shares)`: each configured share
  must have room; if not, the run waits for the window's reset (the later one when both are
  full). It is left out like a usage limit: no claim, no comment, no attempt counted, the report
  says why.
- **Fail closed.** With a share set, a probe that fails, times out, prints no event, or reports
  no window for a configured share holds the run (the report says "unknown" and why).
- **Not covered.** A repair in a Kubernetes Job runs the model in the cluster and cannot read the
  usage: the configuration is refused at start when shares are set and a repository uses the
  Job runner. The usage is account-wide, so the owner's own interactive sessions are what it
  sees. Not verified here: the exact set of Claude Code versions and plans whose event carries
  `unifiedWindows` (an older version fails closed), and the probe through the real `LocalClaude`
  with a `setup-token` credential (the same command line was run with the owner's login).

## Known gaps

What a public tool needs and lineworker does not have yet. Each is a direction, not a promise.
What earlier versions of this list named and is now built: several forge servers (`[[forge]]`),
discovery of repositories (`owners`, installations), neutral defaults (no review bots, notifier
`none`, `gitea-mq` only as an explicit `merge_queue`), marker trust that fails closed, a webhook
notifier, a `[model]` access section, conditional requests, state in a check run, and deployment
examples in `deploy/`.

**Repair of conflicts only.** A conflict only in files a repository regenerates is repaired
without a model, and other conflicts with Claude Code headless, where the repository opts in;
failing checks are handed over (their repair with a model is the next step of #34). The repair
with a model was not run against a real model yet. The budgets of a repository's repairs are
counted over its open pull requests only; the model repairs of the whole installation can be
capped with `[model] repairs_per_day` (a file store, one process per file), and a subscription's
five-hour and weekly limits can keep a share free (local runner only); a usage-limit reset seen in one
repository holds the others only within one process. The model and the fast check run as
lineworker's own user, in its working copy, with no isolation beyond Claude Code's
`--restricted` mode and the scrubbed environment; a Kubernetes Job per attempt is built
but not run against a real cluster yet ([An isolated runner](#an-isolated-runner-kubernetes-job)). Repair on Gitea is
off until verified (`allow_gitea`). The report of `scan` and `run` does not know a repository's
repair settings: for a second attempt on a head it says "would hand it to a person (a repair from
this head did not fix it)" while the plan line below it says "would repair the conflict"; the
plan line is what happens. See the roadmap.

**A run is one synchronous pass.** It reads, plans and writes in one process, and its only
state is the marked comments on pull requests (or a check run on GitHub). A repair with a model
needs more: a runner interface (local process, container, Kubernetes Job), and explicit state for
budgets and locks: one repair at a time, per-day caps, shares of a subscription's limits.
Comments alone cannot be locked or counted atomically.

**Adapters are choices in configuration, not plugins.** The core asks small interfaces, but a new
merge queue, notifier or review bot needs code in this repository: the notifiers are chappe and
the webhook, and the claim's lock form belongs to the notifier (only chappe's is `agent-lock`).
The Gitea reader recognises `gitea-mq` statuses and removal comments only for a repository
configured with `merge_queue = "gitea-mq"`; elsewhere they are ordinary checks and comments.

**The webhook does not carry a red default branch.** lineworker has no state that survives runs,
so it cannot send that notice once per red period; only chappe, which answers "told before", does.

**Polling only.** A read that fails to connect (refused, reset, aborted) is repeated up to three times, after 0.5, 1 and 2 seconds: a pod that has just started can be refused for a second or two until its NetworkPolicy is programmed. A read that is rate limited (429, or 403 with `Retry-After` or `x-ratelimit-remaining: 0`) waits for what the forge says (`Retry-After` as seconds or an HTTP date (RFC 9110), measured from now, with a date already past waiting one second, or the reset time), at most 60 seconds and three times; a longer limit fails that repository with the time it lifts, instead of the run sitting idle until its deadline. Writes are never repeated. Reads are conditional when `cache_file` is set (see [Conditional requests](#conditional-requests)); without it every run reads everything again. A long list of repositories costs the API budget of the whole installation.

**State as comments is noisy on other people's projects.** Marked comments are fine for a
homelab and unwelcome in a project that others read. On GitHub, `state = "checks"` keeps the
state in one check run per head instead (it needs a GitHub App with the Checks write permission),
with comments kept for hand-overs. On Gitea, which has no check runs, comments stay.

## Deliberately not built

- No merging, approving, or changing branch protection.
- No acting on review findings automatically.
- No full slow test suite inside a repair: the merge queue runs it.
- No fallback to a second model.

## Open questions

- How the fix of a red default branch gets ahead of the waiting pull requests: a priority the queue
  honours, pausing the queue, or a person merging it. lineworker does not merge in any case.
- The exact read-only tool list for review on the pinned Claude Code version.

### Awaiting review

A pull request whose only blocker is the required `code-review` check, waiting for the review
marker of its current head (the marker is configured, every other required check is green,
pending or skipped), is class `awaiting-review`, not `red`: a code fix cannot produce a review,
and the author's session has often exited. Another failed required check keeps it `red`.

The decision skips the quiet window and the owner stage. The plan is one non-required notice
`kind: notice`, `to: branch:<project>/<branch>`, reason `awaiting-review`, sent on the first
pass, with no forge comment and no label. chappe takes one notice per pull request, head and
reason (a repeat is `AlreadyTold`), so it is told once per head; a new push is a new notice.
chappe routes it to the live session on the branch, the project's developers, then the
coordinator, never the owner. A server older than the release that knows the reason refuses
it: the error is logged, nothing is sent to the owner, and the notice is tried again on the
next pass. Reviewing the head itself (`review: marker`, #233) and a repeat after a delay are not
part of this class yet.
