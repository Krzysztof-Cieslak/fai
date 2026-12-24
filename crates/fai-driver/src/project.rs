//! Filesystem preparation of local package graphs before publishing compiler inputs.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::Arc,
};

use camino::{Utf8Path, Utf8PathBuf};
use fai_db::SourceRole;
use fai_diagnostics::{Diagnostic, DiagnosticCode};
use fai_package::{
    ActiveConfiguration, Dependency, GitPackage, GitSelector, ManifestDocument, ManifestKind,
    Override, PackagePath, PackageVersion, SourcePlan, TargetPlatform,
};
use fai_span::SourceMap;

use crate::{DriverError, NativeDeps};

pub(crate) mod layout;
mod resolution;

/// Package preparation policy shared by CLI, daemon, and language server.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ProjectOptions {
    /// Ignore personal root overrides.
    pub no_local: bool,
    /// Forbid changes to selected graph records.
    pub locked: bool,
    /// Forbid all Git network activity.
    pub offline: bool,
    /// Bypass a configured vendor source tree.
    pub no_vendor: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum PreparePolicy {
    #[default]
    Conservative,
    Resolve,
    Update(Vec<String>),
}

#[derive(Clone)]
pub(crate) struct PrepareMode {
    pub policy: PreparePolicy,
    pub metadata_only: bool,
    pub inspect: bool,
    pub selection_only: bool,
    pub write: bool,
    pub targets: Vec<TargetPlatform>,
    pub manifest_edits: BTreeMap<Utf8PathBuf, String>,
    pub preview: Option<Arc<DependencyPreview>>,
    pub expected_inputs: BTreeMap<Utf8PathBuf, fai_package::Digest>,
    pub release_validation: bool,
    pub transports: BTreeMap<fai_package::GitRepository, fai_package::GitRepository>,
    pub cache_dir: Option<Utf8PathBuf>,
    pub root_alias: Option<GitPackage>,
    pub toolchain_probe: bool,
}

impl Default for PrepareMode {
    fn default() -> Self {
        Self {
            policy: PreparePolicy::Conservative,
            metadata_only: false,
            inspect: false,
            selection_only: false,
            write: true,
            targets: Vec::new(),
            manifest_edits: BTreeMap::new(),
            preview: None,
            expected_inputs: BTreeMap::new(),
            release_validation: false,
            transports: BTreeMap::new(),
            cache_dir: None,
            root_alias: None,
            toolchain_probe: false,
        }
    }
}

/// Located project failures, renderable even before a compiler session exists.
#[derive(Debug, Clone)]
pub struct ProjectError {
    /// Human-readable diagnostics with source excerpts.
    pub human: String,
    /// Stable wire diagnostics with resolved file locations.
    pub diagnostics: Vec<fai_diagnostics::wire::DiagnosticWire>,
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.human.trim_end())
    }
}
impl std::error::Error for ProjectError {}

impl From<fai_package::ProviderFailure> for DriverError {
    fn from(error: fai_package::ProviderFailure) -> Self {
        let diagnostic = Diagnostic::error(error.code, &error.message, crate::tooling_span());
        Self::Project(Box::new(ProjectError {
            human: format!("error [{}]: {}\n", error.code.as_str(), error.message),
            diagnostics: fai_diagnostics::wire::to_wire(&[diagnostic], &SourceMap::new()),
        }))
    }
}

impl From<fai_package::LockError> for DriverError {
    fn from(error: fai_package::LockError) -> Self {
        fai_package::ProviderFailure { code: error.code, message: error.message }.into()
    }
}

#[derive(Clone)]
pub(crate) struct PreparedSource {
    pub path: Utf8PathBuf,
    pub package: String,
    pub role: SourceRole,
    pub selected: bool,
    pub read_only: bool,
}

#[derive(Clone)]
pub(crate) struct PreparedPackage {
    pub dependencies: BTreeMap<String, String>,
    pub development: BTreeMap<String, String>,
    pub native: NativeDeps,
}

#[derive(Clone)]
pub(crate) struct PreparedEntry {
    pub name: String,
    pub path: Utf8PathBuf,
    pub package: String,
}

#[derive(Clone)]
pub(crate) struct PreparedProject {
    pub base: Utf8PathBuf,
    pub packages: BTreeMap<String, PreparedPackage>,
    pub sources: Vec<PreparedSource>,
    pub entries: Vec<PreparedEntry>,
    pub default_entry: Option<(String, String)>,
    pub local: bool,
    pub roots: Vec<(String, Utf8PathBuf)>,
    pub observed: Vec<(Utf8PathBuf, fai_package::Digest)>,
    pub absent_metadata: BTreeSet<Utf8PathBuf>,
    pub configuration_root: Utf8PathBuf,
    pub lock: Option<fai_package::LockFile>,
    pub previous_lock: Option<fai_package::LockFile>,
    pub original_lock: Option<String>,
    pub targets: Vec<TargetPlatform>,
    pub stale_graphs: Vec<String>,
    pub notices: Vec<String>,
    pub required_compiler: Option<PackageVersion>,
}

// A dependency name and version are derived from one immutable preview.
// Its lock can seed the edit only with the same root and metadata inputs.
pub(crate) struct DependencyPreview {
    root: Utf8PathBuf,
    lock: fai_package::LockFile,
    inputs: BTreeMap<String, Option<fai_package::Digest>>,
}

impl PreparedProject {
    pub(crate) fn preconditions(
        &self,
    ) -> impl Iterator<Item = (String, Option<fai_package::Digest>)> {
        self.observed
            .iter()
            .map(|(path, digest)| (path.to_string(), Some(digest.clone())))
            .chain(self.absent_metadata.iter().map(|path| (path.to_string(), None)))
    }

    pub(crate) fn into_preview(self) -> Option<Arc<DependencyPreview>> {
        let inputs = self.preconditions().collect();
        Some(Arc::new(DependencyPreview {
            root: self.configuration_root,
            lock: self.lock?,
            inputs,
        }))
    }
}

struct LoadedPackage {
    directory: Utf8PathBuf,
    active: ActiveConfiguration,
    plan: SourcePlan,
}

#[derive(Clone)]
struct RootOverride {
    rule: Override,
    directory: Utf8PathBuf,
    document: Arc<ManifestDocument>,
    index: usize,
}

struct Loader<'a> {
    layout: layout::Layout,
    base: Utf8PathBuf,
    configuration_root: Utf8PathBuf,
    target: TargetPlatform,
    compiler: PackageVersion,
    overlays: &'a [Utf8PathBuf],
    sources: SourceMap,
    documents: BTreeMap<Utf8PathBuf, Arc<ManifestDocument>>,
    loaded: BTreeMap<(Utf8PathBuf, bool), Arc<LoadedPackage>>,
    shared: Vec<RootOverride>,
    local: Vec<RootOverride>,
    project: PreparedProject,
    mode: PrepareMode,
    observed: BTreeMap<Utf8PathBuf, fai_package::Digest>,
    vendor_dir: Option<Utf8PathBuf>,
}

/// Returns `None` for a directory/legacy-native project.
pub(crate) fn prepare_with_options(
    root: &Utf8Path,
    overlays: &[Utf8PathBuf],
    options: &ProjectOptions,
) -> Result<Option<PreparedProject>, DriverError> {
    prepare_selected(root, overlays, options, None)
}

fn prepare_selected(
    root: &Utf8Path,
    overlays: &[Utf8PathBuf],
    options: &ProjectOptions,
    selector: Option<&str>,
) -> Result<Option<PreparedProject>, DriverError> {
    prepare_request(root, overlays, options, selector, PrepareMode::default())
}

pub(crate) fn prepare_request(
    root: &Utf8Path,
    overlays: &[Utf8PathBuf],
    options: &ProjectOptions,
    selector: Option<&str>,
    mode: PrepareMode,
) -> Result<Option<PreparedProject>, DriverError> {
    if !root.join(fai_package::MANIFEST_NAME).is_file() {
        return Ok(None);
    }
    let base = canonical(root)?;
    let mut loader = Loader {
        base: base.clone(),
        configuration_root: base.clone(),
        target: TargetPlatform::parse(&target_lexicon::HOST.to_string())
            .map_err(|error| project_message(error.to_string()))?,
        compiler: PackageVersion::parse(env!("CARGO_PKG_VERSION"))
            .map_err(|error| project_message(error.to_string()))?,
        overlays,
        layout: layout::Layout::default(),
        sources: SourceMap::new(),
        documents: BTreeMap::new(),
        loaded: BTreeMap::new(),
        shared: Vec::new(),
        local: Vec::new(),
        project: PreparedProject {
            base: base.clone(),
            packages: BTreeMap::new(),
            sources: Vec::new(),
            entries: Vec::new(),
            default_entry: None,
            local: false,
            roots: Vec::new(),
            observed: Vec::new(),
            absent_metadata: BTreeSet::new(),
            configuration_root: base.clone(),
            lock: None,
            previous_lock: None,
            original_lock: None,
            targets: Vec::new(),
            stale_graphs: Vec::new(),
            notices: Vec::new(),
            required_compiler: None,
        },
        mode,
        observed: BTreeMap::new(),
        vendor_dir: None,
    };
    let document = loader.document(&base.join(fai_package::MANIFEST_NAME), false)?;
    if document.kind() == ManifestKind::LegacyNative {
        return Ok(None);
    }
    let mut roots = if !loader.mode.release_validation && document.manifest().workspace.is_some() {
        loader.members(&base, &document)?
    } else {
        vec![base.clone()]
    };
    if document.manifest().workspace.is_some()
        && document.manifest().package.is_some()
        && !roots.contains(&base)
    {
        roots.push(base.clone());
    }
    let mut configuration = document.clone();
    if !loader.mode.release_validation && document.manifest().workspace.is_none() {
        for ancestor in base.ancestors().skip(1) {
            let path = ancestor.join(fai_package::MANIFEST_NAME);
            if !path.is_file() {
                continue;
            }
            let parent = loader.document(&path, false)?;
            if parent.manifest().workspace.is_some() {
                if loader.members(ancestor, &parent)?.contains(&base) {
                    loader.configuration_root = ancestor.to_owned();
                    configuration = parent;
                }
                break;
            }
        }
    }
    loader.project.required_compiler = configuration.manifest().toolchain.clone();
    if loader.mode.toolchain_probe {
        return Ok(Some(loader.project));
    }
    if !loader.mode.release_validation
        && let Some(pin) = &configuration.manifest().toolchain
        && pin != &loader.compiler
    {
        return Err(loader.error(
            &configuration,
            "toolchain.version",
            fai_package::COMPILER_MISMATCH,
            format!("project requires Fai {pin}; the selected compiler is {}", loader.compiler),
        ));
    }
    loader.shared = configuration
        .manifest()
        .overrides
        .iter()
        .enumerate()
        .map(|(index, rule)| RootOverride {
            rule: rule.clone(),
            directory: loader.configuration_root.clone(),
            document: configuration.clone(),
            index,
        })
        .collect();
    let local_path = loader.configuration_root.join("fai.local.toml");
    if loader.mode.release_validation {
        loader.shared.clear();
    }
    if !loader.mode.release_validation && !options.no_local && metadata_exists(&local_path)? {
        let local = loader.document(&local_path, true)?;
        loader.local = local
            .manifest()
            .overrides
            .iter()
            .enumerate()
            .map(|(index, rule)| RootOverride {
                rule: rule.clone(),
                directory: loader.configuration_root.clone(),
                document: local.clone(),
                index,
            })
            .collect();
        loader.project.local = true;
    } else if !loader.mode.release_validation && !options.no_local {
        loader.project.absent_metadata.insert(local_path);
    }
    roots.sort();
    roots.dedup();
    if let Some(selector) = selector {
        let requested = base.join(selector);
        let by_path = std::fs::canonicalize(&requested)
            .ok()
            .and_then(|path| Utf8PathBuf::from_path_buf(path).ok());
        let mut members = Vec::with_capacity(roots.len());
        for root in &roots {
            let name = if by_path.is_none() {
                let metadata = loader.document(&root.join(fai_package::MANIFEST_NAME), false)?;
                metadata.manifest().package.as_ref().map(|package| package.name.clone())
            } else {
                None
            };
            members.push((root, name));
        }
        let choice: Result<usize, String> = loader.layout.request(&serde_json::json!({
            "action":"member", "selector":selector, "path":by_path, "roots":members
        }))?;
        let index = choice.map_err(project_message)?;
        let root =
            roots.get(index).ok_or_else(|| project_message("invalid package selection".into()))?;
        roots = vec![root.clone()];
    }
    loader.project.configuration_root = loader.configuration_root.clone();
    loader.vendor_dir = configuration
        .manifest()
        .vendor_dir
        .as_ref()
        .map(|path| loader.configuration_root.join(path.as_str()));
    let one_root = roots.len() == 1;
    if loader.mode.release_validation {
        loader.vendor_dir = None;
    }
    let (targets, strict): (Vec<TargetPlatform>, bool) =
        loader.layout.request(&serde_json::json!({
            "action":"matrix", "host":loader.target, "single":one_root,
            "metadata":loader.mode.metadata_only, "requested":loader.mode.targets,
            "declared":configuration.manifest().lock_targets
        }))?;
    if targets.is_empty() {
        return Err(project_message("empty package target selection".into()));
    }
    loader.project.targets = targets.clone();
    let mut state = if loader.mode.selection_only {
        None
    } else {
        Some(resolution::State::open(&mut loader, options)?)
    };
    for target in targets {
        loader.target = target;
        loader.loaded.clear();
        for root in roots.clone() {
            let document = loader.document(&root.join(fai_package::MANIFEST_NAME), false)?;
            let metadata = document.manifest().package.as_ref().ok_or_else(|| {
                loader.error(
                    &document,
                    "package",
                    fai_package::INVALID_MANIFEST,
                    "workspace member has no package",
                )
            })?;
            if !metadata.supported_platforms.is_empty()
                && !metadata
                    .supported_platforms
                    .iter()
                    .any(|predicate| predicate.matches(&loader.target))
            {
                if strict {
                    return Err(loader.error(
                        &document,
                        "package.supported-platforms",
                        fai_package::INVALID_PLATFORM,
                        format!("{} does not support {}", metadata.name, loader.target),
                    ));
                }
                loader
                    .project
                    .notices
                    .push(format!("{} is not applicable on {}", metadata.name, loader.target));
                continue;
            }
            if !loader.project.roots.iter().any(|(_, path)| path == &root) {
                loader.project.roots.push((metadata.name.to_string(), root.clone()));
            }
            let member = root.strip_prefix(&loader.configuration_root).unwrap_or(&root);
            let member = PackagePath::parse(&portable_path(member))
                .map_err(|error| project_message(error.to_string()))?;
            let key = if let Some(state) = &mut state {
                if loader.mode.inspect {
                    state.inspect_root(&mut loader, &root, &member)?;
                    String::new()
                } else {
                    // The root has no alternative versions for the solver to
                    // choose. Report its authored requirement before consulting
                    // a lock or attempting to restore any dependency.
                    loader.require_compiler(&document, metadata)?;
                    state.resolve_root(&mut loader, &root, &member)?
                }
            } else {
                String::new()
            };
            if loader.mode.metadata_only {
                continue;
            }
            let package = loader.load_package(&root, true)?;
            for path in &package.plan.library {
                loader.project.sources.push(PreparedSource {
                    path: root.join(path.as_str()),
                    package: key.clone(),
                    role: SourceRole::Library,
                    selected: true,
                    read_only: false,
                });
            }
            for path in &package.plan.tests {
                loader.project.sources.push(PreparedSource {
                    path: root.join(path.as_str()),
                    package: key.clone(),
                    role: SourceRole::Test,
                    selected: true,
                    read_only: false,
                });
            }
            for executable in &package.plan.executables {
                let path = root.join(executable.entry.as_str());
                let name = executable.name.to_string();
                loader.project.sources.push(PreparedSource {
                    path: path.clone(),
                    package: key.clone(),
                    role: SourceRole::Executable(name.clone()),
                    selected: true,
                    read_only: false,
                });
                loader.project.entries.push(PreparedEntry { name, path, package: key.clone() });
            }
            if one_root {
                loader.project.default_entry =
                    package.plan.default_run.as_ref().map(|name| (key, name.to_string()));
            }
        }
    }
    std::mem::take(&mut loader.layout).finish()?;
    if let Some(state) = state {
        state.commit(&mut loader)?;
    }
    Ok(Some(loader.project))
}

/// Resolves one workspace member selector before opening its compiler session.
pub fn project_package_root(
    root: &Utf8Path,
    selector: &str,
    no_local: bool,
) -> Result<Utf8PathBuf, DriverError> {
    project_package_root_with_options(
        root,
        selector,
        &ProjectOptions { no_local, ..ProjectOptions::default() },
    )
}

/// Selects a workspace member under an explicit lock/network policy.
pub fn project_package_root_with_options(
    root: &Utf8Path,
    selector: &str,
    options: &ProjectOptions,
) -> Result<Utf8PathBuf, DriverError> {
    let project = prepare_request(
        root,
        &[],
        options,
        Some(selector),
        PrepareMode {
            selection_only: true,
            metadata_only: true,
            write: false,
            targets: vec![host_target()?],
            ..PrepareMode::default()
        },
    )?
    .ok_or_else(|| {
        project_message("--package requires a versioned package or workspace manifest".into())
    })?;
    project
        .roots
        .first()
        .map(|(_, path)| path.clone())
        .ok_or_else(|| project_message("no selected package".into()))
}

/// Resolves a named or default executable to its physical entry file.
pub fn project_entry_path(
    root: &Utf8Path,
    binary: Option<&str>,
    no_local: bool,
) -> Result<Utf8PathBuf, DriverError> {
    project_entry_path_with_options(
        root,
        binary,
        &ProjectOptions { no_local, ..ProjectOptions::default() },
    )
}

/// Selects a declared executable under an explicit lock/network policy.
pub fn project_entry_path_with_options(
    root: &Utf8Path,
    binary: Option<&str>,
    options: &ProjectOptions,
) -> Result<Utf8PathBuf, DriverError> {
    let project = prepare_request(
        root,
        &[],
        options,
        None,
        PrepareMode { selection_only: true, write: false, ..PrepareMode::default() },
    )?
    .ok_or_else(|| {
        project_message("executable selection requires a versioned package manifest".into())
    })?;
    let entries: Vec<_> =
        project.entries.iter().map(|entry| (&entry.package, &entry.name)).collect();
    let mut service = layout::Layout::default();
    let choice: Result<usize, String> = service.request(&serde_json::json!({
        "action":"entry", "name":binary, "default":project.default_entry, "entries":entries
    }))?;
    service.finish()?;
    let index = choice.map_err(project_message)?;
    project
        .entries
        .get(index)
        .map(|entry| entry.path.clone())
        .ok_or_else(|| project_message("invalid executable selection".into()))
}

impl Loader<'_> {
    fn document(
        &mut self,
        path: &Utf8Path,
        local: bool,
    ) -> Result<Arc<ManifestDocument>, DriverError> {
        if let Some(document) = self.documents.get(path) {
            return Ok(document.clone());
        }
        let text = std::fs::read_to_string(path)
            .map_err(|source| DriverError::Io { path: path.to_owned(), source })?;
        if self.mode.expected_inputs.get(path).is_some_and(|expected| {
            fai_package_store::FileEdit::fingerprint(text.as_bytes()) != *expected
        }) {
            return Err(fai_package::ProviderFailure {
                code: fai_package::INPUTS_CHANGED,
                message: format!("manifest {path} changed while its edit was being prepared"),
            }
            .into());
        }
        self.observed
            .insert(path.to_owned(), fai_package_store::FileEdit::fingerprint(text.as_bytes()));
        let text = self.mode.manifest_edits.get(path).cloned().unwrap_or(text);
        let label = path.strip_prefix(&self.base).unwrap_or(path).to_owned();
        let id = self.sources.add(label, text.clone());
        let parsed = if local {
            ManifestDocument::parse_local(id, &text)
        } else {
            ManifestDocument::parse(id, &text)
        };
        let document = Arc::new(parsed.map_err(|diagnostics| self.failure(diagnostics))?);
        self.documents.insert(path.to_owned(), document.clone());
        Ok(document)
    }

    fn failure(&self, diagnostics: Vec<Diagnostic>) -> DriverError {
        DriverError::Project(Box::new(ProjectError {
            human: crate::render_diagnostics(&diagnostics, &self.sources),
            diagnostics: fai_diagnostics::wire::to_wire(&diagnostics, &self.sources),
        }))
    }

    fn error(
        &self,
        document: &ManifestDocument,
        field: &str,
        code: DiagnosticCode,
        message: impl Into<String>,
    ) -> DriverError {
        let span = document
            .location(field)
            .or_else(|| document.location("package"))
            .map_or_else(crate::tooling_span, |location| location.value);
        self.failure(vec![Diagnostic::error(code, message, span)])
    }

    fn members(
        &self,
        root: &Utf8Path,
        document: &ManifestDocument,
    ) -> Result<Vec<Utf8PathBuf>, DriverError> {
        let Some(workspace) = &document.manifest().workspace else {
            return Ok(vec![root.to_owned()]);
        };
        let mut members = BTreeSet::new();
        for (index, pattern) in workspace.members.iter().enumerate() {
            let matches = workspace_matches(root, pattern).map_err(|error| {
                self.error(
                    document,
                    &format!("workspace.members[{index}]"),
                    fai_package::INVALID_SOURCE,
                    error,
                )
            })?;
            let mut found = false;
            for path in matches {
                let path = canonical(&path)?;
                if !path.starts_with(root) || !path.join(fai_package::MANIFEST_NAME).is_file() {
                    return Err(self.error(
                        document,
                        &format!("workspace.members[{index}]"),
                        fai_package::INVALID_SOURCE,
                        "workspace members must be package directories inside the workspace",
                    ));
                }
                members.insert(path);
                found = true;
            }
            if !found {
                return Err(self.error(
                    document,
                    &format!("workspace.members[{index}]"),
                    fai_package::INVALID_SOURCE,
                    "workspace member pattern matches no package directories",
                ));
            }
        }
        Ok(members.into_iter().collect())
    }

    fn require_compiler(
        &self,
        document: &ManifestDocument,
        metadata: &fai_package::Package,
    ) -> Result<(), DriverError> {
        if metadata.compiler_requirement(&self.compiler).matches(&self.compiler) {
            return Ok(());
        }
        Err(self.error(
            document,
            "package.fai-version",
            fai_package::COMPILER_MISMATCH,
            format!(
                "package {} requires Fai {}; selected compiler is {}",
                metadata.name, metadata.fai_version, self.compiler
            ),
        ))
    }

    fn load_package(
        &mut self,
        directory: &Utf8Path,
        targets: bool,
    ) -> Result<Arc<LoadedPackage>, DriverError> {
        if let Some(package) = self.loaded.get(&(directory.to_owned(), targets)) {
            return Ok(package.clone());
        }
        let document = self.document(&directory.join(fai_package::MANIFEST_NAME), false)?;
        let Some(metadata) = &document.manifest().package else {
            return Err(self.error(
                &document,
                "package",
                fai_package::INVALID_MANIFEST,
                "a dependency must declare a versioned [package]",
            ));
        };
        self.require_compiler(&document, metadata)?;
        let active = document.manifest().configuration(&self.target).map_err(|error| {
            self.error(
                &document,
                "package.supported-platforms",
                fai_package::INVALID_PLATFORM,
                error.to_string(),
            )
        })?;
        let mut files = Vec::new();
        self.layout.configure(&document, &self.target, targets)?;
        collect_inventory(
            directory,
            directory,
            &mut self.layout,
            &mut BTreeSet::new(),
            &mut files,
        )?;
        for overlay in self.overlays {
            if let Ok(relative) = overlay.strip_prefix(directory)
                && let Ok(path) = PackagePath::parse(&portable_path(relative))
            {
                files.push(path);
            }
        }
        let plan = self
            .layout
            .select(&document, &files)
            .map_err(|diagnostics| self.failure(diagnostics))?;
        let package = Arc::new(LoadedPackage { directory: directory.to_owned(), active, plan });
        self.loaded.insert((directory.to_owned(), targets), package.clone());
        Ok(package)
    }

    fn override_for(&self, identity: &GitPackage, member: &PackagePath) -> Option<&RootOverride> {
        let matches = |entry: &&RootOverride| {
            &entry.rule.replace == identity
                && entry.rule.members.as_ref().is_none_or(|members| members.contains(member))
        };
        self.local.iter().find(matches).or_else(|| self.shared.iter().find(matches))
    }
}

/// Match only relative member names; native roots can contain glob metacharacters
/// and Windows verbatim prefixes that must never be parsed as pattern syntax.
fn workspace_matches(root: &Utf8Path, pattern: &str) -> Result<Vec<Utf8PathBuf>, String> {
    let matcher = glob::Pattern::new(pattern).map_err(|error| error.to_string())?;
    if !pattern.contains(['*', '?', '[']) {
        let path = root.join(pattern);
        return Ok(if path.exists() { vec![path] } else { Vec::new() });
    }
    let mut start = root.to_owned();
    for part in pattern.split('/').take_while(|part| !part.contains(['*', '?', '['])) {
        start.push(part);
    }
    if !start.is_dir() {
        return Ok(Vec::new());
    }
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: true,
    };
    let mut pending = vec![start];
    let mut visited = BTreeSet::new();
    let mut result = Vec::new();
    while let Some(directory) = pending.pop() {
        let relative = directory.strip_prefix(root).map_err(|error| error.to_string())?;
        let relative =
            relative.components().map(|part| part.as_str()).collect::<Vec<_>>().join("/");
        if matcher.matches_with(&relative, options) {
            result.push(directory.clone());
        }
        let real = directory.canonicalize_utf8().map_err(|error| error.to_string())?;
        if !real.starts_with(root) || !visited.insert(real) {
            continue;
        }
        for entry in std::fs::read_dir(&directory).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = Utf8PathBuf::from_path_buf(entry.path())
                .map_err(|_| "workspace member path is not UTF-8".to_owned())?;
            let name = path.file_name().unwrap_or_default();
            if !name.starts_with('.') && !matches!(name, "target" | "node_modules") && path.is_dir()
            {
                pending.push(path);
            }
        }
    }
    result.sort();
    Ok(result)
}

fn canonical(path: &Utf8Path) -> Result<Utf8PathBuf, DriverError> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|source| DriverError::Io { path: path.to_owned(), source })?;
    Utf8PathBuf::from_path_buf(canonical)
        .map_err(|path| DriverError::NonUtf8Path(path.to_string_lossy().into_owned()))
}

pub(crate) fn metadata_exists(path: &Utf8Path) -> Result<bool, DriverError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(DriverError::Io { path: path.to_owned(), source }),
    }
}

fn host_target() -> Result<TargetPlatform, DriverError> {
    TargetPlatform::parse(&target_lexicon::HOST.to_string())
        .map_err(|failure| project_message(failure.to_string()))
}

/// Reads the active root's exact compiler pin without resolving dependencies.
pub fn required_project_compiler(root: &Utf8Path) -> Result<Option<PackageVersion>, DriverError> {
    if !root.join(fai_package::MANIFEST_NAME).is_file() {
        return Ok(None);
    }
    fai_toolchain::discover_pin(root)
        .map(|pin| pin.and_then(|pin| pin.version))
        .map_err(|error| project_message(error.to_string()))
}

fn collect_inventory(
    root: &Utf8Path,
    directory: &Utf8Path,
    layout: &mut layout::Layout,
    ancestors: &mut BTreeSet<Utf8PathBuf>,
    out: &mut Vec<PackagePath>,
) -> Result<(), DriverError> {
    let real = canonical(directory)?;
    if !real.starts_with(root) || !ancestors.insert(real.clone()) {
        return Err(project_message(format!(
            "source directory {directory} escapes the package or forms a symlink cycle"
        )));
    }
    let entries = std::fs::read_dir(directory)
        .map_err(|source| DriverError::Io { path: directory.to_owned(), source })?;
    let mut paths = Vec::new();
    let mut native_paths = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|source| DriverError::Io { path: directory.to_owned(), source })?;
        let path = Utf8PathBuf::from_path_buf(entry.path())
            .map_err(|path| DriverError::NonUtf8Path(path.to_string_lossy().into_owned()))?;
        let name = path.file_name().unwrap_or_default();
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }
        let relative =
            path.strip_prefix(root).map_err(|error| project_message(error.to_string()))?;
        let relative = PackagePath::parse(&portable_path(relative))
            .map_err(|error| project_message(error.to_string()))?;
        paths.push(relative);
        native_paths.push(path);
    }
    let selected = layout.relevant(&paths)?;
    for ((relative, path), include) in paths.into_iter().zip(native_paths).zip(selected) {
        if !include {
            continue;
        }
        if path.is_dir() {
            let nested = path.join(fai_package::MANIFEST_NAME);
            if nested.is_file() {
                let relative = nested
                    .strip_prefix(root)
                    .map_err(|error| project_message(error.to_string()))?;
                out.push(
                    PackagePath::parse(&portable_path(relative))
                        .map_err(|error| project_message(error.to_string()))?,
                );
            } else {
                collect_inventory(root, &path, layout, ancestors, out)?;
            }
        } else if path.extension() == Some("fai") {
            if !canonical(&path)?.starts_with(root) {
                return Err(project_message(format!("source {path} escapes its package")));
            }
            out.push(relative);
        }
    }
    ancestors.remove(&real);
    Ok(())
}

fn portable_path(path: &Utf8Path) -> String {
    let parts: Vec<_> = path.components().map(|part| part.as_str()).collect();
    if parts.is_empty() { ".".to_owned() } else { parts.join("/") }
}

fn native_requirements(
    root: &Utf8Path,
    native: &fai_package::NativeRequirements,
    target: &TargetPlatform,
) -> Result<NativeDeps, String> {
    if !native.frameworks.is_empty() && target.os() != "macos" {
        return Err("Apple frameworks require an Apple target".into());
    }
    Ok(NativeDeps {
        lib_dirs: native
            .library_dirs
            .iter()
            .map(|path| root.join(path).into_std_path_buf())
            .collect(),
        libs: native.libraries.clone(),
        objects: native.objects.iter().map(|path| root.join(path).into_std_path_buf()).collect(),
        frameworks: native.frameworks.clone(),
    })
}

pub(crate) fn message_error(message: String) -> DriverError {
    project_message(message)
}

fn project_message(message: String) -> DriverError {
    let diagnostic =
        Diagnostic::error(fai_package::INVALID_SOURCE, &message, crate::tooling_span());
    DriverError::Project(Box::new(ProjectError {
        human: message,
        diagnostics: fai_diagnostics::wire::to_wire(&[diagnostic], &SourceMap::new()),
    }))
}
