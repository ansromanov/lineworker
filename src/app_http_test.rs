use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

use serde_json::{Value, json};

use super::*;

/// A server that answers one request with `status` and `body`, and sends back the request line
/// and its body.
fn serve_once(status: u16, body: String) -> (String, mpsc::Receiver<(String, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut length = 0;
        loop {
            let mut h = String::new();
            reader.read_line(&mut h).unwrap();
            if h.trim().is_empty() {
                break;
            }
            if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                length = v.trim().parse().unwrap();
            }
        }
        let mut sent = vec![0; length];
        reader.read_exact(&mut sent).unwrap();
        let mut stream = stream;
        let _ = write!(
            stream,
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        tx.send((line.trim().to_string(), String::from_utf8(sent).unwrap()))
            .unwrap();
    });
    (url, rx)
}

#[test]
fn the_read_token_request_names_one_repository_and_contents_read_only() {
    let answer = json!({
        "token": "ghs_scoped_from_the_server",
        "permissions": {"contents": "read", "metadata": "read"},
        "repositories": [{"name": "shop", "full_name": "acme/shop"}],
    });
    let (url, rx) = serve_once(201, answer.to_string());
    let got = UreqApp::new(&url)
        .read_token("the-jwt", 11, "shop")
        .unwrap();
    let (line, body) = rx.recv().unwrap();
    assert_eq!(line, "POST /app/installations/11/access_tokens HTTP/1.1");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        body,
        json!({"repositories": ["shop"], "permissions": {"contents": "read"}})
    );
    assert_eq!(
        crate::app::read_token_of(&got, "acme/shop").unwrap(),
        "ghs_scoped_from_the_server"
    );
}

#[test]
fn a_read_token_answer_too_large_or_scoped_otherwise_is_refused() {
    // Larger than any answer of the app flow.
    let huge = json!({"token": "ghs_x", "padding": "x".repeat(2 * 1024 * 1024)});
    let (url, _rx) = serve_once(201, huge.to_string());
    let e = UreqApp::new(&url)
        .read_token("the-jwt", 11, "shop")
        .unwrap_err();
    assert!(!e.contains("ghs_x"), "{e}");
    // Scoped wider than asked.
    let wide = json!({
        "token": "ghs_wide",
        "permissions": {"contents": "write", "metadata": "read"},
        "repositories": [{"name": "shop", "full_name": "acme/shop"}],
    });
    let (url, _rx) = serve_once(201, wide.to_string());
    let got = UreqApp::new(&url)
        .read_token("the-jwt", 11, "shop")
        .unwrap();
    let e = crate::app::read_token_of(&got, "acme/shop").unwrap_err();
    assert!(
        e.contains("contents: write") && !e.contains("ghs_wide"),
        "{e}"
    );
    // A refusal says GitHub's message, never the answer.
    let (url, _rx) = serve_once(
        422,
        json!({"message": "Unprocessable", "token": "ghs_echo"}).to_string(),
    );
    let e = UreqApp::new(&url)
        .read_token("the-jwt", 11, "shop")
        .unwrap_err();
    assert!(
        e.contains("HTTP 422 Unprocessable") && !e.contains("ghs_echo"),
        "{e}"
    );
}
