//! Repeating a request whose connection failed.
//!
//! A pod that has just started can be refused by a server behind a NetworkPolicy for a second
//! or two, until the policy is programmed for the pod. Such a request never reached the server,
//! so a read is safe to repeat. Only reads are retried, and only on connection errors.

use std::io::ErrorKind;
use std::time::Duration;

/// How long to wait before each repeat: three repeats, 3.5 s in all.
pub const DELAYS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_millis(1000),
    Duration::from_millis(2000),
];

/// Whether the request did not reach the server because the connection failed.
pub fn is_connect_error(e: &ureq::Error) -> bool {
    matches!(
        e,
        ureq::Error::Io(io) if matches!(
            io.kind(),
            ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
        )
    )
}

/// Runs `op`; while it fails with an error `retryable` accepts, waits for the next of `delays`
/// (through `sleep`) and runs it again. The last error is returned.
pub fn retrying<T, E>(
    delays: &[Duration],
    retryable: impl Fn(&E) -> bool,
    mut sleep: impl FnMut(Duration),
    mut op: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let mut waits = delays.iter();
    loop {
        match op() {
            Err(e) if retryable(&e) => match waits.next() {
                Some(d) => sleep(*d),
                None => return Err(e),
            },
            other => return other,
        }
    }
}

/// A read through `op`, repeated on connection errors with the real clock.
pub fn read<T>(op: impl FnMut() -> Result<T, ureq::Error>) -> Result<T, ureq::Error> {
    retrying(&DELAYS, is_connect_error, std::thread::sleep, op)
}

/// The longest a request waits for a rate limit to lift; a longer wait fails the request so
/// that the run (a CronJob has a deadline) does not sit idle.
pub const MAX_WAIT: Duration = Duration::from_secs(60);
/// How many times one request waits for a rate limit.
pub const MAX_RATE_WAITS: usize = 3;

/// What a forge said about the request: the status and its rate-limit headers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub status: u16,
    /// `Retry-After`: seconds, or an HTTP date.
    pub retry_after: Option<String>,
    /// `x-ratelimit-remaining`.
    pub remaining: Option<String>,
    /// `x-ratelimit-reset`, a Unix time.
    pub reset: Option<String>,
}

/// What to do about a rate limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pace {
    /// Not rate limited.
    Go,
    /// Wait, then repeat the request.
    Wait(Duration),
    /// Limited for longer than [`MAX_WAIT`]: seconds until it lifts (0 when unknown).
    TooLong(u64),
}

/// `Retry-After` as a wait in seconds: a number of seconds, or an HTTP date (RFC 9110)
/// measured from `now`. A date in the past waits one second.
fn retry_after_secs(v: &Option<String>, now: i64) -> Option<u64> {
    let s = v.as_deref()?.trim();
    if let Ok(n) = s.parse::<i64>() {
        return Some(n.max(0) as u64);
    }
    let at = httpdate::parse_http_date(s).ok()?;
    let at = at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((at - now).max(1) as u64)
}

/// Whether a response is a rate limit and for how long. GitHub answers 403 or 429 with
/// `Retry-After` (a secondary limit) or with `x-ratelimit-remaining: 0` and a reset time (the
/// primary limit); Gitea may answer 429 with `Retry-After`.
pub fn pace(l: &Limits, now: i64) -> Pace {
    let secs = |v: &Option<String>| v.as_deref().and_then(|s| s.trim().parse::<i64>().ok());
    let exhausted = secs(&l.remaining) == Some(0);
    if !(l.status == 429 || (l.status == 403 && (exhausted || l.retry_after.is_some()))) {
        return Pace::Go;
    }
    let wait = match (retry_after_secs(&l.retry_after, now), secs(&l.reset)) {
        (Some(s), _) => s,
        (None, Some(reset)) if exhausted => (reset - now + 1).max(1) as u64,
        _ => 1,
    };
    if wait > MAX_WAIT.as_secs() {
        Pace::TooLong(wait)
    } else {
        Pace::Wait(Duration::from_secs(wait))
    }
}

/// The rate-limit headers of a response.
pub fn limits_of<B>(res: &ureq::http::Response<B>) -> Limits {
    let header = |name: &str| {
        res.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    Limits {
        status: res.status().as_u16(),
        retry_after: header("retry-after"),
        remaining: header("x-ratelimit-remaining"),
        reset: header("x-ratelimit-reset"),
    }
}

/// A read through `op`, repeated on connection errors and, with the real clock, while rate
/// limited. A failure is the message `GET {path}: ...`.
pub fn get<B>(
    forge: &str,
    etag_sent: bool,
    path: &str,
    mut op: impl FnMut() -> Result<ureq::http::Response<B>, ureq::Error>,
) -> Result<ureq::http::Response<B>, String> {
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64)
    };
    let sleep = |d| {
        crate::metrics::rate_limit_wait(forge, "waited");
        std::thread::sleep(d)
    };
    paced(now, sleep, || {
        let res = read(&mut op).map_err(|e| {
            crate::metrics::failed_request(forge);
            format!("GET {path}: {e}")
        })?;
        // Every answer is counted, a rate-limited one that is waited out too.
        let status = res.status().as_u16();
        crate::metrics::request(
            forge,
            status,
            crate::metrics::Conditional::of(etag_sent, status),
        );
        crate::metrics::refused(forge, "GET", path, status);
        let limits = limits_of(&res);
        if let Some(remaining) = limits
            .remaining
            .as_deref()
            .and_then(|r| r.parse::<f64>().ok())
        {
            crate::metrics::rate_limit_remaining(forge, owner_of(path), remaining);
        }
        Ok((res, limits))
    })
    .map_err(|e| {
        if e.starts_with("rate limited for") || e.starts_with("still rate limited") {
            crate::metrics::rate_limit_wait(forge, "gave_up");
        }
        if e.starts_with("GET ") {
            e
        } else {
            format!("GET {path}: {e}")
        }
    })
}

/// The owner in `/repos/{owner}/{repo}/...`, else `-`: a GitHub App has one limit per installation.
fn owner_of(path: &str) -> &str {
    path.strip_prefix("/repos/")
        .and_then(|p| p.split('/').next())
        .filter(|o| !o.is_empty())
        .unwrap_or("-")
}

/// Runs `op` until it is not rate limited: waits (through `sleep`) as [`pace`] says, at most
/// [`MAX_RATE_WAITS`] times. `op` gives what it got and the limits it saw.
pub fn paced<R>(
    now: impl Fn() -> i64,
    mut sleep: impl FnMut(Duration),
    mut op: impl FnMut() -> Result<(R, Limits), String>,
) -> Result<R, String> {
    for _ in 0..MAX_RATE_WAITS {
        let (got, limits) = op()?;
        match pace(&limits, now()) {
            Pace::Go => return Ok(got),
            Pace::Wait(d) => sleep(d),
            Pace::TooLong(s) => return Err(format!("rate limited for {s} s")),
        }
    }
    let (got, limits) = op()?;
    match pace(&limits, now()) {
        Pace::Go => Ok(got),
        _ => Err("still rate limited after waiting".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const D: [Duration; 3] = DELAYS;

    #[test]
    fn the_owner_of_a_request_is_in_its_path() {
        assert_eq!(owner_of("/repos/acme/shop/pulls?state=open"), "acme");
        assert_eq!(owner_of("/user"), "-");
        assert_eq!(owner_of("/repos//x"), "-");
    }

    #[test]
    fn a_failing_connection_is_repeated_with_backoff_until_it_works() {
        let calls = Cell::new(0);
        let slept = RefCell::new(vec![]);
        let r: Result<&str, &str> = retrying(
            &D,
            |e| *e == "refused",
            |d| slept.borrow_mut().push(d),
            || {
                calls.set(calls.get() + 1);
                if calls.get() < 3 {
                    Err("refused")
                } else {
                    Ok("done")
                }
            },
        );
        assert_eq!(r, Ok("done"));
        assert_eq!(calls.get(), 3);
        assert_eq!(*slept.borrow(), vec![D[0], D[1]]);
    }

    #[test]
    fn it_gives_up_after_the_last_delay_and_returns_the_error() {
        let calls = Cell::new(0);
        let r: Result<(), &str> = retrying(
            &D,
            |_| true,
            |_| {},
            || {
                calls.set(calls.get() + 1);
                Err("refused")
            },
        );
        assert_eq!(r, Err("refused"));
        assert_eq!(calls.get(), 4);
    }

    #[test]
    fn other_errors_are_not_repeated() {
        let calls = Cell::new(0);
        let r: Result<(), &str> = retrying(
            &D,
            |e| *e == "refused",
            |_| {},
            || {
                calls.set(calls.get() + 1);
                Err("timeout")
            },
        );
        assert_eq!((r, calls.get()), (Err("timeout"), 1));
    }

    #[test]
    fn only_connection_errors_are_retryable() {
        let io = |k| ureq::Error::Io(std::io::Error::from(k));
        assert!(is_connect_error(&io(ErrorKind::ConnectionRefused)));
        assert!(is_connect_error(&io(ErrorKind::ConnectionReset)));
        assert!(!is_connect_error(&io(ErrorKind::TimedOut)));
        assert!(!is_connect_error(&ureq::Error::HostNotFound));
    }

    fn lim(status: u16, ra: Option<&str>, rem: Option<&str>, reset: Option<&str>) -> Limits {
        Limits {
            status,
            retry_after: ra.map(Into::into),
            remaining: rem.map(Into::into),
            reset: reset.map(Into::into),
        }
    }

    #[test]
    fn a_rate_limit_says_how_long_to_wait() {
        assert_eq!(pace(&lim(200, None, Some("0"), None), 0), Pace::Go);
        assert_eq!(pace(&lim(404, None, None, None), 0), Pace::Go);
        // A plain 403 (no permission) is not a rate limit.
        assert_eq!(pace(&lim(403, None, Some("4000"), None), 0), Pace::Go);
        assert_eq!(
            pace(&lim(429, Some("7"), None, None), 0),
            Pace::Wait(Duration::from_secs(7))
        );
        assert_eq!(
            pace(&lim(403, Some("3"), None, None), 0),
            Pace::Wait(Duration::from_secs(3))
        );
        // The primary limit: the reset time minus now, plus one.
        assert_eq!(
            pace(&lim(403, None, Some("0"), Some("1030")), 1000),
            Pace::Wait(Duration::from_secs(31))
        );
        assert_eq!(
            pace(&lim(403, None, Some("0"), Some("5000")), 1000),
            Pace::TooLong(4001)
        );
        assert_eq!(
            pace(&lim(429, Some("120"), None, None), 0),
            Pace::TooLong(120)
        );
        assert_eq!(
            pace(&lim(429, None, None, None), 0),
            Pace::Wait(Duration::from_secs(1))
        );
        // `Retry-After` as an HTTP date (RFC 9110), 30 s and 120 s ahead of `now`.
        assert_eq!(
            pace(
                &lim(429, Some("Sun, 06 Nov 1994 08:49:37 GMT"), None, None),
                784111747
            ),
            Pace::Wait(Duration::from_secs(30))
        );
        assert_eq!(
            pace(
                &lim(429, Some("Sun, 06 Nov 1994 08:49:37 GMT"), None, None),
                784111657
            ),
            Pace::TooLong(120)
        );
        // A date in the past waits one second, as does an unparseable value.
        assert_eq!(
            pace(
                &lim(429, Some("Sun, 06 Nov 1994 08:49:37 GMT"), None, None),
                784111777
            ),
            Pace::Wait(Duration::from_secs(1))
        );
        assert_eq!(
            pace(&lim(429, Some("not-a-date"), None, None), 0),
            Pace::Wait(Duration::from_secs(1))
        );
    }

    #[test]
    fn a_limited_request_waits_and_goes_again() {
        let calls = Cell::new(0);
        let slept = RefCell::new(vec![]);
        let r = paced(
            || 0,
            |d| slept.borrow_mut().push(d),
            || {
                calls.set(calls.get() + 1);
                Ok(if calls.get() < 3 {
                    ("limited", lim(429, Some("2"), None, None))
                } else {
                    ("ok", lim(200, None, None, None))
                })
            },
        );
        assert_eq!(r, Ok("ok"));
        assert_eq!(slept.borrow().as_slice(), [Duration::from_secs(2); 2]);
    }

    #[test]
    fn a_long_limit_or_a_stuck_one_fails_instead_of_waiting_forever() {
        let r: Result<&str, String> = paced(
            || 0,
            |_| panic!("must not wait"),
            || Ok(("x", lim(429, Some("600"), None, None))),
        );
        assert_eq!(r, Err("rate limited for 600 s".into()));
        let slept = Cell::new(0);
        let r: Result<&str, String> = paced(
            || 0,
            |_| slept.set(slept.get() + 1),
            || Ok(("x", lim(429, Some("1"), None, None))),
        );
        assert!(r.unwrap_err().contains("still rate limited"));
        assert_eq!(slept.get(), MAX_RATE_WAITS);
        // An error of the request itself is returned as it is.
        let r: Result<&str, String> = paced(|| 0, |_| {}, || Err("boom".into()));
        assert_eq!(r, Err("boom".into()));
    }
}
