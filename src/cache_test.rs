use std::cell::{Cell, RefCell};

use super::*;

fn ok(etag: &str, body: &str) -> Reply {
    Reply {
        status: 200,
        etag: Some(etag.into()),
        body: body.into(),
    }
}

fn not_modified() -> Reply {
    Reply {
        status: 304,
        etag: None,
        body: String::new(),
    }
}

#[test]
fn the_second_read_asks_with_the_etag_and_a_304_gives_the_remembered_body() {
    let cache = Cache::memory();
    let seen = RefCell::new(vec![]);
    let first = cached_get(&cache, "k", |inm| {
        seen.borrow_mut().push(inm.map(String::from));
        Ok(ok("\"v1\"", "[1]"))
    })
    .unwrap();
    assert_eq!(first.body, "[1]");
    let second = cached_get(&cache, "k", |inm| {
        seen.borrow_mut().push(inm.map(String::from));
        Ok(not_modified())
    })
    .unwrap();
    assert_eq!((second.status, second.body.as_str()), (200, "[1]"));
    assert_eq!(*seen.borrow(), vec![None, Some("\"v1\"".to_string())]);
}

#[test]
fn a_changed_answer_replaces_the_entry_and_errors_are_not_remembered() {
    let cache = Cache::memory();
    cached_get(&cache, "k", |_| Ok(ok("\"v1\"", "old"))).unwrap();
    let r = cached_get(&cache, "k", |_| Ok(ok("\"v2\"", "new"))).unwrap();
    assert_eq!(r.body, "new");
    let seen = Cell::new(None);
    cached_get(&cache, "k", |inm| {
        seen.set(inm.map(|s| s.len()));
        Ok(not_modified())
    })
    .unwrap();
    assert_eq!(seen.get(), Some("\"v2\"".len()));
    let failed = cached_get(&Cache::memory(), "e", |_| {
        Ok(Reply {
            status: 404,
            etag: Some("\"x\"".into()),
            body: "{}".into(),
        })
    })
    .unwrap();
    assert_eq!(failed.status, 404);
}

#[test]
fn an_unasked_304_is_read_again_without_a_condition() {
    let calls = Cell::new(0);
    let r = cached_get(&Cache::memory(), "k", |inm| {
        calls.set(calls.get() + 1);
        assert!(inm.is_none());
        Ok(if calls.get() == 1 {
            not_modified()
        } else {
            ok("\"v\"", "body")
        })
    })
    .unwrap();
    assert_eq!((calls.get(), r.body.as_str()), (2, "body"));
}

#[test]
fn the_file_keeps_only_what_a_run_used_and_survives_a_damaged_file() {
    let dir = std::env::temp_dir().join(format!("lineworker-cache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cache.json");
    let path = path.to_str().unwrap();
    let run1 = Cache::file(path);
    cached_get(&run1, "a", |_| Ok(ok("\"a\"", "A"))).unwrap();
    cached_get(&run1, "b", |_| Ok(ok("\"b\"", "B"))).unwrap();
    run1.save().unwrap();
    // The second run reads only "a" (from the file, by a 304) and saves: "b" is dropped.
    let run2 = Cache::file(path);
    let r = cached_get(&run2, "a", |inm| {
        assert_eq!(inm, Some("\"a\""));
        Ok(not_modified())
    })
    .unwrap();
    assert_eq!(r.body, "A");
    run2.save().unwrap();
    let run3 = Cache::file(path);
    assert!(run3.lookup("a").is_some() && run3.lookup("b").is_none());
    // A damaged file is an empty cache.
    std::fs::write(path, "not json").unwrap();
    assert!(Cache::file(path).lookup("a").is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_key_follows_the_account_when_the_token_changes_every_run() {
    let url = "https://api.github.com/repos/a/b/pulls";
    // An App's installation token is new on every run; its bot login is not.
    assert_eq!(
        key(Some("app[bot]"), Some("ghs_1"), url),
        key(Some("app[bot]"), Some("ghs_2"), url)
    );
    // Without a login the token tells readers apart, and is never part of the key.
    assert_ne!(key(None, Some("t1"), url), key(None, Some("t2"), url));
    assert!(!key(None, Some("secret-token"), url).contains("secret-token"));
    assert_ne!(key(Some("a"), None, url), key(Some("b"), None, url));
}

#[test]
fn in_one_process_an_entry_nobody_reads_any_more_is_dropped_at_the_next_save() {
    let dir = std::env::temp_dir().join(format!("lineworker-cache-pass-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cache.json");
    let cache = Cache::file(path.to_str().unwrap());
    cached_get(&cache, "a", |_| Ok(ok("\"a\"", "A"))).unwrap();
    cached_get(&cache, "b", |_| Ok(ok("\"b\"", "B"))).unwrap();
    cache.save().unwrap();
    // The second pass of the same process reads only "a" (a 304) and saves.
    cached_get(&cache, "a", |inm| {
        assert_eq!(inm, Some("\"a\""));
        Ok(not_modified())
    })
    .unwrap();
    cache.save().unwrap();
    let reopened = Cache::file(path.to_str().unwrap());
    assert!(reopened.lookup("a").is_some() && reopened.lookup("b").is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}
