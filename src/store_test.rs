//! The store in a file: it survives a new instance (a restart), keeps only a day, reads past
//! a broken line and fails closed when the file cannot be read.

use super::*;

const T: Time = 1_800_000_000;

/// A fresh directory for one test, and the store file's path in it.
fn place(name: &str) -> (PathBuf, String) {
    let dir = std::env::temp_dir().join(format!("lineworker-store-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("store.tsv").to_str().unwrap().to_string();
    (dir, file)
}

#[test]
fn a_use_survives_a_new_instance_and_a_missing_file_is_empty() {
    let (dir, file) = place("persist");
    assert_eq!(FileStore::new(&file).used("k", 0), Ok(0));
    FileStore::new(&file).record("k", T).unwrap();
    FileStore::new(&file).record("k", T + 10).unwrap();
    FileStore::new(&file).record("other", T + 10).unwrap();
    let again = FileStore::new(&file);
    assert_eq!(again.used("k", 0), Ok(2));
    assert_eq!(again.used("k", T + 5), Ok(1));
    assert_eq!(again.used("missing", 0), Ok(0));
    assert!(
        !dir.join("store.tmp").exists(),
        "the temporary file is renamed"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_record_keeps_only_the_last_day() {
    let (dir, file) = place("prune");
    let s = FileStore::new(&file);
    s.record("k", T).unwrap();
    s.record("k", T + 3600).unwrap();
    s.record("k", T + DAY).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        text,
        format!("k\t{}\nk\t{}\n", T + 3600, T + DAY),
        "the use of a day ago is dropped"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_broken_or_torn_line_is_left_out() {
    let (dir, file) = place("corrupt");
    // A good line, junk, an empty key, a bad time, bytes that are not UTF-8, and a last line
    // without its newline.
    let bytes = [
        format!("k\t{T}\nnot a line\n\t{T}\nk\tsoon\n").into_bytes(),
        vec![0xff, 0xfe, b'\n'],
        format!("k\t{}", T + 1).into_bytes(),
    ]
    .concat();
    std::fs::write(&file, bytes).unwrap();
    let s = FileStore::new(&file);
    assert_eq!(s.used("k", 0), Ok(2));
    s.record("k", T + 2).unwrap();
    assert_eq!(s.used("k", 0), Ok(3));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("k\t{T}\nk\t{}\nk\t{}\n", T + 1, T + 2),
        "a record rewrites only the lines it could read"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_that_cannot_be_read_or_written_is_an_error() {
    let (dir, file) = place("unreadable");
    // A directory where the file should be: neither readable as a file nor replaceable.
    std::fs::create_dir(&file).unwrap();
    let s = FileStore::new(&file);
    let e = s.used("k", 0).unwrap_err();
    assert!(e.contains("cannot read the store"), "{e}");
    assert!(s.record("k", T).is_err());
    assert!(s.ready().is_err());
    // A directory that does not exist is a wrong path, not an empty store.
    let gone = FileStore::new(dir.join("no/such/dir/store.tsv").to_str().unwrap());
    assert!(gone.used("k", 0).unwrap_err().contains("no/such/dir"));
    assert!(gone.record("k", T).is_err());
    assert!(gone.ready().is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_key_with_a_tab_or_a_newline_is_refused() {
    let (dir, file) = place("key");
    let s = FileStore::new(&file);
    for key in ["a\tb", "a\nb", ""] {
        assert!(s.record(key, T).is_err(), "{key:?}");
    }
    assert!(!std::path::Path::new(&file).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn the_file_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, file) = place("mode");
    std::fs::write(&file, "").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    FileStore::new(&file).record("k", T).unwrap();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_missing_file_in_a_writable_directory_is_ready_and_leaves_nothing_behind() {
    let (dir, file) = place("ready");
    let s = FileStore::new(&file);
    s.ready().unwrap();
    s.record("k", T).unwrap();
    s.ready().unwrap();
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["store.tsv"],
        "no probe or temporary file is left"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_directory_that_cannot_be_written_is_not_ready() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, file) = place("readonly");
    FileStore::new(&file).record("k", T).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Root writes anyway: nothing to prove there.
    let writable = std::fs::File::create(dir.join("probe")).is_ok();
    let s = FileStore::new(&file);
    if !writable {
        assert_eq!(s.used("k", 0), Ok(1), "it still reads");
        let e = s.ready().unwrap_err();
        assert!(e.contains("cannot write the store"), "{e}");
        assert!(s.record("k", T + 1).is_err());
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_is_refused_as_the_store_and_never_followed_for_the_temporary_file() {
    let (dir, file) = place("symlink");
    let victim = dir.join("victim");
    std::fs::write(&victim, "keep").unwrap();
    // Where a predictable temporary file would go.
    std::os::unix::fs::symlink(&victim, dir.join("store.tmp")).unwrap();
    std::os::unix::fs::symlink(&victim, dir.join(".store.tsv.tmp")).unwrap();
    let s = FileStore::new(&file);
    s.record("k", T).unwrap();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    let linked = dir.join("linked.tsv");
    std::os::unix::fs::symlink(&victim, &linked).unwrap();
    let l = FileStore::new(linked.to_str().unwrap());
    for e in [
        l.used("k", 0).unwrap_err(),
        l.record("k", T).unwrap_err(),
        l.ready().unwrap_err(),
    ] {
        assert!(e.contains("symbolic link"), "{e}");
    }
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    assert!(linked.is_symlink(), "the link is not replaced");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_leftover_temporary_file_is_skipped_for_a_fresh_name() {
    let (dir, file) = place("collide");
    let path = std::path::Path::new(&file);
    let taken = dir.join(".store.tsv.leftover.tmp");
    std::fs::write(&taken, "old").unwrap();
    let fresh = dir.join(".store.tsv.fresh.tmp");
    let got = write_private_as(b"new", [taken.clone(), fresh.clone()]).unwrap();
    assert_eq!(got, fresh);
    assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "new");
    assert_eq!(
        std::fs::read_to_string(&taken).unwrap(),
        "old",
        "never overwritten"
    );
    // Every candidate taken: an error, and nothing new is left behind.
    let e = write_private_as(b"new", [taken.clone(), fresh.clone()]).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    // The names it makes differ every time.
    assert_ne!(temp_name(path), temp_name(path));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A store whose records fail while it still reads.
struct FailingRecord(MemoryStore);

impl Store for FailingRecord {
    fn record(&self, _key: &str, _at: Time) -> Result<(), String> {
        Err("disk full".into())
    }
    fn used(&self, key: &str, since: Time) -> Result<usize, String> {
        self.0.used(key, since)
    }
}

#[test]
fn after_a_failed_record_a_latched_store_is_not_ready_for_the_rest_of_the_pass() {
    let s = Latched::new(FailingRecord(MemoryStore::default()));
    assert_eq!(s.ready(), Ok(()));
    assert_eq!(s.used("k", 0), Ok(0));
    assert_eq!(s.record("k", T), Err("disk full".into()));
    let e = s.ready().unwrap_err();
    assert!(
        e.contains("could not record") && e.contains("disk full"),
        "{e}"
    );
    assert!(s.used("k", 0).is_err());
    // A store that works is passed through.
    let ok = Latched::new(MemoryStore::default());
    ok.record("k", T).unwrap();
    assert_eq!(ok.used("k", 0), Ok(1));
    assert_eq!(ok.ready(), Ok(()));
}

#[test]
fn the_repair_log_sits_beside_the_store_survives_a_restart_and_keeps_the_latest() {
    let (dir, file) = place("repairs");
    assert_eq!(FileStore::new(&file).repairs(), Ok(vec![]));
    for i in 0..MAX_REPAIRS + 2 {
        FileStore::new(&file)
            .log_repair(&format!("{{\"n\":{i}}}"))
            .unwrap();
    }
    let lines = FileStore::new(&file).repairs().unwrap();
    assert_eq!(lines.len(), MAX_REPAIRS);
    assert_eq!(lines[0], "{\"n\":2}");
    assert_eq!(
        lines.last().unwrap(),
        &format!("{{\"n\":{}}}", MAX_REPAIRS + 1)
    );
    assert!(dir.join("store.tsv.repairs.jsonl").exists());
    // The counters are a file of their own: the log does not count as a use.
    assert_eq!(FileStore::new(&file).used("model_repair", 0), Ok(0));
    assert!(FileStore::new(&file).log_repair("two\nlines").is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_store_in_memory_keeps_its_repairs_and_none_keeps_nothing() {
    let m = MemoryStore::default();
    m.log_repair("a").unwrap();
    assert_eq!(m.repairs(), Ok(vec!["a".to_string()]));
    let l = Latched::new(MemoryStore::default());
    l.log_repair("b").unwrap();
    assert_eq!(l.repairs(), Ok(vec!["b".to_string()]));
    NoStore.log_repair("c").unwrap();
    assert_eq!(NoStore.repairs(), Ok(vec![]));
}
