//! A tiny HTTP/1.1 server for `lineworker serve` (ADR 0002): `GET` and `HEAD`, one request per
//! connection, a read timeout, a limit on the request head and a cap on connections. It is not a
//! general server and has no dependency: lineworker holds forge tokens, and `/metrics` and a
//! read-only page do not need more.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The most a request head (the request line and the headers) may be.
const MAX_HEAD: u64 = 16 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections served at once; the next one is refused with 503.
const MAX_CONNECTIONS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
}

impl Response {
    pub fn text(status: u16, body: impl Into<String>) -> Response {
        Response {
            status,
            content_type: "text/plain; charset=utf-8",
            body: body.into(),
        }
    }

    pub fn html(body: impl Into<String>) -> Response {
        Response {
            status: 200,
            content_type: "text/html; charset=utf-8",
            body: body.into(),
        }
    }

    /// The bytes on the wire; a `HEAD` answer has the headers and no body.
    pub fn to_bytes(&self, head_only: bool) -> Vec<u8> {
        let reason = match self.status {
            200 => "OK",
            400 => "Bad Request",
            404 => "Not Found",
            405 => "Method Not Allowed",
            503 => "Service Unavailable",
            _ => "Error",
        };
        let mut out = format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            self.status,
            self.content_type,
            self.body.len()
        )
        .into_bytes();
        if !head_only {
            out.extend_from_slice(self.body.as_bytes());
        }
        out
    }
}

/// The method and the path (without the query) of a request line, `None` when it is not one.
pub fn parse_request_line(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() || !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return None;
    }
    Some((method, target.split('?').next().unwrap_or(target)))
}

/// What a handler answers for `(method, path)`; the server turns the rest into HTTP.
pub type Handler = dyn Fn(&str) -> Response + Send + Sync;

fn handle(mut stream: TcpStream, handler: &Handler) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(READ_TIMEOUT));
    let mut head = String::new();
    let deadline = std::time::Instant::now() + READ_TIMEOUT;
    {
        let mut reader = BufReader::new((&stream).take(MAX_HEAD));
        // The request line; the rest of the head is read and ignored up to the blank line.
        if reader.read_line(&mut head).is_err() {
            return;
        }
        let mut line = String::new();
        loop {
            // The whole head has one deadline, so a client that drips bytes cannot hold a slot.
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return;
            }
            let _ = stream.set_read_timeout(Some(left));
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) if line.trim().is_empty() => break,
                Ok(_) => {}
            }
        }
    }
    let answer = match parse_request_line(&head) {
        None => (Response::text(400, "bad request\n"), false),
        Some((method @ ("GET" | "HEAD"), path)) => (handler(path), method == "HEAD"),
        Some(_) => (Response::text(405, "only GET and HEAD\n"), false),
    };
    let _ = stream.write_all(&answer.0.to_bytes(answer.1));
}

/// Serves `listener` until the process ends: each connection on its own thread, at most
/// [`MAX_CONNECTIONS`] at once.
pub fn serve(listener: TcpListener, handler: Arc<Handler>) {
    let open = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming().flatten() {
        if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::SeqCst);
            let mut stream = stream;
            let _ = stream.write_all(&Response::text(503, "busy\n").to_bytes(false));
            continue;
        }
        let (handler, open) = (handler.clone(), open.clone());
        std::thread::spawn(move || {
            handle(stream, handler.as_ref());
            open.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

#[cfg(test)]
#[path = "http_test.rs"]
mod tests;
