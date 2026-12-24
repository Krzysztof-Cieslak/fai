//! Source selections returned by the Fai package manager.

use serde::{Deserialize, Serialize};

use crate::{PackageName, PackagePath};

/// The input files for an executable, including shared library files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutableSources {
    /// Package-local executable name.
    pub name: PackageName,
    /// Its selected entry file.
    pub entry: PackagePath,
    /// Shared library files and this executable's entry, in stable path order.
    pub sources: Vec<PackagePath>,
}

/// Target-local source membership without filesystem or compiler state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourcePlan {
    /// Shared production modules; every executable and test sees these modules.
    pub library: Vec<PackagePath>,
    /// Additional test modules; these are not production module inputs.
    pub tests: Vec<PackagePath>,
    /// Executables with mutually isolated entry files.
    pub executables: Vec<ExecutableSources>,
    /// The declared default executable or the only available entry.
    pub default_run: Option<PackageName>,
}
