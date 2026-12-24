//! Package metadata, source and transactional storage services for Fai commands.

use camino::{Utf8Path, Utf8PathBuf};
use fai_package::{
    Dependency, DependencyAlias, GitSelector, LockContext, LockFile, LockLocator, LockSource,
    ManifestDocument, PackageName, PackageVersion, TargetPlatform, VersionRequirement,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::project::{
    PrepareMode, PreparePolicy, PreparedProject, ProjectError, ProjectOptions, prepare_request,
};
use crate::{DriverError, candidate::Tool};

/// Explicit package operation; source edits are prepared before publication.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub enum PackageCommand {
    /// Conservatively repair selected graph records.
    Resolve,
    /// Repair and materialize exact selected sources.
    Fetch,
    /// Eagerly update all packages, or the named aliases/logical keys.
    Update(Vec<String>),
    /// Inspect recorded graphs without restoring or changing selections.
    Deps { why: Option<String> },
    /// Snapshot selected locked Git sources under a project-owned directory.
    Vendor { directory: Option<fai_package::PackagePath> },
    /// Add a dependency, deriving a caret requirement when requested.
    Add {
        dependency: Dependency,
        alias: Option<DependencyAlias>,
        development: bool,
        default_version: bool,
    },
    /// Remove only the selected normal/development declaration.
    Remove { alias: DependencyAlias, development: bool },
}

/// Exact source selection before or after a package operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageSelection {
    /// Declared package version.
    pub version: PackageVersion,
    /// Actual selected directory or Git commit.
    pub source: LockSource,
}

/// One graph-local source selection change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageChange {
    /// Addition, removal, version change, branch movement, or replacement.
    pub kind: String,
    /// Original logical package identity.
    pub package: LockLocator,
    /// Previous selection, absent for additions.
    pub before: Option<PackageSelection>,
    /// New selection, absent for removals.
    pub after: Option<PackageSelection>,
    /// Selection policy responsible for the change.
    pub reason: String,
    /// Affected root/platform records.
    pub graphs: Vec<String>,
}

/// Versioned package-command result. Human notices are rendered separately.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageOutput {
    /// Stable output envelope version.
    pub schema_version: u32,
    /// Invoked metadata command.
    pub command: String,
    /// Whether preparation completed successfully.
    pub ok: bool,
    /// Selected root configuration layer.
    pub context: LockContext,
    /// Active lock filename.
    pub lockfile: String,
    /// Selected root paths relative to the active project.
    pub roots: Vec<String>,
    /// Selected metadata target triples.
    pub targets: Vec<String>,
    /// Changed logical source selections.
    pub changes: Vec<PackageChange>,
    /// Affected graph records still requiring preparation.
    pub stale_graphs: Vec<String>,
    /// Located machine-readable diagnostics.
    pub diagnostics: Vec<fai_diagnostics::wire::DiagnosticWire>,
    /// Read-only selected graph details for dependency inspection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graph: Option<LockFile>,
    /// Recorded incoming edges explaining a dependency selector.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<serde_json::Value>,
    /// Advisory preparation details, printed separately from machine output.
    pub notices: Vec<String>,
}

#[derive(Deserialize)]
struct Added {
    alias: String,
    requirement: Option<VersionRequirement>,
}

#[derive(Deserialize)]
enum Mode {
    Commit,
    Inspect,
    Snapshot,
}

#[derive(Deserialize)]
struct Preparation {
    mode: Mode,
    targets: Vec<TargetPlatform>,
    policy: PreparePolicy,
    edit: Option<Added>,
}

#[derive(Deserialize)]
enum Action {
    Select,
    Preview { alias: DependencyAlias, targets: Vec<TargetPlatform> },
    ReadName(String),
    Prepare(Preparation),
    Done(Report),
    Failure(String),
}

fn service_error(error: std::io::Error) -> DriverError {
    failure(format!("cannot run the package manager: {error}"))
}

fn exchange(tool: &mut Tool, data: impl Serialize) -> Result<Action, DriverError> {
    match tool.exchange(&data).map_err(service_error)? {
        Action::Failure(reason) => Err(failure(reason)),
        action => Ok(action),
    }
}

struct Edit {
    root: Utf8PathBuf,
    path: Utf8PathBuf,
    original: ManifestDocument,
    mode: PrepareMode,
}

impl Edit {
    fn select(root: &Utf8Path, options: &ProjectOptions) -> Result<Self, DriverError> {
        let selected = required_project(prepare_request(
            root,
            &[],
            options,
            None,
            PrepareMode {
                selection_only: true,
                metadata_only: true,
                targets: vec![host()?],
                write: false,
                ..Default::default()
            },
        )?)?;
        let [(_, root)] = selected.roots.as_slice() else {
            return Err(failure("add/remove requires one selected package; use --package"));
        };
        let path = root.join("fai.toml");
        let original = read_manifest(&path)?;
        let mut mode = PrepareMode { metadata_only: true, write: false, ..Default::default() };
        mode.expected_inputs.insert(
            path.clone(),
            fai_package_store::FileEdit::fingerprint(original.text().as_bytes()),
        );
        Ok(Self { root: root.clone(), path, original, mode })
    }

    fn replace(
        &mut self,
        changed: Result<ManifestDocument, Vec<fai_diagnostics::Diagnostic>>,
    ) -> Result<(), DriverError> {
        let changed = changed.map_err(|diagnostics| {
            manifest_failure(&self.path, self.original.text(), diagnostics)
        })?;
        self.mode.manifest_edits.insert(self.path.clone(), changed.text().into());
        Ok(())
    }

    fn preview(
        &mut self,
        tool: &mut Tool,
        root: &Utf8Path,
        options: &ProjectOptions,
        alias: DependencyAlias,
        targets: Vec<TargetPlatform>,
        command: &PackageCommand,
    ) -> Result<Action, DriverError> {
        let PackageCommand::Add { dependency, development, .. } = command else {
            return Err(failure("unexpected dependency preview"));
        };
        self.mode.targets = targets;
        self.replace(self.original.with_dependency(&alias, dependency, *development))?;
        let preview =
            required_project(prepare_request(root, &[], options, None, self.mode.clone())?)?;
        let lock =
            preview.lock.as_ref().ok_or_else(|| failure("dependency preview produced no graph"))?;
        let packages = lock
            .packages
            .iter()
            .map(|item| json!({"id":item.id,"version":item.version}))
            .collect::<Vec<_>>();
        let mut reply = exchange(
            tool,
            json!({
                "root":relative(&preview.configuration_root,&self.root),
                "packages":packages, "graphs":lock.graphs
            }),
        )?;
        if let Action::ReadName(id) = reply {
            let package = lock
                .package(&id)
                .ok_or_else(|| failure("dependency preview has no selected source"))?;
            let metadata = selected_manifest(&preview.configuration_root, package, options)?;
            let package = metadata
                .manifest()
                .package
                .as_ref()
                .ok_or_else(|| failure("added source is not a package"))?;
            reply = exchange(tool, &package.name)?;
        }
        self.mode.preview = preview.into_preview();
        Ok(reply)
    }

    fn apply(
        mut self,
        command: &PackageCommand,
        edit: Option<Added>,
    ) -> Result<PrepareMode, DriverError> {
        match (command, edit) {
            (PackageCommand::Remove { alias, development }, None) => {
                self.replace(self.original.without_dependency(alias, *development))?;
            }
            (PackageCommand::Add { dependency, development, .. }, Some(added))
                if self.mode.preview.is_some() =>
            {
                let alias = DependencyAlias::parse(&added.alias).map_err(|_| {
                    failure("package name is not an available import alias; supply --as")
                })?;
                let mut dependency = dependency.clone();
                if let Some(requirement) = added.requirement
                    && let Dependency::Git { selector, .. } = &mut dependency
                {
                    *selector = GitSelector::Version(requirement);
                }
                self.replace(self.original.with_dependency(&alias, &dependency, *development))?;
            }
            _ => return Err(failure("unexpected manifest edit")),
        }
        Ok(self.mode)
    }
}

/// Executes package preparation or a manifest edit without compiling source bodies.
pub fn run_package_command(
    root: &Utf8Path,
    command: &PackageCommand,
    options: &ProjectOptions,
    targets: &[TargetPlatform],
) -> Result<PackageOutput, DriverError> {
    let mut tool = Tool::start("package").map_err(service_error)?;
    let mut action =
        exchange(&mut tool, json!({"command":command,"targets":targets,"host":host()?}))?;
    let mut selected = None;
    if matches!(action, Action::Select) {
        let mut edit = Edit::select(root, options)?;
        let manifest = edit.original.manifest();
        let aliases = manifest
            .dependencies
            .keys()
            .chain(manifest.dev_dependencies.keys())
            .collect::<Vec<_>>();
        action = exchange(&mut tool, aliases)?;
        if let Action::Preview { alias, targets } = action {
            action = edit.preview(&mut tool, root, options, alias, targets, command)?;
        }
        selected = Some(edit);
    }
    let Action::Prepare(request) = action else {
        return Err(failure("missing package preparation"));
    };
    let edited = selected.as_ref().map(|edit| edit.root.clone());
    let mut mode = match selected {
        Some(edit) => edit.apply(command, request.edit)?,
        None => PrepareMode { metadata_only: true, ..Default::default() },
    };
    mode.targets = request.targets;
    mode.policy = request.policy;
    mode.write = matches!(request.mode, Mode::Commit);
    mode.inspect = matches!(request.mode, Mode::Inspect);
    let snapshot = matches!(request.mode, Mode::Snapshot);
    // A read-only command must never modify a lock or materialize an edited
    // manifest, even if the private request stream is interrupted.
    if snapshot != matches!(command, PackageCommand::Vendor { .. })
        || mode.inspect != matches!(command, PackageCommand::Deps { .. })
        || edited.is_some()
            != matches!(command, PackageCommand::Add { .. } | PackageCommand::Remove { .. })
    {
        return Err(failure("inconsistent package preparation"));
    }
    let restore = ProjectOptions { no_vendor: snapshot || options.no_vendor, ..options.clone() };
    let project = required_project(prepare_request(root, &[], &restore, None, mode)?)?;
    let manifest = if snapshot {
        Some(read_manifest(&project.configuration_root.join("fai.toml"))?)
    } else {
        None
    };
    let (output, directory) = output(tool, &project, edited.as_deref(), manifest.as_ref())?;
    match (manifest, directory) {
        (Some(document), Some(directory)) => {
            vendor_project(&project, document, directory, output, options)
        }
        (None, None) => Ok(output),
        _ => Err(failure("inconsistent vendor destination")),
    }
}

fn required_project(project: Option<PreparedProject>) -> Result<PreparedProject, DriverError> {
    project.ok_or_else(|| failure("package commands require a versioned fai.toml manifest"))
}

fn vendor_project(
    project: &PreparedProject,
    document: ManifestDocument,
    directory: fai_package::PackagePath,
    mut result: PackageOutput,
    options: &ProjectOptions,
) -> Result<PackageOutput, DriverError> {
    let lock =
        project.lock.as_ref().ok_or_else(|| failure("vendor preparation has no selected graph"))?;
    let selected =
        result.graph.take().ok_or_else(|| failure("vendor preparation has no selected graph"))?;
    selected.validate()?;
    for package in &selected.packages {
        if let LockSource::Path { path } = &package.source {
            let actual =
                project.configuration_root.join(path).canonicalize_utf8().map_err(|source| {
                    DriverError::Io { path: project.configuration_root.join(path), source }
                })?;
            if !actual.starts_with(&project.configuration_root) {
                return Err(fai_package::ProviderFailure { code: fai_package::VENDOR_UNAVAILABLE, message: "vendor snapshots cannot include mutable paths outside the active project; use a shared in-project source or immutable Git dependency".into() }.into());
            }
        }
    }
    let manifest_path = project.configuration_root.join("fai.toml");
    if project.observed.iter().any(|(path, expected)| {
        path == &manifest_path
            && fai_package_store::FileEdit::fingerprint(document.text().as_bytes()) != *expected
    }) {
        return Err(fai_package::ProviderFailure {
            code: fai_package::INPUTS_CHANGED,
            message: "root manifest changed during vendor preparation".into(),
        }
        .into());
    }
    if directory.is_root() {
        return Err(failure("vendor directory must be a project subdirectory"));
    }
    let destination = project.configuration_root.join(directory.as_str());
    let mut existing = destination.as_path();
    while !existing.exists() {
        existing = existing.parent().ok_or_else(|| failure("invalid vendor destination"))?;
    }
    if !existing
        .canonicalize_utf8()
        .map_err(|source| DriverError::Io { path: existing.to_owned(), source })?
        .starts_with(&project.configuration_root)
    {
        return Err(failure("vendor directory escapes the active project through a symlink"));
    }
    let _guard =
        fai_package_store::lock_file(&project.configuration_root.join(".fai/vendor.lock"))?;
    let old_index = match std::fs::read_to_string(destination.join("fai-vendor.toml")) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(source) => {
            return Err(DriverError::Io { path: destination.join("fai-vendor.toml"), source });
        }
    };
    let cache =
        crate::storage::cache_dir().unwrap_or_else(|| std::env::temp_dir().join("fai-cache"));
    let cache =
        Utf8PathBuf::from_path_buf(cache).map_err(|_| failure("cache path is not UTF-8"))?;
    let index = fai_package_store::VendorIndex::prepare(
        &destination,
        &selected,
        &fai_package_store::GitStore::new(cache.join("packages"), options.offline),
    )?;
    let changed = document
        .with_vendor_directory(&directory)
        .map_err(|diagnostics| manifest_failure(&manifest_path, document.text(), diagnostics))?;
    let mut edits = vec![fai_package_store::FileEdit::new(
        format!("{directory}/fai-vendor.toml"),
        old_index.as_deref(),
        index.to_toml()?,
    )];
    if changed.text() != document.text() {
        edits.push(fai_package_store::FileEdit::new(
            "fai.toml".into(),
            Some(document.text()),
            changed.text().into(),
        ));
    }
    if project.previous_lock.as_ref() != Some(lock) {
        edits.push(fai_package_store::FileEdit::new(
            result.lockfile.clone(),
            project.original_lock.as_deref(),
            lock.to_toml()?,
        ));
    }
    let observed = project.preconditions().collect();
    fai_package_store::MetadataTransaction::new(edits, observed)
        .commit(&project.configuration_root)?;
    Ok(result)
}

#[derive(Deserialize)]
struct Report {
    command: String,
    notice: Option<String>,
    directory: Option<fai_package::PackagePath>,
    changes: Vec<PackageChange>,
    stale: Vec<String>,
    graph: Option<LockFile>,
    why: Option<serde_json::Value>,
}

fn output(
    mut tool: Tool,
    project: &PreparedProject,
    edited: Option<&Utf8Path>,
    manifest: Option<&ManifestDocument>,
) -> Result<(PackageOutput, Option<fai_package::PackagePath>), DriverError> {
    let lock = project
        .lock
        .as_ref()
        .ok_or_else(|| failure("package preparation produced no lock model"))?;
    let roots = project
        .roots
        .iter()
        .map(|(_, path)| relative(&project.configuration_root, path))
        .collect::<Vec<_>>();
    let edited = edited.map(|path| relative(&project.configuration_root, path));
    let shared = if edited.is_some() && project.local {
        std::fs::read_to_string(project.configuration_root.join("fai.lock"))
            .ok()
            .and_then(|text| LockFile::parse(&text).ok())
    } else {
        None
    };
    let reply = exchange(
        &mut tool,
        json!({
            "roots":roots, "targets":project.targets,
            "lock":lock, "previous":project.previous_lock,"stale":project.stale_graphs,
            "edited":edited, "shared":shared,"vendor":manifest.and_then(|doc|doc.manifest().vendor_dir.as_ref()),
        }),
    )?;
    tool.finish().map_err(service_error)?;
    let Action::Done(report) = reply else { return Err(failure("incomplete package report")) };
    let mut notices = project.notices.clone();
    notices.extend(report.notice);
    Ok((
        PackageOutput {
            schema_version: 1,
            command: report.command,
            ok: true,
            context: lock.context,
            lockfile: if project.local { "fai.local.lock" } else { "fai.lock" }.into(),
            roots,
            targets: project.targets.iter().map(ToString::to_string).collect(),
            changes: report.changes,
            stale_graphs: report.stale,
            diagnostics: Vec::new(),
            graph: report.graph,
            why: report.why,
            notices,
        },
        report.directory,
    ))
}

fn selected_manifest(
    root: &Utf8Path,
    package: &fai_package::LockedPackage,
    options: &ProjectOptions,
) -> Result<ManifestDocument, DriverError> {
    let directory = match &package.source {
        LockSource::Path { path } => root.join(path),
        LockSource::Git { git, subdir, rev } => {
            let cache = crate::storage::cache_dir()
                .unwrap_or_else(|| std::env::temp_dir().join("fai-cache"));
            let cache = Utf8PathBuf::from_path_buf(cache)
                .map_err(|_| failure("cache path is not UTF-8"))?;
            fai_package_store::GitStore::new(cache.join("packages"), options.offline)
                .materialize(
                    &fai_package::GitPackage { repository: git.clone(), subdir: subdir.clone() },
                    rev,
                    package.checksum.as_ref(),
                )?
                .directory
        }
    };
    read_manifest(&directory.join("fai.toml"))
}

fn read_manifest(path: &Utf8Path) -> Result<ManifestDocument, DriverError> {
    let text = std::fs::read_to_string(path)
        .map_err(|source| DriverError::Io { path: path.to_owned(), source })?;
    ManifestDocument::parse(fai_span::SourceId::new(0), &text)
        .map_err(|diagnostics| manifest_failure(path, &text, diagnostics))
}

fn manifest_failure(
    path: &Utf8Path,
    text: &str,
    diagnostics: Vec<fai_diagnostics::Diagnostic>,
) -> DriverError {
    let mut sources = fai_span::SourceMap::new();
    sources.add(path.to_owned(), text.into());
    DriverError::Project(Box::new(ProjectError {
        human: crate::render_diagnostics(&diagnostics, &sources),
        diagnostics: fai_diagnostics::wire::to_wire(&diagnostics, &sources),
    }))
}

fn relative(root: &Utf8Path, path: &Utf8Path) -> String {
    let path = path.strip_prefix(root).unwrap_or(path);
    if path.as_str().is_empty() {
        ".".into()
    } else {
        path.components().map(|part| part.as_str()).collect::<Vec<_>>().join("/")
    }
}

fn host() -> Result<TargetPlatform, DriverError> {
    TargetPlatform::parse(&target_lexicon::HOST.to_string())
        .map_err(|error| failure(error.to_string()))
}
fn failure(message: impl Into<String>) -> DriverError {
    fai_package::ProviderFailure { code: fai_package::INVALID_MANIFEST, message: message.into() }
        .into()
}

#[derive(Deserialize)]
struct InitialFiles {
    manifest: String,
    entry: fai_package::PackagePath,
    source: String,
    ignore: String,
}

/// Creates a package from explicit name intent without fetching dependencies.
pub fn init_package(path: &Utf8Path, name: Option<&str>, library: bool) -> Result<(), DriverError> {
    let name = PackageName::parse(name.unwrap_or_else(|| path.file_name().unwrap_or("app")))
        .map_err(|error| failure(error.to_string()))?;
    let ignore = path.join(".gitignore");
    let original = match std::fs::read_to_string(&ignore) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => return Err(DriverError::Io { path: ignore, source }),
    };
    let initial: InitialFiles = Tool::once(
        "init",
        &json!({
            "compiler":env!("CARGO_PKG_VERSION"), "name":name,
            "library":library, "ignore":original,
        }),
    )
    .map_err(service_error)?;
    let files = [
        (path.join("fai.toml"), initial.manifest.as_str()),
        (path.join(initial.entry.as_str()), initial.source.as_str()),
    ];
    if files.iter().any(|(path, _)| path.exists()) {
        return Err(failure(
            "package initialization would overwrite an existing manifest or source",
        ));
    }
    let mut created: Vec<Utf8PathBuf> = Vec::new();
    for (path, contents) in files {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|source| DriverError::Io { path: parent.to_owned(), source })?;
        }
        let result = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, contents.as_bytes()));
        if let Err(source) = result {
            for path in created {
                let _ = std::fs::remove_file(path);
            }
            return Err(DriverError::Io { path, source });
        }
        created.push(path);
    }
    fai_package_store::atomic_write(&ignore, initial.ignore.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Split the operation at the vendor lock to reproduce a configuration
    // change during source preparation without relying on thread timing.
    fn vendor_after_personal_file_appears(no_local: bool) -> Result<PackageOutput, DriverError> {
        crate::candidate::activate_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap().canonicalize_utf8().unwrap();
        let manifest = root.join("fai.toml");
        let original = "manifest-version = 1\n[package]\nname = 'sample'\nversion = '0.1.0'\n";
        std::fs::write(&manifest, original).unwrap();
        let options =
            ProjectOptions { no_local, offline: true, no_vendor: true, ..Default::default() };
        run_package_command(&root, &PackageCommand::Resolve, &options, &[]).unwrap();
        let output =
            run_package_command(&root, &PackageCommand::Deps { why: None }, &options, &[]).unwrap();
        let mode = PrepareMode { metadata_only: true, write: false, ..Default::default() };
        let project = prepare_request(&root, &[], &options, None, mode).unwrap().unwrap();
        let document = read_manifest(&manifest).unwrap();
        let previous = std::fs::read(root.join("fai.lock")).unwrap();
        std::fs::write(root.join("fai.local.toml"), "manifest-version = 1\n").unwrap();
        let directory = fai_package::PackagePath::parse("vendor").unwrap();
        let outcome = vendor_project(&project, document, directory, output, &options);
        assert_eq!(root.join("vendor/fai-vendor.toml").exists(), no_local);
        assert_eq!(std::fs::read(root.join("fai.lock")).unwrap(), previous);
        if !no_local {
            assert_eq!(std::fs::read_to_string(manifest).unwrap(), original);
        }
        outcome
    }

    #[test]
    fn vendor_rejects_a_new_personal_configuration_before_publishing() {
        let Err(DriverError::Project(error)) = vendor_after_personal_file_appears(false) else {
            panic!("expected an input change");
        };
        assert_eq!(error.diagnostics[0].code, "FAI0825");
        assert!(error.diagnostics[0].message.contains("fai.local.toml"));
    }

    #[test]
    fn shared_only_vendor_ignores_a_new_personal_configuration() {
        let result = vendor_after_personal_file_appears(true).unwrap();
        assert_eq!(result.context, LockContext::Shared);
    }
}
