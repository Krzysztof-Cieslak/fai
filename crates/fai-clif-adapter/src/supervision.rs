//! Bound native preparation, then cancel a running root and allow cleanup.
//! The enclosing process owner enforces an independent overall time limit.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use crate::ir::{Fault, Result};
use crate::jit::{self, Execution};

// The caller may decode a completed response only after cooperative
// shutdown. A hard stop can leave arbitrarily truncated output.
const CANCELLED: i32 = 124;
const HARD_STOP: i32 = 125;

struct Limits {
    prepare: Duration,
    execute: Duration,
    cleanup: Duration,
}

fn milliseconds(raw: &OsStr, minimum: u64) -> Result<Duration> {
    raw.to_str()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| (minimum..=i32::MAX as u64).contains(&n))
        .map(Duration::from_millis)
        .ok_or_else(|| Fault::new("invalid JIT deadline"))
}

fn watch(limits: Limits, ready: Receiver<()>, cancel: Sender<()>, done: Receiver<()>) -> bool {
    match ready.recv_timeout(limits.prepare) {
        Err(RecvTimeoutError::Disconnected) => return false,
        Err(RecvTimeoutError::Timeout) => std::process::exit(HARD_STOP),
        Ok(()) => {}
    }
    if done.recv_timeout(limits.execute) != Err(RecvTimeoutError::Timeout) {
        return false;
    }
    let _ = cancel.send(());
    if done.recv_timeout(limits.cleanup) == Err(RecvTimeoutError::Timeout) {
        std::process::exit(HARD_STOP);
    }
    true
}

pub(crate) fn run(path: &Path, args: &[OsString], cache: Option<&Path>) -> Result<i32> {
    let (args, shared) = match args {
        [rest @ .., flag] if flag == "--shared-image" => {
            (rest, Some(cache.ok_or_else(|| Fault::new("shared image requires a private cache"))?))
        }
        _ => (args, None),
    };
    let [prepare, execute, cleanup] = args else {
        return Err(Fault::new("expected preparation, execution and cleanup deadlines"));
    };
    let limits = Limits {
        prepare: milliseconds(prepare, 1)?,
        execute: milliseconds(execute, 1)?,
        cleanup: milliseconds(cleanup, 0)?,
    };
    let (ready, started) = mpsc::channel();
    let (cancel, cancellation) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    let monitor = std::thread::Builder::new()
        .name("jit-deadline".into())
        .spawn(move || watch(limits, started, cancel, done))
        .map_err(Fault::new)?;
    // A rejected image drops the ready sender. The monitor then exits
    // immediately, preserving the original validation error.
    let result = crate::read(path).and_then(|bytes| {
        let execution = Execution::Cancellable { ready, cancellation };
        match shared {
            Some(storage) => jit::shared(&bytes, execution, storage),
            None => jit::run(&bytes, execution, cache),
        }
    });
    drop(finished);
    let cancelled = monitor.join().map_err(|_| Fault::new("JIT supervisor stopped"))?;
    result.map(|status| if cancelled && status == 0 { CANCELLED } else { status })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Limits {
        Limits {
            prepare: Duration::from_secs(60),
            execute: Duration::ZERO,
            cleanup: Duration::from_secs(60),
        }
    }

    #[test]
    fn preparation_failure_does_not_request_cancellation() {
        let (ready, started) = mpsc::channel();
        let (cancel, cancelled) = mpsc::channel();
        let (_end, done) = mpsc::channel();
        drop(ready);
        assert!(!watch(limits(), started, cancel, done));
        assert!(cancelled.recv().is_err());
    }

    #[test]
    fn expiry_sends_one_cancellation_and_joins_cleanup() {
        let (ready, started) = mpsc::channel();
        let (cancel, cancelled) = mpsc::channel();
        let (end, done) = mpsc::channel();
        ready.send(()).unwrap();
        let monitor = std::thread::spawn(move || watch(limits(), started, cancel, done));
        cancelled.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!monitor.is_finished());
        drop(end);
        assert!(monitor.join().unwrap());
        assert!(cancelled.recv().is_err());
    }

    #[test]
    fn completed_worker_never_waits_for_cleanup() {
        let (ready, started) = mpsc::channel();
        let (cancel, cancelled) = mpsc::channel();
        let (end, done) = mpsc::channel();
        ready.send(()).unwrap();
        drop(end);
        assert!(!watch(limits(), started, cancel, done));
        assert!(cancelled.recv().is_err());
    }
}
