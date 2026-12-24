//! Package inventory protocol. Only native, previously enumerated paths
//! can become compiler inputs, including when a file is supplied by an editor.

use std::collections::BTreeSet;

use fai_diagnostics::Diagnostic;
use fai_package::{
    INVALID_PLATFORM, INVALID_TARGET, ManifestDocument, PackagePath, SourcePlan, TargetPlatform,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::project_message;
use crate::{DriverError, candidate::Tool};

#[derive(Default)]
pub(super) struct Layout(Option<Tool>);

#[derive(Deserialize)]
struct Problem {
    field: String,
    message: String,
}

impl Layout {
    pub(super) fn request<T: serde::de::DeserializeOwned>(
        &mut self,
        message: &Value,
    ) -> Result<T, DriverError> {
        let failure = |error: std::io::Error| project_message(format!("package sources: {error}"));
        if self.0.is_none() {
            self.0 = Some(Tool::start("layout").map_err(failure)?);
        }
        self.0.as_mut().expect("started layout service").exchange(message).map_err(failure)
    }

    pub(super) fn configure(
        &mut self,
        document: &ManifestDocument,
        target: &TargetPlatform,
        targets: bool,
    ) -> Result<(), DriverError> {
        let manifest = document.manifest();
        let package = manifest
            .package
            .as_ref()
            .ok_or_else(|| project_message("expected a package".into()))?;
        let mut roots = Vec::new();
        for section in &manifest.platforms {
            let active = section.when.matches(target);
            for (tests, dirs) in [(false, &section.source_dirs), (true, &section.test_source_dirs)]
            {
                roots.extend(
                    dirs.iter().map(|path| json!({"path":path,"tests":tests,"active":active})),
                );
            }
        }
        self.request(&json!({
            "action":"configure","name":package.name, "auto":package.auto_main,
            "source":package.source_dir,"tests":package.test_dir,"defaultRun":package.default_run,
            "binaries":manifest.binaries,"platform":roots,"vendor":manifest.vendor_dir,"targets":targets
        }))
    }

    pub(super) fn relevant(&mut self, paths: &[PackagePath]) -> Result<Vec<bool>, DriverError> {
        let mask: Vec<bool> = self.request(&json!({"action":"scan","files":paths}))?;
        if mask.len() != paths.len() {
            return Err(project_message("incomplete package directory selection".into()));
        }
        Ok(mask)
    }

    pub(super) fn select(
        &mut self,
        document: &ManifestDocument,
        files: &[PackagePath],
    ) -> Result<SourcePlan, Vec<Diagnostic>> {
        let failure = |reason: String| vec![document.diagnostic(INVALID_TARGET, reason, "package")];
        let reply: Result<SourcePlan, Vec<Problem>> = self
            .request(&json!({"action":"select","files":files}))
            .map_err(|error| failure(error.to_string()))?;
        let plan = reply.map_err(|issues| {
            issues
                .into_iter()
                .map(|issue| document.diagnostic(INVALID_TARGET, issue.message, &issue.field))
                .collect::<Vec<_>>()
        })?;
        let mut inventory: BTreeSet<_> = files.iter().collect();
        for path in plan
            .library
            .iter()
            .chain(&plan.tests)
            .chain(plan.executables.iter().map(|exe| &exe.entry))
        {
            if !inventory.remove(path) || !path.as_str().ends_with(".fai") {
                return Err(failure("unexpected package source in layout response".into()));
            }
        }
        Ok(plan)
    }

    pub(super) fn finish(self) -> Result<(), DriverError> {
        if let Some(tool) = self.0 {
            tool.finish().map_err(|error| project_message(error.to_string()))?;
        }
        Ok(())
    }
}

/// Classify an already enumerated inventory using the installed package manager.
/// Include nested `fai.toml` paths to identify other packages. Passing `false`
/// for `targets` requests the shared library of a consumed dependency.
pub fn source_layout(
    document: &ManifestDocument,
    target: &TargetPlatform,
    files: &[PackagePath],
    targets: bool,
) -> Result<SourcePlan, Vec<Diagnostic>> {
    if document.manifest().package.is_none() {
        return Err(vec![document.diagnostic(
            INVALID_TARGET,
            "source planning requires a package manifest",
            "package",
        )]);
    }
    document.manifest().configuration(target).map_err(|error| {
        vec![document.diagnostic(
            INVALID_PLATFORM,
            error.to_string(),
            "package.supported-platforms",
        )]
    })?;
    let failure = |error: DriverError| {
        vec![document.diagnostic(INVALID_TARGET, error.to_string(), "package")]
    };
    let mut service = Layout::default();
    service.configure(document, target, targets).map_err(failure)?;
    let result = service.select(document, files);
    service.finish().map_err(failure)?;
    result
}
