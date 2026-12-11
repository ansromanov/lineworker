//! Repeating a request whose connection failed.
//!
//! A pod that has just started can be refused by a server behind a NetworkPolicy for a second
//! or two, until the policy is programmed for the pod. Such a request never reached the server,
//! so a read is safe to repeat. Only reads are retried, and only on connection errors.

use std::io::ErrorKind;
use std::time::Duration;

/// How long to wait before each repeat: three repeats, 3.5 s in all.
pub const DELAYS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_millis(1000),
    Duration::from_millis(2000),
];

/// Whether the request did not reach the server because the connection failed.
pub fn is_connect_error(e: &ureq::Error) -> bool {
    matches!(
        e,
        ureq::Error::Io(io) if matches!(
            io.kind(),
            ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
        )
    )
}

/// Runs `op`; while it fails with an error `retryable` accepts, waits for the next of `delays`
/// (through `sleep`) and runs it again. The last error is returned.
pub fn retrying<T, E>(
    delays: &[Duration],
    retryable: impl Fn(&E) -> bool,
    mut sleep: impl FnMut(Duration),
    mut op: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let mut waits = delays.iter();
    loop {
        match op() {
            Err(e) if retryable(&e) => match waits.next() {
                Some(d) => sleep(*d),
                None => return Err(e),
            },
            other => return other,
        }
    }
}

/// A read through `op`, repeated on connection errors with the real clock.
pub fn read<T>(op: impl FnMut() -> Result<T, ureq::Error>) -> Result<T, ureq::Error> {
    retrying(&DELAYS, is_connect_error, std::thread::sleep, op)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const D: [Duration; 3] = DELAYS;

    #[test]
    fn a_failing_connection_is_repeated_with_backoff_until_it_works() {
        let calls = Cell::new(0);
        let slept = RefCell::new(vec![]);
        let r: Result<&str, &str> = retrying(
            &D,
            |e| *e == "refused",
            |d| slept.borrow_mut().push(d),
            || {
                calls.set(calls.get() + 1);
                if calls.get() < 3 {
                    Err("refused")
                } else {
                    Ok("done")
                }
            },
        );
        assert_eq!(r, Ok("done"));
        assert_eq!(calls.get(), 3);
        assert_eq!(*slept.borrow(), vec![D[0], D[1]]);
    }

    #[test]
    fn it_gives_up_after_the_last_delay_and_returns_the_error() {
        let calls = Cell::new(0);
        let r: Result<(), &str> = retrying(
            &D,
            |_| true,
            |_| {},
            || {
                calls.set(calls.get() + 1);
                Err("refused")
            },
        );
        assert_eq!(r, Err("refused"));
        assert_eq!(calls.get(), 4);
    }

    #[test]
    fn other_errors_are_not_repeated() {
        let calls = Cell::new(0);
        let r: Result<(), &str> = retrying(
            &D,
            |e| *e == "refused",
            |_| {},
            || {
                calls.set(calls.get() + 1);
                Err("timeout")
            },
        );
        assert_eq!((r, calls.get()), (Err("timeout"), 1));
    }

    #[test]
    fn only_connection_errors_are_retryable() {
        let io = |k| ureq::Error::Io(std::io::Error::from(k));
        assert!(is_connect_error(&io(ErrorKind::ConnectionRefused)));
        assert!(is_connect_error(&io(ErrorKind::ConnectionReset)));
        assert!(!is_connect_error(&io(ErrorKind::TimedOut)));
        assert!(!is_connect_error(&ureq::Error::HostNotFound));
    }
}
