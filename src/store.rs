//! State that pull request comments cannot hold: counters (budgets) and usage across runs.
//! See docs/adr/0001-planner-executor-state.md.
//!
//! The no-model actions consult no budget, so a run only records what it did; the limit of
//! model repairs across every repository (`[model] repairs_per_day`) reads it back.
//! [`MemoryStore`] lives for one process; [`FileStore`] survives runs and restarts.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::model::Time;

const DAY: Time = 24 * 3600;

/// How many model repair attempts the log keeps (the latest).
pub const MAX_REPAIRS: usize = 500;

pub trait Store {
    /// Records one use of `key` at `at`.
    fn record(&self, key: &str, at: Time) -> Result<(), String>;
    /// How many uses of `key` were recorded at or after `since`; an error when the store
    /// cannot be read, so that a limit fails closed.
    fn used(&self, key: &str, since: Time) -> Result<usize, String>;
    /// Whether the store can be read and written now: checked before a run it must count
    /// starts, so that a wrong or read-only place fails closed before anything is spent.
    fn ready(&self) -> Result<(), String> {
        Ok(())
    }
    /// Logs one model repair attempt, a line of JSON ([`crate::repair_log`]); only the latest
    /// [`MAX_REPAIRS`] are kept.
    fn log_repair(&self, _line: &str) -> Result<(), String> {
        Ok(())
    }
    /// The logged attempts, oldest first.
    fn repairs(&self) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
}

/// A store that remembers nothing: the default while no budget exists.
pub struct NoStore;

impl Store for NoStore {
    fn record(&self, _key: &str, _at: Time) -> Result<(), String> {
        Ok(())
    }
    fn used(&self, _key: &str, _since: Time) -> Result<usize, String> {
        Ok(0)
    }
}

/// A store in memory, for tests and for one process.
#[derive(Default)]
pub struct MemoryStore(RefCell<Vec<(String, Time)>>, RefCell<Vec<String>>);

impl Store for MemoryStore {
    fn record(&self, key: &str, at: Time) -> Result<(), String> {
        self.0.borrow_mut().push((key.to_string(), at));
        Ok(())
    }
    fn used(&self, key: &str, since: Time) -> Result<usize, String> {
        Ok(count(&self.0.borrow(), key, since))
    }
    fn log_repair(&self, line: &str) -> Result<(), String> {
        let mut lines = self.1.borrow_mut();
        lines.push(line.to_string());
        let extra = lines.len().saturating_sub(MAX_REPAIRS);
        lines.drain(..extra);
        Ok(())
    }
    fn repairs(&self) -> Result<Vec<String>, String> {
        Ok(self.1.borrow().clone())
    }
}

fn count(uses: &[(String, Time)], key: &str, since: Time) -> usize {
    uses.iter()
        .filter(|(k, at)| k == key && *at >= since)
        .count()
}

/// A store in a file (`[model] store_file`): one `key<TAB>time` line per use. Every record
/// rewrites the file through a new temporary file beside it (created exclusively, mode 0600,
/// synced, then renamed), and keeps only the uses of the last 24 hours, so the file stays small.
/// A missing file in an existing directory is an empty store; a missing directory, a symbolic
/// link as the file, or a file that cannot be read is an error, so a limit fails closed. A line
/// that cannot be read (a torn or edited one) is left out. One process per file: two
/// lineworkers writing it at once can lose a use. The repair log is a file beside it
/// (`<store_file>.repairs.jsonl`), written the same way.
pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub fn new(path: &str) -> FileStore {
        FileStore { path: path.into() }
    }

    /// The file in its resolved directory; a symbolic link as the file itself is refused.
    fn place(&self) -> Result<PathBuf, String> {
        let shown = self.path.display();
        let name = self
            .path
            .file_name()
            .ok_or_else(|| format!("the store {shown} names no file"))?;
        let parent = match self.path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => std::path::Path::new("."),
        };
        let dir = std::fs::canonicalize(parent)
            .map_err(|e| format!("cannot read the store {shown}: its directory: {e}"))?;
        let path = dir.join(name);
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(format!(
                "the store {shown} is a symbolic link; name the file itself"
            ));
        }
        Ok(path)
    }

    fn load(&self) -> Result<(PathBuf, Vec<(String, Time)>), String> {
        let path = self.place()?;
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((path, vec![])),
            Err(e) => return Err(format!("cannot read the store {}: {e}", path.display())),
        };
        let uses = String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(|l| {
                let (k, t) = l.split_once('\t')?;
                Some((k.to_string(), t.trim().parse().ok()?))
            })
            .filter(|(k, _): &(String, Time)| !k.is_empty())
            .collect();
        Ok((path, uses))
    }

    /// The repair log beside the store, and its lines.
    fn load_repairs(&self) -> Result<(PathBuf, Vec<String>), String> {
        let store = self.place()?;
        let mut name = store.file_name().unwrap_or_default().to_os_string();
        name.push(".repairs.jsonl");
        let path = store.with_file_name(name);
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(format!(
                "the repair log {} is a symbolic link",
                path.display()
            ));
        }
        match std::fs::read(&path) {
            Ok(b) => {
                let lines = String::from_utf8_lossy(&b)
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(str::to_string)
                    .collect();
                Ok((path, lines))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((path, vec![])),
            Err(e) => Err(format!(
                "cannot read the repair log {}: {e}",
                path.display()
            )),
        }
    }
}

/// Replaces `path` with `text` through a new private file beside it.
fn replace(path: &std::path::Path, text: &str, what: &str) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("cannot write the {what} {}: {e}", path.display());
    let tmp = write_private(path, text.as_bytes()).map_err(fail)?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        fail(e)
    })
}

impl Store for FileStore {
    fn record(&self, key: &str, at: Time) -> Result<(), String> {
        if key.is_empty() || key.contains(['\t', '\n', '\r']) {
            return Err(format!(
                "a store key may not hold a tab or a newline: {key:?}"
            ));
        }
        let (path, mut uses) = self.load()?;
        uses.retain(|(_, t)| at - *t < DAY);
        uses.push((key.to_string(), at));
        let text: String = uses.iter().map(|(k, t)| format!("{k}\t{t}\n")).collect();
        replace(&path, &text, "store")
    }
    fn used(&self, key: &str, since: Time) -> Result<usize, String> {
        Ok(count(&self.load()?.1, key, since))
    }
    fn ready(&self) -> Result<(), String> {
        let (path, _) = self.load()?;
        let tmp = write_private(&path, b"")
            .map_err(|e| format!("cannot write the store {}: {e}", path.display()))?;
        std::fs::remove_file(&tmp)
            .map_err(|e| format!("cannot write the store {}: {e}", path.display()))
    }
    fn log_repair(&self, line: &str) -> Result<(), String> {
        if line.contains(['\n', '\r']) {
            return Err("a repair log line may not hold a newline".into());
        }
        let (path, mut lines) = self.load_repairs()?;
        lines.push(line.to_string());
        let extra = lines.len().saturating_sub(MAX_REPAIRS);
        let text: String = lines[extra..].iter().map(|l| format!("{l}\n")).collect();
        replace(&path, &text, "repair log")
    }
    fn repairs(&self) -> Result<Vec<String>, String> {
        Ok(self.load_repairs()?.1)
    }
}

/// Writes `bytes` to a new file beside `path` (never an existing one, never through a link),
/// readable by its owner only, synced to the disk; returns its path. A name already taken (a
/// leftover of a crash) is skipped for a fresh one, a few times; nothing is left behind on an
/// error.
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    write_private_as(bytes, (0..8).map(|_| temp_name(path)))
}

/// A fresh name for a temporary file beside `path`.
fn temp_name(path: &std::path::Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(
        ".{name}.{}.{nanos}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// [`write_private`] into the first of `names` that does not exist yet.
fn write_private_as(
    bytes: &[u8],
    names: impl IntoIterator<Item = PathBuf>,
) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut taken = std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free name for a temporary file",
    );
    for tmp in names {
        let mut file = match options.open(&tmp) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                taken = e;
                continue;
            }
            Err(e) => return Err(e),
        };
        return match file.write_all(bytes).and_then(|()| file.sync_all()) {
            Ok(()) => Ok(tmp),
            Err(e) => {
                drop(file);
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        };
    }
    Err(taken)
}

/// A store that, once a record failed, is neither ready nor readable for the rest of its life
/// (one pass): a use it could not keep must not be spent again by a later repository.
pub struct Latched<S> {
    inner: S,
    failed: Mutex<Option<String>>,
}

impl<S: Store> Latched<S> {
    pub fn new(inner: S) -> Latched<S> {
        Latched {
            inner,
            failed: Mutex::new(None),
        }
    }

    fn check(&self) -> Result<(), String> {
        match &*self.failed.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(e) => Err(format!("the store could not record a use earlier: {e}")),
            None => Ok(()),
        }
    }
}

impl<S: Store> Store for Latched<S> {
    fn record(&self, key: &str, at: Time) -> Result<(), String> {
        self.inner.record(key, at).inspect_err(|e| {
            *self.failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(e.clone());
        })
    }
    fn used(&self, key: &str, since: Time) -> Result<usize, String> {
        self.check()?;
        self.inner.used(key, since)
    }
    fn ready(&self) -> Result<(), String> {
        self.check()?;
        self.inner.ready()
    }
    fn log_repair(&self, line: &str) -> Result<(), String> {
        self.inner.log_repair(line)
    }
    fn repairs(&self) -> Result<Vec<String>, String> {
        self.inner.repairs()
    }
}

/// Problems already reported, so that one is said once: a label the configuration lacks is
/// reported the first time, not on every pass (see [`crate::act::execute`]).
#[derive(Default)]
pub struct Reported(Mutex<BTreeSet<String>>);

impl Reported {
    pub const fn new() -> Reported {
        Reported(Mutex::new(BTreeSet::new()))
    }

    /// Whether `problem` is reported here for the first time; it is remembered.
    pub fn first(&self, problem: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(problem.to_string())
    }
}

static REPORTED: Reported = Reported::new();

/// The problems this process reported.
pub fn reported() -> &'static Reported {
    &REPORTED
}

#[cfg(test)]
#[path = "store_test.rs"]
mod file_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_are_counted_per_key_from_a_time_on() {
        let s = MemoryStore::default();
        s.record("a", 10).unwrap();
        s.record("a", 20).unwrap();
        s.record("b", 20).unwrap();
        assert_eq!(s.used("a", 0), Ok(2));
        assert_eq!(s.used("a", 15), Ok(1));
        assert_eq!(s.used("c", 0), Ok(0));
        NoStore.record("a", 1).unwrap();
        assert_eq!(NoStore.used("a", 0), Ok(0));
    }

    #[test]
    fn a_problem_is_reported_the_first_time_only() {
        let r = Reported::new();
        assert!(r.first("acme/shop: no label"));
        assert!(!r.first("acme/shop: no label"));
        assert!(r.first("acme/other: no label"));
    }
}
