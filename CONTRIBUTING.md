# Contributing to lineworker

Thanks for helping. Bug reports, feature requests and pull requests are welcome. Please read the
[Code of Conduct](CODE_OF_CONDUCT.md).

- **Bugs and ideas:** open an [issue](https://github.com/ansromanov/lineworker/issues/new/choose).
- **Security problems:** report them privately, see [SECURITY.md](SECURITY.md).
- **Where to start:** issues labelled
  [good first issue](https://github.com/ansromanov/lineworker/labels/good%20first%20issue) are
  small and self-contained; [ROADMAP.md](ROADMAP.md) shows where the project is going.

## Development setup

You need Rust 1.90 or newer ([rustup](https://rustup.rs)) and, optionally,
[just](https://github.com/casey/just).

```bash
git clone https://github.com/ansromanov/lineworker && cd lineworker
just check          # fmt, file size, clippy, tests: the same gate as CI
cargo test          # only the tests
```

Without `just`, run what the `justfile` runs: `cargo fmt --all -- --check`,
`python3 scripts/check-file-size.py`, `cargo clippy --all-targets --locked -- -D warnings` and
`cargo test --locked`.

Fuzzing (the parsers that take outside input) runs weekly in CI; locally, with a nightly
toolchain and `cargo install cargo-fuzz`: `cargo fuzz run config_parse` from the repository root
(targets: `config_parse`, `marker_history`, `infra_log`).

The documentation site (mdBook, `docs/`): `cargo install mdbook --version 0.5.3 --locked`, then
`mdbook serve docs`. It includes `docs/design.md`, the ADRs, `ROADMAP.md` and the `deploy/`
READMEs, so edit those files, not copies.

## How the code is organised

Decisions are pure functions (`classify`, `decide`, `plan`); the network sits behind traits
(`Forge`, `Writer`, `Notifier`, `Executor`, `Store`) with fakes in the tests, so a change to a
decision needs no server. [docs/design.md](docs/design.md) explains the design and
[AGENTS.md](AGENTS.md) holds the conventions in short.

## Making a change

1. Start from an issue (open one if there is none) and say what you plan.
2. Write a failing test first, then the change. Add tests next to the code you change.
3. Keep files under 800 lines, keep the change small and update the documentation in the same
   pull request. A new option needs an example in [docs/design.md](docs/design.md#configuration).
4. GitHub is supported first and Gitea second: build and test the GitHub path, then Gitea, or
   say in the issue and the docs why Gitea cannot do it.
5. Use a [Conventional Commit](https://www.conventionalcommits.org) title for the pull request
   (`feat: …`, `fix: …`, `docs: …`); the changelog and versions are generated from the titles.
   Every change goes through a pull request and CI must pass.

Issue labels show where a task stands: `ready` means a maintainer has reviewed the task and it can
be taken into work; `needs-human-review` means it needs a decision from the maintainer (see the
comment on the issue); `blocked` means it is waiting for something that is not in the issue itself. The "Task" issue template lists what a ready task states: the result,
acceptance criteria, how to verify, dependencies, priority and the model tier.

Do not edit the version or `CHANGELOG.md`: releases are cut by automation from the merged titles
(see [RELEASING.md](RELEASING.md)); a release pull request is opened daily and merged by the
maintainer.

By contributing you agree that your contribution is licensed under the same terms as the project
(MIT OR Apache-2.0).
