use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};

use super::*;
use crate::workspace::tests::scratch;

const SECRET: &str = "sk-ant-oat01-canary_SECRET+value/0123456789";

fn write(dir: &Path, path: &str, bytes: &[u8]) {
    let file = dir.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, bytes).unwrap();
}

#[test]
fn the_forms_of_a_secret_are_it_trimmed_and_in_base64_at_any_offset() {
    let forms = forms(&format!("  {SECRET}\n"));
    assert!(forms.iter().any(|f| f == SECRET.as_bytes()));
    // In base64 inside a larger text, whatever comes before it.
    for prefix in ["", "a", "ab", "abc"] {
        let text = format!("{prefix}{SECRET} and more");
        for encoded in [STANDARD.encode(&text), URL_SAFE_NO_PAD.encode(&text)] {
            assert!(
                forms.iter().any(|f| contains(encoded.as_bytes(), f)),
                "{prefix:?} {encoded}"
            );
        }
    }
    // A secret too short to search for without false alarms is not searched for.
    assert!(super::forms("short").is_empty());
    assert!(super::forms("   ").is_empty());
}

#[test]
fn a_secret_anywhere_in_the_working_copy_but_the_object_store_is_found() {
    let dir = scratch("secret-scan");
    write(&dir, "src/lib.rs", b"fn main() {}\n");
    write(&dir, ".git/objects/ab/cdef", SECRET.as_bytes());
    assert_eq!(find(&dir, SECRET).unwrap(), None);
    // Untracked, outside any allowed path, deep or in git's own files: all are searched.
    for path in [
        "notes.txt",
        "deny/deep/x/leak.bin",
        ".git/config",
        ".hidden",
    ] {
        write(&dir, path, format!("x {SECRET} y").as_bytes());
        assert_eq!(find(&dir, SECRET).unwrap().as_deref(), Some(path));
        std::fs::remove_file(dir.join(path)).unwrap();
    }
    // In base64, and from a file with the secret's newline.
    write(
        &dir,
        "b64.txt",
        STANDARD.encode(format!("token={SECRET}")).as_bytes(),
    );
    assert_eq!(
        find(&dir, &format!("{SECRET}\n")).unwrap().as_deref(),
        Some("b64.txt")
    );
    std::fs::remove_file(dir.join("b64.txt")).unwrap();
    // No secret, nothing to search for.
    write(&dir, "notes.txt", SECRET.as_bytes());
    assert_eq!(find(&dir, "").unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_link_is_not_followed_but_its_target_is_searched() {
    let dir = scratch("secret-scan-link");
    let outside = scratch("secret-scan-outside");
    write(&outside, "token", SECRET.as_bytes());
    std::os::unix::fs::symlink(outside.join("token"), dir.join("link")).unwrap();
    assert_eq!(find(&dir, SECRET).unwrap(), None);
    // A link whose target is the secret itself.
    std::os::unix::fs::symlink(SECRET, dir.join("named")).unwrap();
    assert_eq!(find(&dir, SECRET).unwrap().as_deref(), Some("named"));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&outside);
}
