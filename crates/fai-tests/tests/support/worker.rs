//! Run a subprocess assertion under its original or nested libtest name.

use std::process::Command;

pub(super) fn command(name: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    let thread = std::thread::current();
    let worker = match thread.name().and_then(|test| test.rsplit_once("::")) {
        Some((module, _)) => format!("{module}::{name}"),
        None => name.to_owned(),
    };
    command.args(["--exact", &worker, "--nocapture"]);
    command
}

/// A worker can terminate inside the runtime. Preserve the compilation receipt
/// separately so source text in a receipt cannot satisfy a diagnostic assertion.
pub(super) fn stderr(bytes: &[u8]) -> String {
    let mut messages = String::new();
    for line in String::from_utf8_lossy(bytes).split_inclusive('\n') {
        if line.starts_with("FAI_RETAINED_IMAGE:") {
            eprint!("{line}");
        } else {
            messages.push_str(line);
        }
    }
    messages
}
