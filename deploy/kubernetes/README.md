# lineworker on Kubernetes

A kustomize base: a namespace, a `CronJob` that runs `lineworker run` (a dry run) every five
minutes, a ConfigMap generated from `lineworker.toml`, and an egress `NetworkPolicy`.

1. Copy this directory, edit `lineworker.toml` (the repositories) and the image tag.
2. Create the token Secret; it is never kept in git:

   ```bash
   kubectl create namespace lineworker
   kubectl -n lineworker create secret generic lineworker-github --from-literal=token="$GITHUB_TOKEN"
   ```

   (Use `--from-file=token=...` instead of `--from-literal` to keep the token out of your
   shell history.) For a GitHub App or Gitea see
   [docs/design.md](https://github.com/ansromanov/lineworker/blob/main/docs/design.md#authenticating-to-github).
3. `kubectl apply -k .`, then read a run: `kubectl -n lineworker logs job/<name>`.
4. When the dry run says what you want, add `--apply` to the CronJob's `args`.

A run is stateless (state lives in marked pull request comments), so the CronJob needs no
volume. `concurrencyPolicy: Forbid` keeps two runs from overlapping.
