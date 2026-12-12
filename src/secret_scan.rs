//! Whether a secret ended up in a working copy: after the model ran with its credential, a
//! repair is refused if the credential is in any file of the working copy, in any form the
//! scan knows (as it is, trimmed, or in base64), whether git tracks the file or not and whether
//! the repair's path rules allow it or not. Only git's object store is not searched: what a
//! repair returns is made from the files.

use std::io::Read;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;

/// A secret shorter than this (trimmed) is not searched for: it would match by chance.
const MIN_SECRET_BYTES: usize = 8;
/// How much of a file is read at a time.
const CHUNK: usize = 1024 * 1024;

/// The byte strings that betray `secret`: it trimmed, and the part of its base64 (standard and
/// URL-safe) that does not depend on what comes before or after it, at each of the three
/// offsets it can have.
pub fn forms(secret: &str) -> Vec<Vec<u8>> {
    let s = secret.trim().as_bytes();
    if s.len() < MIN_SECRET_BYTES {
        return Vec::new();
    }
    let mut forms = vec![s.to_vec()];
    for k in 0..3 {
        let mut data = vec![0; k];
        data.extend_from_slice(s);
        let encoded = STANDARD_NO_PAD.encode(&data);
        let core = &encoded[(8 * k).div_ceil(6)..8 * (k + s.len()) / 6];
        forms.push(core.as_bytes().to_vec());
        forms.push(core.replace('+', "-").replace('/', "_").into_bytes());
    }
    forms.sort();
    forms.dedup();
    forms
}

/// Whether `haystack` holds `needle`.
pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Whether the file at `path` holds one of `forms`, read a chunk at a time.
fn holds(path: &Path, forms: &[Vec<u8>]) -> Result<bool, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let keep = forms.iter().map(Vec::len).max().unwrap_or(1) - 1;
    let mut window = Vec::new();
    let mut chunk = vec![0; CHUNK];
    loop {
        let n = file
            .read(&mut chunk)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            return Ok(false);
        }
        window.extend_from_slice(&chunk[..n]);
        if forms.iter().any(|f| contains(&window, f)) {
            return Ok(true);
        }
        window.drain(..window.len().saturating_sub(keep));
    }
}

/// The first file under `dir` (by its path from `dir`, in order) that holds `secret` in one of
/// its [`forms`]. A link is not followed: its target is searched as the text git would commit.
pub fn find(dir: &Path, secret: &str) -> Result<Option<String>, String> {
    let forms = forms(secret);
    if forms.is_empty() {
        return Ok(None);
    }
    walk(dir, "", &forms)
}

fn walk(dir: &Path, rel: &str, forms: &[Vec<u8>]) -> Result<Option<String>, String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        if path == ".git/objects" {
            continue;
        }
        let kind = entry.file_type().map_err(|e| format!("{path}: {e}"))?;
        let found = if kind.is_symlink() {
            let target = std::fs::read_link(entry.path()).map_err(|e| format!("{path}: {e}"))?;
            let target = target.to_string_lossy();
            forms.iter().any(|f| contains(target.as_bytes(), f))
        } else if kind.is_dir() {
            if let Some(found) = walk(&entry.path(), &path, forms)? {
                return Ok(Some(found));
            }
            false
        } else {
            holds(&entry.path(), forms)?
        };
        if found {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

#[cfg(test)]
#[path = "secret_scan_test.rs"]
mod tests;
