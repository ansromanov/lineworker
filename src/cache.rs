//! Conditional requests across runs: remember the `ETag` and body of a read, send
//! `If-None-Match` next time, and on `304 Not Modified` use the remembered body. A `304` does
//! not count against GitHub's primary rate limit, so a second run over unchanged repositories
//! costs mostly 304s.
//!
//! The cache is a JSON file named by `cache_file` in the configuration; without it nothing is
//! remembered. A run keeps only the entries it used, so the file does not grow without bound, and
//! a missing or damaged file is an empty cache, never an error. A deployment needs a volume that
//! survives runs (a CronJob without one gets no benefit). See docs/design.md ("Conditional
//! requests").

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

use serde::{Deserialize, Serialize};

/// Bodies larger than this are not remembered.
const MAX_BODY: usize = 2 * 1024 * 1024;
/// The file never holds more than this much body text.
const MAX_TOTAL: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub etag: String,
    pub body: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    v: u32,
    #[serde(default)]
    entries: HashMap<String, Entry>,
}

/// What a read answered, as far as the cache cares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub etag: Option<String>,
    pub body: String,
}

#[derive(Default)]
pub struct Cache {
    path: Option<PathBuf>,
    /// What the file held when it was opened.
    loaded: Mutex<HashMap<String, Entry>>,
    /// What this run used or learned: what is written back.
    used: Mutex<HashMap<String, Entry>>,
}

impl Cache {
    /// A cache that lives for this process only (tests).
    pub fn memory() -> Cache {
        Cache::default()
    }

    /// A cache in `path`; a missing or damaged file is an empty cache.
    pub fn file(path: &str) -> Cache {
        let loaded = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<Stored>(&t).ok())
            .filter(|s| s.v == 1)
            .map(|s| s.entries)
            .unwrap_or_default();
        Cache {
            path: Some(PathBuf::from(path)),
            loaded: Mutex::new(loaded),
            used: Mutex::new(HashMap::new()),
        }
    }

    /// The entry of `key`, counted as used by this run.
    fn lookup(&self, key: &str) -> Option<Entry> {
        let entry = lock(&self.used)
            .get(key)
            .cloned()
            .or_else(|| lock(&self.loaded).get(key).cloned())?;
        lock(&self.used).insert(key.to_string(), entry.clone());
        Some(entry)
    }

    fn store(&self, key: &str, entry: Entry) {
        lock(&self.used).insert(key.to_string(), entry);
    }

    /// Writes what this run used to the file (atomically); `Ok` and nothing for a memory cache.
    /// What was used then becomes the baseline and the next pass starts with nothing used, so in
    /// a long-running process an entry nobody reads any more is dropped at the next save.
    /// What was used then becomes the baseline and the next pass starts with nothing used, so in
    /// a long-running process an entry nobody reads any more is dropped at the next save.
    pub fn save(&self) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let mut total = 0;
        let mut entries = HashMap::new();
        for (k, e) in lock(&self.used).iter() {
            total += e.body.len();
            if total > MAX_TOTAL {
                break;
            }
            entries.insert(k.clone(), e.clone());
        }
        // The next pass starts from what this one used.
        *lock(&self.loaded) = std::mem::take(&mut *lock(&self.used));
        let text =
            serde_json::to_string(&Stored { v: 1, entries }).map_err(|e| format!("cache: {e}"))?;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, text)
            .map_err(|e| format!("cannot write the cache {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path)
            .map_err(|e| format!("cannot write the cache {}: {e}", path.display()))
    }
}

fn lock(m: &Mutex<HashMap<String, Entry>>) -> MutexGuard<'_, HashMap<String, Entry>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A read through the cache. `send` performs the request, with `If-None-Match` when it is given
/// an ETag. A `304` answers with the remembered body as a `200`; a `2xx` with an ETag is
/// remembered; anything else is returned as it is.
pub fn cached_get(
    cache: &Cache,
    key: &str,
    mut send: impl FnMut(Option<&str>) -> Result<Reply, String>,
) -> Result<Reply, String> {
    let known = cache.lookup(key);
    let mut reply = send(known.as_ref().map(|e| e.etag.as_str()))?;
    if reply.status == 304 {
        if let Some(entry) = known {
            return Ok(Reply {
                status: 200,
                etag: Some(entry.etag),
                body: entry.body,
            });
        }
        // A 304 nobody asked for: read it again without a condition.
        reply = send(None)?;
    }
    if (200..300).contains(&reply.status)
        && let Some(etag) = &reply.etag
        && reply.body.len() <= MAX_BODY
    {
        cache.store(
            key,
            Entry {
                etag: etag.clone(),
                body: reply.body.clone(),
            },
        );
    }
    Ok(reply)
}

/// The key of a read: who reads and what. `login` is a stable account (a GitHub App's bot,
/// whose installation token changes every run); without one a hash of the token stands for the
/// reader, never the token itself.
pub fn key(login: Option<&str>, token: Option<&str>, url: &str) -> String {
    use std::hash::{Hash, Hasher};
    let who = match login {
        Some(login) => format!("login:{login}"),
        None => {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            token.hash(&mut h);
            format!("token:{:016x}", h.finish())
        }
    };
    format!("{who} {url}")
}

/// The `ETag` header of a response.
pub fn etag_of<B>(res: &ureq::http::Response<B>) -> Option<String> {
    res.headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

static GLOBAL: OnceLock<Cache> = OnceLock::new();

/// Turns the cache on for this process, from the file `path`.
pub fn install(path: &str) {
    let _ = GLOBAL.set(Cache::file(path));
}

/// The cache of this process, when one was installed.
pub fn global() -> Option<&'static Cache> {
    GLOBAL.get()
}

#[cfg(test)]
#[path = "cache_test.rs"]
mod tests;
