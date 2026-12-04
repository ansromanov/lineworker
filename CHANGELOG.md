# Changelog

## v0.3.0 (2026-12-04)

### Bug fixes
- Direct pushes by automation are not bypass merges (#36)
- Read files only for possible bypass merges; stricter docs and config checks (#39)

### Documentation
- Review before auto-merge (#49)

### Features
- Head branch and head repository in the pull request model (#40)
- Recognise an infrastructure failure and decide one rerun (#42)
- Plan the writes of act mode behind a Writer trait (#43)
- Act mode writes through GitHub and Gitea (run --config, --apply) (#45)
- Watch red CI, unresolved review-bot threads and a missing code review (#47)

## v0.2.0 (2026-12-02)

### Features
- Read Gitea as a forge (scan --gitea) (#20)
- Read the Gitea merge queue (gitea-mq) (#23)

## v0.1.0 (2026-11-30)

### Bug fixes
- **ci:** An assert pattern needs a word boundary (#10)

### Documentation
- **agents:** Turn on auto-merge right after opening a pull request (#7)

### Features
- Start lineworker with the design and a skeleton
- Decide what to do about a stuck pull request (#1)
- Read a GitHub repository and report what lineworker would do (#2)

