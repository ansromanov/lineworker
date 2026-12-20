//! The names of a repair Job and of its Secret: see [`crate::repair_job`].

/// FNV-1a (64 bits) of `text`: a stable tag of a repository's name in a Job's name.
fn tag(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h: u64, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// `n` in base 36, lower case: at most 13 characters for a `u64`.
fn base36(mut n: u64) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit((n % 36) as u32, 36).expect("a digit below 36"));
        n /= 36;
        if n == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

/// The name of the Job of one attempt: `lw-repair-<repository tag>-<number>-<time>`, each in base
/// 36 (the tag a 64-bit hash of the repository's name in lower case, the time in seconds). Two
/// attempts of one repository and pull request in different seconds differ; two repositories get
/// the same name only if their tags collide (a 64-bit hash) and the number and the second are the
/// same too. At most 51 characters, so that the Secret of its read token
/// ([`fetch_secret_name`]) is a DNS label too. The Job's annotations name them for people.
pub fn job_name(repo: &str, number: u64, now: crate::model::Time) -> String {
    format!(
        "lw-repair-{}-{}-{}",
        base36(tag(&repo.to_ascii_lowercase())),
        base36(number),
        base36(now.max(0).unsigned_abs())
    )
}

/// The Secret of an attempt's read credential: lineworker creates it after the Job `job`, owned
/// by that Job (so Kubernetes deletes it with the Job), and deletes it after the attempt. The pod
/// cannot start before it exists: a Secret volume that is not optional holds the pod until it
/// can be mounted.
pub fn fetch_secret_name(job: &str) -> String {
    format!("{job}-fetch")
}
