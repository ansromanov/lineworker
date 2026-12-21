# Changelog

## v0.18.0 (2026-12-21)

### Bug fixes
- Gate live-session handover after notice (#236)
- Show current owner-stage reasons (#242)

### Features
- Shorten quiet window for cheap actions (#234)
- Release stale agent claims (#232)
- Order handovers before model repair (#235)
- Batch owner handovers into interval digests (#237)
- Show owner-stage pull requests on dashboard (#241)
- Awaiting-review class with a branch notice, never to the owner (#238) (#245)
- Hand over red main failures (#246)

## v0.17.0 (2026-12-20)

### Bug fixes
- Wait for running checks, rerun known runner failures, group stats problems (#212)

### Features
- Not_queued_secs wait; skip a forge after HTTP 401 (#214)
- **stats:** Summary cards at the top of the stats page (#216)
- **chappe:** Understand route dormant (#217)
- **repair:** Fix or answer unresolved review-bot threads with a model (#218)
- Name the merge after a red scheduled run (#219)
- **stats:** /digest plain-text summary (#220)
- **repair:** Daily token and cost limit, and a circuit breaker for model repair (#221)
- **webhook:** POST the digest every digest_secs (#222)
- **model:** Keep a share of the subscription's five-hour and weekly limits free (#223)
- **review:** One advisory comment review per head (#224)
- **chappe:** Send the digest to the owner as a chappe digest notice (#225)
- Post a review as a GitHub pull request review with inline comments (#226)
- **review:** Run the review in a read-only Kubernetes Job (#227)

## v0.16.0 (2026-12-18)

### Features
- **repair:** Ask, then claim, then repair with a model (repair_coordination) (#197)

## v0.15.1 (2026-12-18)

### Bug fixes
- **act:** Name the real reason a repair is handed over (#181)

### Documentation
- Распределить инструкции по подсистемам (#187)
- Write agent instructions in English (#189)

## v0.15.0 (2026-12-14)

### Features
- **decide:** Hand over after a quiet time, not one pass after an offer (#178)

## v0.14.0 (2026-12-12)

### Bug fixes
- **repair:** Bound the Job's disks, pin its image, mint its read token (#170)
- **repair:** Scan the working copy for the model's credential in the local runner (#175)

### Features
- **repair:** Run the stages of a repair Job with lineworker repair-job (#171)
- **repair:** Run a repository's repair in a Kubernetes Job (#173)
- **repair:** A daily repair limit across all repositories (#176)

## v0.13.0 (2026-12-12)

### Bug fixes
- **chappe:** Hand-offs use chappe's handed-over reason (#162)
- **chappe:** Keep one named steward identity on the bus (#164)

### Documentation
- Note the double notice when an offer's record cannot be written (#166)

### Features
- **act:** Offer a stuck pull request to developers before handing it over (#165)

## v0.12.0 (2026-12-12)

### Bug fixes
- **repair:** Match the real claude -p result (#156)

### Features
- **repair:** Repair a conflict in code with Claude Code headless (#155)
- **repair:** Repair red checks with a model (#157)

## v0.11.0 (2026-12-12)

### Bug fixes
- **webhook:** Name the URL, not the token, when url_file is unreadable (#145)

### Features
- **gitea:** Read gitea-mq only where merge_queue = "gitea-mq" is configured (#147)
- **config:** Make release pull request titles and labels configurable (#148)

## v0.10.0 (2026-12-12)

### Bug fixes
- **chappe:** Count the notice the way chappe does and fit it exactly (#141)
- **act:** Attempt each part of a hand-off on its own and create a missing label (#142)

### Features
- **stats:** Show stuck pull requests and each problem once (#143)

## v0.9.1 (2026-12-11)

### Bug fixes
- **chappe:** Fit notices to the 600-character limit (#136)

## v0.9.0 (2026-12-11)

### Bug fixes
- Parse Retry-After HTTP dates in pace (#119)

### Documentation
- ADR 0002, observability and a long-running mode (#128)
- Observability page and a Grafana dashboard (#133)

### Features
- A metrics registry and the request summary line (#129)
- Count pull requests by class, actions, notices and rate limits (#130)
- Lineworker serve, /metrics, /healthz and --metrics-file (#131)
- A read-only stats page on / in serve mode (#132)

## v0.8.0 (2026-12-11)

### Documentation
- ADR 0001, planner, executor and state store (#105)
- Deployment examples, a kustomize base and a systemd timer (#108)
- Make lineworker friendly to newcomers and contributors (#118)
- An mdBook site, built in CI and deployed to GitHub Pages (#122)

### Features
- [model] section, API key by default and subscription only as an explicit personal mode (#107)
- Reads wait for a rate limit instead of failing (#109)
- A generic webhook notifier (#110)

## v0.7.0 (2026-12-11)

### Bug fixes
- **security:** Trust markers only from lineworker's own account, fail closed (#91)
- Repeat a read that fails to connect, with a short backoff (#96)

### Features
- Quiet_secs, the quiet time per repository (#94)
- Fail_on_repository_error, so one failing repository need not fail the run (#97)

## v0.6.1 (2026-12-11)

### Documentation
- README for public use (#77)
- Say what is built, add running without chappe and known gaps (#87)
- Core and interfaces first, chappe/gitea-mq/Kilo as optional adapters (#90)

## v0.6.0 (2026-12-11)

### Features
- Authenticate as a GitHub App across owners (#74)

## v0.5.0 (2026-12-11)

### Features
- Publish a container image with each release (#68)

## v0.4.0 (2026-12-05)

### Bug fixes
- **ci:** Merge a marked pull request that can merge now (#56)
- **ci:** Arm only pull requests into main, warn without RELEASE_TOKEN (#58)
- **release:** Refuse 1.0 without STABLE (#61)

### Documentation
- Say that the rearm job arms marked pull requests as the owner (#53)

### Features
- Tell the author's working session through chappe first (#52)
- Claim a branch during a repair, hand over and report a red main through chappe (#55)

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

