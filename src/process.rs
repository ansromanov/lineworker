//! Running a child process with a timeout: its output read while it runs and kept as a bounded
//! tail, the process group killed when it ends. Used by the workspace's git and repository
//! commands and by a model run.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::workspace::Ran;

/// How much of a command's output is kept.
pub(crate) const TAIL: usize = 4000;

/// The end of `text`, at most [`TAIL`] bytes, cut at a character boundary.
fn tail(text: &str) -> String {
    let mut start = text.len().saturating_sub(TAIL);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

type Pipe = Option<Box<dyn Read + Send>>;

/// How much of each stream of a command is kept while it runs; the rest is read and dropped.
const KEEP: usize = 64 * 1024;

/// The last `cap` bytes of a stream.
pub(crate) struct Tail {
    cap: usize,
    buf: std::collections::VecDeque<u8>,
}

impl Tail {
    pub(crate) fn new(cap: usize) -> Tail {
        Tail {
            cap,
            buf: std::collections::VecDeque::with_capacity(cap.min(KEEP)),
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let bytes = &bytes[bytes.len().saturating_sub(self.cap)..];
        let over = (self.buf.len() + bytes.len()).saturating_sub(self.cap);
        self.buf.drain(..over);
        self.buf.extend(bytes);
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.buf.into()
    }
}

/// How long the output of a command that ended is still read: a process it left behind may
/// hold its pipes open; after this the readers are abandoned. A reader whose pipe is held by a
/// process that left the process group stays blocked until that process closes it: an accepted
/// leak, documented next to #154 in docs/design.md.
const READ_GRACE: Duration = Duration::from_secs(2);

/// Kills the process group (unix) or the process tree (Windows) of `pid`, best effort.
fn kill_tree(pid: u32) {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("kill");
        c.args(["-KILL", &format!("-{pid}")]);
        c
    };
    #[cfg(not(unix))]
    let mut cmd = {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        c
    };
    let _ = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// How a process ended, with the last [`KEEP`] bytes of each of its streams.
pub(crate) struct Raw {
    pub ok: bool,
    pub timed_out: bool,
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Runs `cmd` in `dir` for at most `timeout`; the output is read while it runs.
pub(crate) fn spawn(cmd: Command, dir: &Path, timeout: Duration) -> Result<Ran, String> {
    let raw = spawn_raw(cmd, dir, timeout, None)?;
    if raw.timed_out {
        return Ok(Ran {
            ok: false,
            timed_out: true,
            code: None,
            output: format!("timed out after {} s", timeout.as_secs()),
        });
    }
    let mut text = String::from_utf8_lossy(&raw.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&raw.stderr));
    Ok(Ran {
        ok: raw.ok,
        timed_out: false,
        code: raw.code,
        output: tail(&text),
    })
}

/// Runs `cmd` in `dir` for at most `timeout`, with `input` on its standard input (else none);
/// the output is read while it runs. The command gets a process group of its own (unix), which
/// is killed when it ends or times out, so that nothing it started in the background outlives
/// it or keeps the run waiting.
pub(crate) fn spawn_raw(
    mut cmd: Command,
    dir: &Path,
    timeout: Duration,
    input: Option<Vec<u8>>,
) -> Result<Raw, String> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd
        .current_dir(dir)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {:?}: {e}", cmd.get_program()))?;
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        // Written from its own thread, so a child that does not read cannot block the run.
        std::thread::spawn(move || {
            let _ = std::io::Write::write_all(&mut stdin, &bytes);
        });
    }
    let (send, received) = std::sync::mpsc::channel();
    let reader = |pipe: Pipe, which: usize| {
        let send = send.clone();
        std::thread::spawn(move || {
            let mut tail = Tail::new(KEEP);
            if let Some(mut p) = pipe {
                let mut chunk = [0u8; 8192];
                // Read to the end, so the command never blocks on a full pipe.
                while let Ok(n) = p.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    tail.push(&chunk[..n]);
                }
            }
            let _ = send.send((which, tail.into_bytes()));
        });
    };
    reader(child.stdout.take().map(|p| Box::new(p) as _), 0);
    reader(child.stderr.take().map(|p| Box::new(p) as _), 1);
    let pid = child.id();
    let started = Instant::now();
    let (status, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (Some(status), false),
            Ok(None) if started.elapsed() >= timeout => {
                kill_tree(pid);
                let _ = child.kill();
                let _ = child.wait();
                break (None, true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                kill_tree(pid);
                return Err(format!("waiting for {:?}: {e}", cmd.get_program()));
            }
        }
    };
    // Whatever it left running goes too.
    kill_tree(pid);
    let mut streams = [Vec::new(), Vec::new()];
    let deadline = Instant::now() + READ_GRACE;
    for _ in 0..2 {
        let left = deadline.saturating_duration_since(Instant::now());
        match received.recv_timeout(left) {
            Ok((which, bytes)) => streams[which] = bytes,
            Err(_) => break,
        }
    }
    let [stdout, stderr] = streams;
    if timed_out {
        return Ok(Raw {
            ok: false,
            timed_out: true,
            code: None,
            stdout,
            stderr,
        });
    }
    let status = status.ok_or("no exit status")?;
    Ok(Raw {
        ok: status.success(),
        timed_out: false,
        code: status.code(),
        stdout,
        stderr,
    })
}

