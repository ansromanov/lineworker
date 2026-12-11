//! `lineworker serve` (ADR 0002): flags, the listen address and interval, health, and the
//! routes of the HTTP side. The pass loop itself is in `main.rs`; everything here is pure or
//! touches only the process' own state, so it is tested without a network or a forge.

use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use crate::http::Response;

/// The default listen address: loopback only.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:9464";
/// The default time between two passes.
pub const DEFAULT_INTERVAL: &str = "5m";
/// A shorter interval would hammer the forges.
const MIN_INTERVAL: Duration = Duration::from_secs(10);

/// The flags after `run --config FILE` or `serve --config FILE`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub apply: bool,
    pub allow_remote: bool,
    pub interval: Option<String>,
    pub listen: Option<String>,
    pub metrics_file: Option<String>,
}

impl Flags {
    /// Parses `--apply`, `--allow-remote`, `--interval V`, `--listen A` and `--metrics-file P`.
    pub fn parse(rest: &[&str]) -> Result<Flags, String> {
        let mut f = Flags::default();
        let mut it = rest.iter();
        while let Some(flag) = it.next() {
            let mut value = |name: &str| {
                it.next()
                    .map(|v| v.to_string())
                    .ok_or_else(|| format!("{name} needs a value"))
            };
            match *flag {
                "--apply" => f.apply = true,
                "--allow-remote" => f.allow_remote = true,
                "--interval" => f.interval = Some(value("--interval")?),
                "--listen" => f.listen = Some(value("--listen")?),
                "--metrics-file" => f.metrics_file = Some(value("--metrics-file")?),
                other => return Err(format!("unknown argument {other:?}")),
            }
        }
        Ok(f)
    }
}

/// `90s`, `5m` or `2h` (a bare number is seconds), at least ten seconds.
pub fn parse_interval(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let (digits, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => text.split_at(i),
        None => (text, "s"),
    };
    let n: u64 = digits
        .parse()
        .map_err(|_| format!("an interval is like 90s, 5m or 2h, not {text:?}"))?;
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        _ => return Err(format!("an interval is like 90s, 5m or 2h, not {text:?}")),
    };
    let d = Duration::from_secs(secs);
    if d < MIN_INTERVAL {
        return Err(format!(
            "an interval below {} s would hammer the forges",
            MIN_INTERVAL.as_secs()
        ));
    }
    Ok(d)
}

/// The address to listen on; one that is not loopback needs `allow_remote`, because the page has
/// no authentication of its own.
pub fn check_listen(text: &str, allow_remote: bool) -> Result<SocketAddr, String> {
    let addr = text
        .to_socket_addrs()
        .map_err(|e| format!("cannot use the address {text:?}: {e}"))?
        .next()
        .ok_or_else(|| format!("cannot use the address {text:?}"))?;
    if !addr.ip().is_loopback() && !allow_remote {
        return Err(format!(
            "{addr} is not a loopback address: the page has no authentication of its own, so put \
             it behind a proxy that has one and add --allow-remote"
        ));
    }
    Ok(addr)
}

static LAST_PASS_START: AtomicI64 = AtomicI64::new(0);

/// Notes that a pass started at `now` (Unix seconds), for `/healthz`.
pub fn pass_started(now: i64) {
    LAST_PASS_START.store(now, Ordering::Relaxed);
}

/// `/healthz`: 200 until the first pass starts and while the last start is at most three
/// intervals ago; 503 when passes stopped.
pub fn health(last_start: i64, now: i64, interval: Duration) -> Response {
    if last_start == 0 || now - last_start <= 3 * interval.as_secs() as i64 {
        Response::text(200, "ok\n")
    } else {
        Response::text(
            503,
            format!("the last pass started {} s ago\n", now - last_start),
        )
    }
}

/// The answer for `path`: `/metrics`, `/healthz` and `/`.
pub fn route(path: &str, now: i64, interval: Duration) -> Response {
    match path {
        "/metrics" => Response {
            status: 200,
            content_type: "text/plain; version=0.0.4; charset=utf-8",
            body: crate::metrics::render(),
        },
        "/healthz" => health(LAST_PASS_START.load(Ordering::Relaxed), now, interval),
        "/" => Response::html(format!(
            "<!doctype html><title>lineworker</title><h1>lineworker {}</h1>\
             <p><a href=\"/metrics\">/metrics</a> · <a href=\"/healthz\">/healthz</a></p>",
            crate::version()
        )),
        _ => Response::text(404, "not found\n"),
    }
}

/// Writes `text` to `path` through a temporary file in the same directory, for node-exporter's
/// textfile collector, which must never read a half-written file.
pub fn write_metrics_file(path: &str, text: &str) -> Result<(), String> {
    let tmp = format!("{path}.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("cannot write {tmp}: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("cannot write {path}: {e}"))
}

#[cfg(test)]
#[path = "serve_test.rs"]
mod tests;
