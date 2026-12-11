use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use super::*;

fn start() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handler: Arc<Handler> = Arc::new(|path: &str| match path {
        "/hello" => Response::text(200, "hi\n"),
        _ => Response::text(404, "no\n"),
    });
    std::thread::spawn(move || serve(listener, handler));
    addr
}

fn ask(addr: std::net::SocketAddr, request: &str) -> String {
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(request.as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    out
}

#[test]
fn a_request_line_has_a_method_and_a_path_without_the_query() {
    assert_eq!(
        parse_request_line("GET /metrics?x=1 HTTP/1.1\r\n"),
        Some(("GET", "/metrics"))
    );
    assert_eq!(parse_request_line("GET / HTTP/1.0"), Some(("GET", "/")));
    for bad in [
        "",
        "GET",
        "GET /x",
        "GET x HTTP/1.1",
        "GET /x HTTP/2",
        "GET /x HTTP/1.1 extra",
    ] {
        assert_eq!(parse_request_line(bad), None, "{bad:?}");
    }
}

#[test]
fn the_server_answers_get_and_head_and_refuses_the_rest() {
    let addr = start();
    let got = ask(addr, "GET /hello HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(got.starts_with("HTTP/1.1 200 OK\r\n"), "{got}");
    assert!(got.contains("Content-Length: 3\r\n") && got.ends_with("\r\n\r\nhi\n"));
    let head = ask(addr, "HEAD /hello HTTP/1.1\r\n\r\n");
    assert!(head.contains("Content-Length: 3\r\n") && head.ends_with("\r\n\r\n"));
    assert!(ask(addr, "GET /nope HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 404"));
    assert!(ask(addr, "POST /hello HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 405"));
    assert!(ask(addr, "garbage\r\n\r\n").starts_with("HTTP/1.1 400"));
}

#[test]
fn a_huge_head_is_cut_instead_of_read_forever() {
    let addr = start();
    let mut request = String::from("GET /hello HTTP/1.1\r\n");
    request.push_str(&format!("X-Pad: {}\r\n\r\n", "a".repeat(64 * 1024)));
    // The server cuts the head and closes (the peer may see a reset); it does not hang or crash.
    let mut s = TcpStream::connect(addr).unwrap();
    let _ = s.write_all(request.as_bytes());
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    assert!(out.is_empty() || out.starts_with("HTTP/1.1 200"), "{out}");
    assert!(ask(addr, "GET /hello HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 200"));
}

#[test]
fn a_client_that_drips_bytes_does_not_hold_a_connection_past_the_deadline() {
    let addr = start();
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(b"GET /hello HTTP/1.1\r\n").unwrap();
    let started = std::time::Instant::now();
    // Never finishes the head: the server gives up after its deadline and closes.
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
}
