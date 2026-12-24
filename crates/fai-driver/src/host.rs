//! Package identities, build results and native linker selection for the workspace host.

use camino::Utf8PathBuf;
use fai_db::{Db, SourceFile};
use fai_diagnostics::wire::{DiagnosticWire, to_wire};
use fai_diagnostics::{Diagnostic, SCHEMA_VERSION};
use fai_span::SpanResolver;
use serde::Serialize;

include!(concat!(env!("OUT_DIR"), "/runtime_libraries.rs"));

/// Names of the non-system native libraries included in the runtime SDK.
pub(crate) fn runtime_library_names() -> Vec<&'static str> {
    RUNTIME_LIBRARIES.iter().map(|(name, _)| *name).collect()
}

/// Package and source-role prefix shared by native symbols and test identities.
/// The module name comes from the active compiler's parser.
pub(crate) fn module_prefix(db: &dyn Db, file: SourceFile) -> String {
    let package = match file.origin(db) {
        fai_db::SourceOrigin::Package(id) => fai_db::package_environment(db, id).map_or_else(
            || format!("unregistered:{}", id.index()),
            |package| package.key(db).clone(),
        ),
        _ if matches!(file.role(db), fai_db::SourceRole::Library) => return String::new(),
        fai_db::SourceOrigin::User => "legacy".to_owned(),
        fai_db::SourceOrigin::StandardLibrary => "std".to_owned(),
    };
    let role = match file.role(db) {
        fai_db::SourceRole::Library => "library".to_owned(),
        fai_db::SourceRole::Test => "test".to_owned(),
        fai_db::SourceRole::Executable(name) => format!("executable:{name}"),
    };
    let mut hash = blake3::Hasher::new();
    hash.update(b"fai.package-symbol.v1\0");
    hash.update(&(package.len() as u64).to_le_bytes());
    hash.update(package.as_bytes());
    hash.update(role.as_bytes());
    format!("package:{}:", hash.finalize().to_hex())
}

/// The outcome of a native build.
#[derive(Debug, Clone)]
pub struct BuildOutcome {
    /// The produced executable, if the build succeeded.
    pub artifact: Option<Utf8PathBuf>,
    /// Diagnostics produced (compile errors, or a link failure).
    pub diagnostics: Vec<Diagnostic>,
    /// Whether the build produced an artifact.
    pub ok: bool,
}

/// The JSON envelope for `fai build`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildOutput {
    /// Output schema version.
    pub schema_version: u32,
    /// The produced executable's path, if any.
    pub artifact: Option<String>,
    /// The build's diagnostics, in wire form.
    pub diagnostics: Vec<DiagnosticWire>,
    /// Whether the build succeeded.
    pub ok: bool,
}

impl BuildOutcome {
    /// Builds the JSON wire envelope.
    #[must_use]
    pub fn to_output(&self, resolver: &dyn SpanResolver) -> BuildOutput {
        BuildOutput {
            schema_version: SCHEMA_VERSION,
            artifact: self.artifact.as_ref().map(ToString::to_string),
            diagnostics: to_wire(&self.diagnostics, resolver),
            ok: self.ok,
        }
    }

    /// Renders the outcome for humans (diagnostics, then the artifact path).
    #[cfg(feature = "rust-reference")]
    #[must_use]
    pub fn render_human(&self, resolver: &dyn SpanResolver, color: bool) -> String {
        use std::fmt::Write as _;
        let mut out = fai_diagnostics::render_human(&self.diagnostics, resolver, color);
        if let Some(artifact) = &self.artifact {
            let _ = writeln!(out, "built {artifact}");
        }
        out
    }
}

/// The `-L<dir>` / `-l<name>` linker flags for the project's declared native
/// libraries (Unix `cc` syntax).
pub(crate) fn native_lib_flags(native: &crate::manifest::NativeDeps) -> Vec<String> {
    let mut flags = Vec::new();
    for dir in &native.lib_dirs {
        flags.push(format!("-L{}", dir.display()));
        if !native.frameworks.is_empty() {
            flags.push(format!("-F{}", dir.display()));
        }
    }
    for lib in &native.libs {
        flags.push(format!("-l{lib}"));
    }
    for framework in &native.frameworks {
        flags.push("-framework".to_owned());
        flags.push(framework.clone());
    }
    flags
}

pub(crate) fn select_msvc_linker(
    explicit: Option<std::path::PathBuf>,
    tools: Option<&std::path::Path>,
    host: &str,
    target: &str,
) -> std::path::PathBuf {
    if let Some(explicit) = explicit {
        return explicit;
    }
    if let Some(tools) = tools {
        for host in [host, target, "x64"] {
            let linker =
                tools.join("bin").join(format!("Host{host}")).join(target).join("link.exe");
            if linker.is_file() {
                return linker;
            }
        }
    }
    "link.exe".into()
}

/// Select the host linker independently of the producer of the object files.
pub(crate) fn host_linker() -> std::path::PathBuf {
    if !cfg!(target_env = "msvc") {
        return std::env::var_os("CC").map_or_else(|| "cc".into(), Into::into);
    }
    let target = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        arch => arch,
    };
    let host = std::env::var("VSCMD_ARG_HOST_ARCH").unwrap_or_else(|_| target.into());
    let tools = std::env::var_os("VCToolsInstallDir").map(std::path::PathBuf::from);
    // Developer-shell metadata avoids a same-named Unix utility earlier on a
    // Git Bash PATH. Explicit user selection continues to take precedence.
    select_msvc_linker(
        std::env::var_os("FAI_LINKER").map(Into::into),
        tools.as_deref(),
        &host,
        target,
    )
}
