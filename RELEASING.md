# Releasing

A release is a Git tag. Everything else is done by `.github/workflows/release.yml`.

1. **Choose the version** from the Conventional Commits since the last tag: a `feat` is a minor
   release, a `fix` a patch, a `!` after the type or `BREAKING CHANGE` in the body a major one
   (while the version is `0.x`, a breaking change is a minor release).
2. **Set it** in `Cargo.toml` and run `cargo update --workspace` so that `Cargo.lock` follows.
   Open a pull request with auto-merge (`chore(release): vX.Y.Z`); it merges when CI passes.
3. **Tag the merge commit** and push the tag:

   ```bash
   git tag -a vX.Y.Z -m "vX.Y.Z"
   git push origin vX.Y.Z
   ```

The workflow checks that the tag matches `Cargo.toml`, runs `fmt`, `clippy` and the tests,
builds `lineworker` for Linux (musl, static) and macOS on `x86_64` and `aarch64`, and creates the
GitHub release with `lineworker-<os>-<arch>.tar.gz`, `SHA256SUMS` and notes written by `git-cliff`.

If a job fails, fix the cause and move the tag only if nothing was published; otherwise release
the next patch version.
