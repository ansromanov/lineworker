# FAQ

**Will it merge my pull requests?** No. It never merges, approves, resolves a review thread,
force-pushes or changes branch protection. It can put a green pull request into the merge queue
(GitHub auto-merge, or `gitea-mq`), and the queue or you merges it.

**What does it write?** Only with `--apply`: a queue request, a rerun of an infrastructure
failure (once per head), one label and one comment for a hand-over. Every comment starts with a
marker, so a later run reads back what was done and does not repeat it.

**Does it keep a database?** No. State lives in marked comments on the pull requests, so a run
can be repeated, and two runs that overlap do no harm. The optional state store (`[model]
store_file`, see the [ADR](adr.md)) holds budgets, such as the daily limit of model repairs
across repositories, not correctness.

**Can someone stop it by posting a marker?** No: only markers written by lineworker's own account
count. If the account cannot be determined, the repository is refused (`[github] account`).

**Why did it not act on my pull request?** Repairs and hand-overs wait until `quiet_secs` (10
minutes by default) passes with no new commit or comment from its author. A green pull request
nobody queued and an eligible one-time infrastructure rerun act on the next pass, unless
`not_queued_secs` sets a longer queueing wait. It skips drafts, `WIP:` titles, release pull
requests and a person's open "request changes". The dry run says why.

**Does it work with GitHub Enterprise or several Gitea servers?** Yes: `GITHUB_API_URL`, or
`[[forge]]` sections ([Forge servers](design.md#forge-servers)).

**Does it use an LLM?** Not today: detection, queueing and reruns need no model. Repair with a
model is planned; an API key will be the default and a subscription an explicit personal mode
(`[model]`).

**How do I report a security problem?** Privately, through GitHub security advisories; see
`SECURITY.md` in the repository.
