# ADR 0001: planner, executor and state store

Status: accepted; steps 2 and 3 done. Issue: #84.

## Context

`lineworker run` is one synchronous pass. `act::run` reads a snapshot, decides, plans writes and
performs them in one function, and the only state between runs is the marked comments on pull
requests. That is enough for the actions that need no model: queueing a green pull request,
rerunning an infrastructure failure once per head, handing a pull request to a person.

Model work (repairing a conflict or a failing check, reviewing) changes the picture:

- it takes minutes, so it needs a runner (a local process, a container, a Kubernetes Job) and
  cannot sit inside the pass;
- the limits in the design (one repair at a time, three per pull request per day, a daily review
  cap, shares of a subscription's limits) need state across runs, and comments on a pull request
  cannot hold counters for the whole account or a lock between two runs;
- a run must be safe to repeat and to overlap with another (a CronJob with `Forbid` helps, a
  laptop does not).

Most of the split already exists in the code: `decide`/`classify`/`plan` are pure, `Writer`,
`Forge` and `Notifier` are traits with fakes. What is missing is that `run` is the only place
where "what to do" and "doing it" meet, that the unit of work is a `Vec<Write>` (forge writes
only), and that there is no state besides comments.

## Decision

Three interfaces, in this order of the data flow.

**Planner** (pure, today's detector and decisions). From a snapshot, the configuration and the
current state it returns a list of *work items*, one per pull request or branch that needs
something, each with the facts the executor needs and an idempotency key (`repo`, `number`,
`head`, `kind`). An item is either a *forge write* (today's `Write`: queue, rerun, label,
comment, notice) or a *model task* (repair, review; not built yet). The planner never talks to
the network; the one read the pass does in the middle (asking the notifier who works on a branch, only for a
pull request lineworker would write about) stays inside the planner for now: moving it into the
snapshot would ask for every pull request.

**Executor** (an interface `Executor::run(item) -> Result<Done, Failed>`). Forge writes run
in-process through `Writer` and `Notifier`, as now. Model tasks go to a runner: a local process,
a container, or a Kubernetes Job, each an implementation. The executor reports `Done`, `Failed`
or `Refused` (the forge said no; the planner's `after_refusal` fallback applies), and for a model
task a handle that a later run can ask about.

**State store** (an interface `Store`: `get`, `put`, `claim`/`release` with an expiry, and a
`usage(key, window)` counter). It holds budgets (repairs per pull request per day, reviews per
day), locks (one repair at a time, one run per repository) and usage. Implementations: a file
(or SQLite) next to the config as the default, a Kubernetes ConfigMap or Lease as an option, and
an in-memory fake for tests. The pull request comments stay the record of what was done *to a
pull request* (so a person reading it sees it, and a lost store loses no hand-over); the store
holds what comments cannot: counters and locks. Losing the store must fail safe: no budget means
spend nothing, no lock means do not start a repair.

`run` becomes: snapshot → planner → for each item, check the store (budget, lock) → executor →
record in the store. A dry run stops after the planner.

## Consequences

- No behaviour change for the no-model actions: the planner is today's `decide` + `plan`, the
  executor is today's `execute`, and the store is not consulted for them (no budget applies).
  The first step moves them behind the interfaces with fakes in the tests and nothing else.
- The store arrives with the first feature that needs it (the repair budget), not before; until
  then the interface has the in-memory implementation and one test double. This avoids a file
  format nobody uses.
- Idempotency stays in two places on purpose: the markers on the pull request (what a person can
  see) and the key in the store (what a rerun of a model task must not repeat).
- A model task is not part of this ADR beyond its place in the interfaces. Which models, how they
  are authenticated and what they may touch is the subject of #85.

## Alternatives considered

- **Keep state only in comments.** Cannot hold a per-account counter or a lock without writing a
  comment on an unrelated pull request. Rejected.
- **A database service.** More to run for a tool whose selling point is that it is a one-shot
  process; a file is enough for one host, a Lease for a cluster.
- **A queue between planner and executor.** Needed only if planning and executing run on different
  hosts; the item list is already serialisable, so a queue can be added later without changing the
  interfaces.

## Steps

1. This ADR.
2. (Done: `pass::plan`, `executor::Executor`, `store::Store`.) Planner returns items; `run` executes them through `Executor` and consults `Store` (in-memory
   and a recording fake in the tests); no behaviour change, all existing tests unchanged.
3. A file-backed `Store` with the first budget. Built as `FileStore` for the limit of model
   repairs across repositories (`[model] repairs_per_day`, #153); the per pull request and per
   repository budgets stay counted from the markers. The trait is `record` and `used`, both
   fallible so that a limit fails closed; `claim`/`release` come with the first lock.
