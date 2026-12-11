#![no_main]
//! Anyone can write a comment on a pull request: reading markers out of arbitrary comment bodies
//! must not panic.
use libfuzzer_sys::fuzz_target;
use lineworker::markers::{history, is_marked, trusted};

fuzz_target!(|bodies: Vec<String>| {
    let comments: Vec<(&str, i64)> = bodies.iter().map(|b| (b.as_str(), 0)).collect();
    let _ = history(comments.iter().copied());
    for b in &bodies {
        let _ = is_marked(b);
    }
    let authored: Vec<(&str, &str, i64)> = bodies.iter().map(|b| ("me", b.as_str(), 0)).collect();
    let _ = trusted(&authored, Some("me")).count();
});
