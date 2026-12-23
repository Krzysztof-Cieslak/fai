//! Named suite identities, worker deadlines and diagnostic details.

use super::ContractSource;
#[cfg(test)]
use super::ContractSourceOrigin;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[cfg(feature = "rust-reference")]
mod reference;
#[cfg(feature = "rust-reference")]
pub use reference::*;

pub(super) fn discovery_timeout() -> Duration {
    Duration::from_millis(
        std::env::var("FAI_TEST_DISCOVERY_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(10_000),
    )
}

pub(super) fn cleanup_timeout() -> Duration {
    Duration::from_millis(
        std::env::var("FAI_TEST_CLEANUP_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(5_000),
    )
}

/// Named test runner selection controls.
#[derive(Debug, Clone, Copy, Default)]
pub struct TestOptions {
    /// Discover and list selected cases without executing bodies or fixtures.
    pub list: bool,
    /// Reject every focus marker in the requested sources, before name filtering.
    pub deny_focused: bool,
}

/// A failure returned by Fai; `source` is resolved against captured coordinates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Issue {
    /// Rendered actual value.
    pub actual: String,
    /// Additional contextual messages.
    pub context: Vec<String>,
    /// Rendered expected value.
    pub expected: String,
    /// Assertion or operation failure.
    pub kind: String,
    /// Primary explanation.
    pub message: String,
    /// Compiler-issued source-site key.
    pub source: String,
}

/// The worker's returned checks or a supervisor-detected failure.
#[cfg(feature = "rust-reference")]
#[derive(Debug)]
pub enum Completion {
    /// Normal return, potentially containing failed checks.
    Passed(Vec<Issue>),
    /// A worker preparation or protocol error, rather than a process crash.
    Errored(String),
    /// Abnormal worker termination and captured diagnostics.
    Crashed(String),
    /// Deadline expiration, retaining any checks returned during cleanup grace.
    TimedOut(String, Vec<Issue>),
}

/// A supervisor outcome is independent of the text printed by a test.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Termination {
    Crash,
    Timeout,
}

impl Termination {
    pub(super) fn issue(self, source: &str, message: &str) -> Issue {
        let reason = match self {
            Self::Crash => "crashed",
            Self::Timeout => "timed out",
        };
        Issue {
            kind: "operation".to_owned(),
            message: format!("test worker {reason}: {message}"),
            actual: String::new(),
            expected: String::new(),
            context: Vec::new(),
            source: source.to_owned(),
        }
    }
}

#[cfg(feature = "rust-reference")]
pub(super) fn discovery_error(completion: &Completion) -> String {
    format!("could not discover test suite: {completion:?}")
}

pub(super) fn identity(source: &ContractSource, suite: &str, path: &[String]) -> String {
    serde_json::to_string(&(source, suite, "tests", path)).expect("test identity is serializable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "rust-reference")]
    #[test]
    fn capture_stops_after_the_worker_even_if_a_writer_remains_open() {
        let (reader, writer) = fai_runtime::host_output().unwrap();
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let output = reference::capture(reader, stopped);
        drop(writer);
        assert!(output.contains("output truncated"));
    }

    #[test]
    fn names_and_package_scopes_cannot_alias_in_test_identities() {
        let source = ContractSource {
            file: "tests/Checks.fai".to_owned(),
            origin: ContractSourceOrigin::User,
        };
        assert_ne!(
            identity(&source, "package-a", &["one".to_owned()]),
            identity(&source, "package-b", &["one".to_owned()])
        );
        assert_ne!(
            identity(&source, "package-a", &["one::two".to_owned()]),
            identity(&source, "package-a", &["one".to_owned(), "two".to_owned()])
        );
    }
}
