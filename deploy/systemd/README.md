# lineworker with a systemd timer

A user service and timer that run `lineworker run` (a dry run) every five minutes.

```bash
install -m 0755 lineworker /usr/local/bin/lineworker       # from a GitHub release
mkdir -p ~/.config/lineworker ~/.config/systemd/user
install -m 0600 /dev/null ~/.config/lineworker/env          # then put GITHUB_TOKEN=... in it
cp lineworker.toml ~/.config/lineworker/                     # your configuration
cp lineworker.service lineworker.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now lineworker.timer
journalctl --user -u lineworker.service -n 50
```

Add `--apply` to `ExecStart` when the dry run says what you want. A run is stateless, so a
missed or overlapping run is harmless: state lives in marked pull request comments.
