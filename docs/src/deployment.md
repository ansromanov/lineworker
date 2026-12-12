# Deployment

A run is one stateless pass (state lives in marked pull request comments), so a timer is all it
needs. Both examples are dry runs: add `--apply` when the dry run says what you want.

{{#include ../../deploy/kubernetes/README.md}}

{{#include ../../deploy/systemd/README.md}}

{{#include ../../deploy/repair-job/README.md}}
