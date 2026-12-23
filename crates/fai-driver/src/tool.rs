//! Identity and provenance of the complete compiler executable.

use serde::Serialize;

/// Complete executable identity, including CLI, formatter, IDE, and daemon code.
pub const TOOL_BUILD_ID: &str = env!("FAI_TOOL_BUILD_ID");

/// Identity of the full active toolchain, including the self-hosted compiler.
#[must_use]
pub fn running_tool_id() -> &'static str {
    crate::candidate::current().map_or(TOOL_BUILD_ID, |kit| kit.identity.as_str())
}

/// Portable compiler metadata, emitted by `fai build-info`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildInfo {
    /// Output schema version.
    pub schema_version: u32,
    /// Semantic package version.
    pub version: &'static str,
    /// Content identity of all declared compiler inputs.
    pub source_id: &'static str,
    /// Executable identity including compiler/build settings.
    pub tool_build_id: &'static str,
    /// Identity used by the native object cache, shared with the tool for Fai installations.
    pub backend_build_id: &'static str,
    /// Native target triple.
    pub target: &'static str,
    /// Profile used to build the compiler.
    pub profile: &'static str,
    /// Whether debug assertions are present. Allocation accounting can also be
    /// enabled independently through the allocation-stats feature.
    pub debug_assertions: bool,
    /// Rust compiler version used to build the executable.
    pub rustc_version: &'static str,
    /// Bundled non-system native libraries, extracted when linking programs.
    pub native_libraries: Vec<&'static str>,
    /// Verified program, adapter and SDK digests for the selected Fai compiler.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_hosted: Option<SelfHosted>,
}

/// Components that determine the active Fai compiler's executable identity.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfHosted {
    /// Self-compiled Fai program.
    pub compiler_sha256: &'static str,
    /// Native machine-code generator.
    pub adapter_sha256: &'static str,
    /// Complete SDK manifest.
    pub sdk_sha256: &'static str,
}

/// Returns metadata without opening a workspace or connecting to a daemon.
#[must_use]
pub fn build_info() -> BuildInfo {
    let candidate = crate::candidate::current();
    #[cfg(feature = "rust-reference")]
    let backend = env!("FAI_COMPILER_BUILD_ID");
    #[cfg(not(feature = "rust-reference"))]
    let backend = TOOL_BUILD_ID;
    BuildInfo {
        schema_version: 1,
        version: env!("CARGO_PKG_VERSION"),
        source_id: candidate.map_or(env!("FAI_TOOL_SOURCE_ID"), |kit| kit.sources.as_str()),
        tool_build_id: running_tool_id(),
        backend_build_id: candidate.map_or(backend, |kit| kit.identity.as_str()),
        target: env!("FAI_TOOL_TARGET"),
        profile: env!("FAI_TOOL_PROFILE"),
        debug_assertions: cfg!(debug_assertions),
        rustc_version: env!("FAI_TOOL_RUSTC"),
        native_libraries: crate::host::runtime_library_names(),
        self_hosted: candidate.map(|kit| SelfHosted {
            compiler_sha256: &kit.compiler_digest,
            adapter_sha256: &kit.adapter_digest,
            sdk_sha256: &kit.sdk_digest,
        }),
    }
}
