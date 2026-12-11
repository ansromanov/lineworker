# lineworker

lineworker keeps pull requests moving: it finds the stuck ones (red, in conflict, out of the merge
queue), repairs what it safely can, and hands the rest to a person. **It never merges, approves,
resolves a review thread, force-pushes or changes branch protection.**

It is for anyone who runs AI agents (or a busy team) that open pull requests on **GitHub** or
**Gitea** and wants the stuck ones noticed without watching them. GitHub is supported first and
Gitea second.

Status: 0.x. Detection, queueing, infrastructure reruns and hand-overs work; repairing a conflict
or a failing check is not built yet (see the [roadmap](roadmap.md)).

- New here? [Getting started](getting-started.md) takes five minutes and writes nothing.
- Running it on a schedule: [Deployment](deployment.md).
- Watching it (Prometheus metrics, a stats page, a Grafana dashboard): [Observability](observability.md).
- Every option: [Configuration reference](configuration.md).
- Why it is built this way: [Design](design.md).
- Questions: [FAQ](faq.md). Code and issues: <https://github.com/ansromanov/lineworker>.
