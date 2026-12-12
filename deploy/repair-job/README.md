# An image for the repair Job

`Dockerfile` is an example of the image one repository's repair Job runs
(`[repository.repair.runner]` with `kind = "kubernetes-job"`; see
[An isolated runner](https://github.com/ansromanov/lineworker/blob/main/docs/design.md#an-isolated-runner-kubernetes-job)). The Job runs every
stage of an attempt in it, `lineworker repair-job fetch|model|commands|finish`, so it needs:

- the repository's own CI toolchain, for `regenerate` and `fast_check` (the example is Rust);
- `git`;
- the `claude` CLI, for a repair with a model (pinned to the version lineworker's flags were
  checked against);
- the `lineworker` binary, of the same version as the lineworker that starts the Job.

It holds no secret: the model's credential and the read token of a private repository are files
the Job mounts into the one stage that needs each. It runs as user and group 65532 (the Job sets
the same and refuses root) with a read-only root file system; `HOME` and the caches live in the
stage's own emptyDir.

Build it from the repository's root and push it to your registry, then name it by digest:

```sh
docker build -f deploy/repair-job/Dockerfile -t registry.example/acme/shop-repair:1 .
docker push registry.example/acme/shop-repair:1   # then use …@sha256:<digest> in the config
```

**Pin every input for production.** The example names its base images and the claude CLI by
version (`rust:1.100.1-bookworm`, `node:22.22-bookworm-slim`, `@anthropic-ai/claude-code@2.1.322`)
so that it builds as written, but a tag can be moved and the Debian packages it installs are
whatever the mirror serves that day. For an image you run, name each base image by digest and
keep the digests up to date with a tool such as Renovate or Dependabot:

```sh
docker buildx imagetools inspect docker.io/library/rust:1.100.1-bookworm   # prints Digest: sha256:…
# then: FROM docker.io/library/rust:1.100.1-bookworm@sha256:<that digest>
```

Install the claude CLI from a lock file (`npm ci` with a committed `package-lock.json`, whose
integrity hashes npm checks) rather than by version alone, and build from a pinned lineworker
release. The Job's own `image` must be named by digest too (`…@sha256:<digest>`), so that what
runs is exactly what was built.

For another repository, start from the image its CI uses and keep the last stage's `COPY` lines,
`ENV` and `USER`. Whoever can push this image runs code next to the model's credential: keep its
registry as tightly controlled as the cluster.

The lineworker that starts the Job (the controller) runs in the same cluster with a service
account limited to the repair namespace; see the RBAC example in the design.
