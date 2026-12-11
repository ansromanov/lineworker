# Releasing

Releases are automatic except the decision to publish.

1. After every merge to `main`, `.github/workflows/release-pr.yml` runs `scripts/release-pr.sh`.
   It takes the next version from the Conventional Commits since the last tag (`feat` bumps the
   minor version, `fix` and `perf` the patch version; while the version is `0.x` a breaking change
   bumps the minor version too), writes it with `scripts/set-version.sh`, adds the new section to
   `CHANGELOG.md` with `git-cliff`, and opens or updates the pull request `chore(release): vX.Y.Z`
   whose description is the release notes. With nothing releasable since the last tag there is
   no such pull request.
2. **The owner merges that pull request to publish.** `release-tag.yml` tags the merge commit,
   and the tag starts `.github/workflows/release.yml`, which builds and publishes the release.

Nobody bumps a version, writes release notes or pushes a tag by hand. The workflows use the
repository secret `RELEASE_TOKEN` (a fine-grained token with contents and pull-request write
access): a pull request or tag pushed with the default `GITHUB_TOKEN` starts no workflows.

If `release.yml` fails, fix the cause and re-run it from the Actions tab; release the next patch
version if something was already published.

## What `release.yml` does

The workflow checks that the tag matches `Cargo.toml`, runs `fmt`, `clippy` and the tests,
builds `lineworker` for Linux (musl, static) and macOS on `x86_64` and `aarch64`, and creates the
GitHub release with `lineworker-<os>-<arch>.tar.gz`, `SHA256SUMS` and notes written by `git-cliff`.

It also publishes the container image `ghcr.io/ansromanov/lineworker:<version>` (and `latest`) for
linux/amd64 and linux/arm64, made from the musl binaries of the same run (`deploy/Dockerfile.release`).
The package starts private on its first publish; make it public once in the package settings. The
image does not exist before the first release that contains this workflow.
