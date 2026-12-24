//! Native host for the self-built compiler. Package retrieval and lock policy
//! stay in the project loader. All language operations on a session go
//! through the Fai compiler, including editor overlays.

mod inspection;
mod installation;
pub(crate) mod operations;
mod tool;
pub(crate) mod transport;

use std::sync::OnceLock;

pub(crate) use inspection::query;
pub use inspection::{editor_diagnostics, editor_read};
use installation::Installation;
pub(crate) use operations::{build, library};
pub use operations::{check, format, image, worker_command};
pub use tool::Tool;
pub(crate) use transport::Connection;
pub use transport::close_idle;

static ACTIVE: OnceLock<Installation> = OnceLock::new();

/// Activate the verified installation next to the client executable.
/// No environment variable or project metadata can select a compiler here.
pub fn activate() -> Result<(), String> {
    let path = std::env::current_exe().map_err(|error| error.to_string())?;
    let root = path.parent().and_then(|p| p.parent()).ok_or("missing installation root")?;
    activate_at(root)
}

/// Connect an embedding host to a matching installation, before opening any
/// sessions. The native host identity and every file are checked on activation.
pub fn activate_at(root: &std::path::Path) -> Result<(), String> {
    if !root.is_absolute() {
        return Err("expected an absolute compiler installation root".into());
    }
    let kit = Installation::open(root)?;
    ACTIVE.set(kit).map_err(|_| "compiler already selected".into())
}

pub(crate) fn current() -> Option<&'static Installation> {
    ACTIVE.get()
}

/// Whether this process has selected its Fai compiler.
#[must_use]
pub fn active() -> bool {
    current().is_some()
}

#[cfg(test)]
pub(crate) fn activate_for_tests() {
    static COMPILER: std::sync::Once = std::sync::Once::new();
    COMPILER.call_once(|| {
        let client = std::env::var_os("FAI_BOOTSTRAP_TEST_CLIENT").unwrap();
        let root = std::path::Path::new(&client).parent().unwrap().parent().unwrap();
        activate_at(root).unwrap();
    });
}

#[cfg(test)]
pub(crate) fn source_identity(session: &crate::Session, file: fai_db::SourceFile) -> blake3::Hash {
    transport::fingerprint(session, &transport::Request::new("check", &[file]))
        .expect("registered workspace input")
}
