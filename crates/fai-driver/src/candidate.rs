//! Opt-in native host for a self-built compiler. Package retrieval and lock
//! policy stay in the regular project loader. All language operations on a
//! candidate session go through the Fai compiler, including editor overlays.

mod index;
mod installation;
pub(crate) mod operations;
pub(crate) mod transport;

use std::sync::OnceLock;

pub(crate) use index::query;
pub use index::{Analysis, analysis, document};
use installation::Installation;
pub(crate) use operations::{build, library};
pub use operations::{check, format, image, worker_command};
pub(crate) use transport::Connection;
pub use transport::close_idle;

static ACTIVE: OnceLock<Installation> = OnceLock::new();

/// Activate the verified installation next to the private client executable.
/// No environment variable or project metadata can select a compiler here.
pub fn activate() -> Result<(), String> {
    let path = std::env::current_exe().map_err(|error| error.to_string())?;
    let root = path.parent().and_then(|p| p.parent()).ok_or("missing installation root")?;
    let kit = Installation::open(root)?;
    ACTIVE.set(kit).map_err(|_| "candidate compiler already selected".into())
}

pub(crate) fn current() -> Option<&'static Installation> {
    ACTIVE.get()
}

/// True only in the private distribution's client, daemon and language server.
#[must_use]
pub fn active() -> bool {
    current().is_some()
}
