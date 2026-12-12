# Getting started

Five minutes, on your repository or someone else's. GitHub first, then Gitea.

## 1. Install

A release binary (Linux and macOS), a container image, or from source; see the
[README](https://github.com/ansromanov/lineworker#install) for the commands.
`lineworker --version` should print the version.

## 2. Look, with nothing written (GitHub)

A public repository can be read without a token (60 requests an hour):

```bash
lineworker scan --github owner/repo
```

With a token (`GITHUB_TOKEN` or `GH_TOKEN`; a fine-grained token needs Metadata, Contents, Pull requests, Checks, Commit statuses and Actions: read, see [Authentication](https://github.com/ansromanov/lineworker#authentication)) the limit is
much higher and private repositories work. The output says, for each open pull request, what
state it is in and what lineworker would do.

## 3. A configuration and a dry run

```toml
# lineworker.toml
[[repository]]
name = "owner/repo"
```

```bash
lineworker run --config lineworker.toml          # prints what it would write; writes nothing
```

Read a dry run for a few days. Then:

```bash
lineworker run --config lineworker.toml --apply  # queues, reruns, labels and comments
```

To serve repositories of several owners, or to have comments come from `lineworker[bot]`, run it
as a GitHub App (`[github.app]`): see the [design](design.md#authenticating-to-github). To
discover repositories instead of listing them, see
[Discovering repositories](design.md#discovering-repositories).

## 4. Gitea

```bash
GITEA_URL=https://gitea.example.com GITEA_TOKEN=... lineworker scan --gitea owner/repo
```

and in the configuration `forge = "gitea"` on the repository. What Gitea cannot do (rerunning a
check has no API) is said in the [design](design.md).

## 5. Run it on a schedule

A run is one stateless pass; see [Deployment](deployment.md) for a Kubernetes `CronJob` and a
systemd timer.
