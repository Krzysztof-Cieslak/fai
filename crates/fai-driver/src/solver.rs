//! Native source provider for the Fai dependency solver. Snapshot handles
//! keep paths, manifest spans and integrity metadata on the provider side.

use std::collections::BTreeMap;

use fai_package::{
    CandidateSet, DependencyAlias, GitBranch, GitRevision, LockFile, LockedGraph, PackageCandidate,
    PackageKey, PackagePin, PackageRequirement, PackageSource, PackageVersion, ProviderFailure,
    ResolutionConflict, ResolutionError, ResolutionPolicy, ResolutionRequest, ResolvedEdge,
    ResolvedGraph, ResolverProvider, TargetPlatform,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::candidate::Tool;
use crate::project::PreparePolicy;

type Branches = BTreeMap<GitBranch, GitRevision>;

#[derive(Deserialize)]
enum Reply {
    Fetch {
        key: PackageKey,
        actual: PackageKey,
        pin: bool,
        refresh: bool,
        selectors: Vec<usize>,
    },
    Solved {
        packages: Vec<(PackageKey, usize)>,
        edges: Vec<ResolvedEdge>,
        branches: Vec<(PackageKey, Branches)>,
    },
    Conflict {
        reason: Reason,
        requirements: Vec<usize>,
    },
}

#[derive(Deserialize)]
enum Reason {
    Duplicate(String),
    RootAliases,
    UnsupportedRoot,
    Incompatible(PackageKey, usize),
    NoCandidate(PackageKey),
    Cycle,
    Depth,
    Unsatisfiable,
}

fn unavailable(reason: impl ToString) -> ProviderFailure {
    ProviderFailure { code: fai_package::SOURCE_UNAVAILABLE, message: reason.to_string() }
}

fn identity(source: &PackageSource) -> PackageKey {
    match source {
        PackageSource::Path(path) => PackageKey::Path(path.clone()),
        PackageSource::Git { package, .. } => PackageKey::Git(package.clone()),
    }
}

fn source(source: &PackageSource, version: &PackageVersion) -> Value {
    let revision = match source {
        PackageSource::Path(_) => None,
        PackageSource::Git { revision, .. } => Some(revision),
    };
    json!({"key": identity(source), "revision": revision, "version": version})
}

#[derive(Default)]
struct Sources {
    candidates: Vec<PackageCandidate>,
    by_source: BTreeMap<PackageSource, Vec<usize>>,
    fields: Vec<PackageRequirement>,
    encoded: Vec<Value>,
}

impl Sources {
    fn requirement(&mut self, alias: &str, row: &PackageRequirement) -> Value {
        let origin = self.fields.len();
        self.fields.push(row.clone());
        json!({"alias": alias, "key": row.package, "selector": row.selector, "origin": origin})
    }

    fn dependencies(
        &mut self,
        edges: &BTreeMap<DependencyAlias, PackageRequirement>,
    ) -> Vec<Value> {
        edges.iter().map(|(alias, req)| self.requirement(alias.as_str(), req)).collect()
    }

    fn candidate(&mut self, row: &PackageCandidate, target: &TargetPlatform) -> Value {
        if let Some(ids) = self.by_source.get(&row.source)
            && let Some(&id) = ids.iter().find(|&&id| self.candidates[id] == *row)
        {
            return self.encoded[id].clone();
        }
        let id = self.candidates.len();
        let encoded = json!({
            "id": id,
            "source": source(&row.source, &row.version),
            "compiler": row.compiler,
            "released": row.released,
            "platform": row.platforms.is_empty() || row.platforms.iter().any(|p| p.matches(target)),
            "dependencies": self.dependencies(&row.dependencies),
        });
        self.candidates.push(row.clone());
        self.by_source.entry(row.source.clone()).or_default().push(id);
        self.encoded.push(encoded.clone());
        encoded
    }

    fn start(&mut self, request: &ResolutionRequest) -> Value {
        let pins: Vec<_> = request
            .pins
            .iter()
            .map(|(key, pin)| (key, source(&pin.source, &pin.version)))
            .collect();
        let overrides: Vec<_> =
            request.overrides.iter().map(|(key, req)| (key, self.requirement("", req))).collect();
        json!({
            "locked": false,
            "root": request.root,
            "candidate": self.candidate(&request.candidate, &request.target),
            "development": self.dependencies(&request.candidate.development),
            "compiler": request.compiler,
            "policy": request.policy,
            "overrides": overrides,
            "pins": pins,
        })
    }

    fn batch(
        &mut self,
        actual: &PackageKey,
        set: CandidateSet,
        target: &TargetPlatform,
    ) -> Result<Value, ProviderFailure> {
        let mut sources = BTreeMap::new();
        for candidate in &set.candidates {
            if &identity(&candidate.source) != actual
                || sources.insert(&candidate.source, candidate).is_some_and(|old| old != candidate)
            {
                return Err(unavailable(
                    "source provider returned inconsistent package identity or metadata",
                ));
            }
        }
        let candidates =
            sources.values().map(|row| self.candidate(row, target)).collect::<Vec<_>>();
        Ok(json!({"candidates": candidates, "branches": set.branches}))
    }

    fn get(&self, id: usize) -> Result<&PackageCandidate, ProviderFailure> {
        self.candidates.get(id).ok_or_else(|| unavailable("unknown candidate in solver reply"))
    }

    fn field(&self, id: usize) -> Result<&PackageRequirement, ProviderFailure> {
        self.fields.get(id).ok_or_else(|| unavailable("unknown manifest field in solver reply"))
    }

    fn explain(
        &self,
        request: &ResolutionRequest,
        reason: Reason,
    ) -> Result<String, ProviderFailure> {
        Ok(match reason {
            Reason::Duplicate(alias) => format!("duplicate active dependency alias `{alias}`"),
            Reason::RootAliases => {
                "multiple logical identities replace the selected root package".into()
            }
            Reason::UnsupportedRoot => {
                "the root does not support the selected compiler/platform".into()
            }
            Reason::Incompatible(key, id) => {
                let row = self.get(id)?;
                format!(
                    "requirements for {key:?} cannot use version {} from {:?}",
                    row.version, row.source
                )
            }
            Reason::NoCandidate(key) => format!(
                "no source for {key:?} satisfies all required selectors on {} with compiler {}",
                request.target, request.compiler
            ),
            Reason::Cycle => "normal package dependencies form a cycle".into(),
            Reason::Depth => "dependency search exceeds 256 package decisions".into(),
            Reason::Unsatisfiable => "no compatible dependency graph".into(),
        })
    }
}

fn pin_for<'a>(
    request: &'a ResolutionRequest,
    key: &PackageKey,
    actual: &PackageKey,
    pinned: bool,
) -> Result<Option<&'a PackagePin>, ProviderFailure> {
    if !pinned {
        return Ok(None);
    }
    request
        .pins
        .get(key)
        .filter(|pin| &identity(&pin.source) == actual)
        .map(Some)
        .ok_or_else(|| unavailable("invalid source pin in solver reply"))
}

/// Resolve one graph with the installed Fai solver. Only the provider performs
/// I/O; a provider failure aborts the conversation with its original diagnostic.
pub fn resolve_graph(
    provider: &mut impl ResolverProvider,
    request: &ResolutionRequest,
) -> Result<ResolvedGraph, ResolutionError> {
    let mut solver = Solver::default();
    let graph = solver.resolve(provider, request)?;
    solver.finish()?;
    Ok(graph)
}

#[derive(Deserialize)]
enum Validation {
    Valid,
    Aliases,
    Absent,
    Edges,
    Mismatch(usize),
    Compiler(usize),
}

/// One private process for the roots prepared in a single transaction.
#[derive(Default)]
pub(crate) struct Solver(Option<Tool>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Choice {
    pub policy: ResolutionPolicy,
    pub restore: bool,
    pub reselect_compiler: bool,
    shared: Vec<PackageKey>,
}

pub(crate) struct Snapshot<'a> {
    pub operation: &'a PreparePolicy,
    pub locked: bool,
    pub current: bool,
    pub lock: &'a LockFile,
    pub graph: Option<&'a LockedGraph>,
    pub shared: BTreeMap<PackageKey, PackagePin>,
}

impl Solver {
    fn tool(&mut self) -> Result<&mut Tool, ProviderFailure> {
        if self.0.is_none() {
            self.0 = Some(Tool::start("resolve").map_err(unavailable)?);
        }
        Ok(self.0.as_mut().expect("initialized solver"))
    }

    pub(crate) fn finish(self) -> Result<(), ProviderFailure> {
        if let Some(tool) = self.0 {
            tool.finish().map_err(unavailable)?;
        }
        Ok(())
    }

    /// Send only the names and source identities needed by the selection
    /// policy. The original pins retain their branch and release evidence.
    pub(crate) fn prepare(
        &mut self,
        request: &mut ResolutionRequest,
        mut snapshot: Snapshot<'_>,
    ) -> Result<Choice, ProviderFailure> {
        let mut aliases = Vec::new();
        let mut keys = Vec::new();
        if matches!(snapshot.operation, PreparePolicy::Update(names) if !names.is_empty()) {
            for (alias, requirement) in
                request.candidate.dependencies.iter().chain(&request.candidate.development)
            {
                aliases.push((alias, requirement.package.clone()));
            }
            for edge in snapshot.graph.into_iter().flat_map(|graph| &graph.edges) {
                if let Some(package) = snapshot.lock.package(&edge.to) {
                    aliases.push((&edge.alias, package.logical.key()));
                }
            }
            keys.extend(request.pins.keys());
        }
        let previous: Vec<_> = snapshot
            .graph
            .into_iter()
            .flat_map(|graph| &graph.base_packages)
            .map(|row| (row.logical.key(), source(&row.source.source(), &row.version)))
            .collect();
        let shared: Vec<_> = snapshot
            .shared
            .iter()
            .map(|(key, pin)| (key, source(&pin.source, &pin.version)))
            .collect();
        let input = json!({
            "operation":snapshot.operation, "locked":snapshot.locked, "current":snapshot.current,
            "aliases":aliases, "keys":keys, "previous":previous, "shared":shared
        });
        let choice: Result<Choice, String> = self.tool()?.exchange(&input).map_err(unavailable)?;
        let mut choice = choice.map_err(|message| ProviderFailure {
            code: fai_package::RESOLUTION_CONFLICT,
            message,
        })?;
        for key in choice.shared.drain(..) {
            let pin = snapshot
                .shared
                .remove(&key)
                .ok_or_else(|| unavailable("unknown shared pin in solver reply"))?;
            request.pins.insert(key, pin);
        }
        Ok(choice)
    }

    pub(crate) fn validate(
        &mut self,
        request: &ResolutionRequest,
        graph: &ResolvedGraph,
    ) -> Result<(), ProviderFailure> {
        let mut sources = Sources::default();
        let root = sources.start(request);
        let packages = graph
            .packages
            .iter()
            .map(|(key, row)| (key, sources.candidate(row, &request.target)))
            .collect::<Vec<_>>();
        let input = json!({
            "locked": true, "request": root, "packages": packages,
            "edges": graph.edges, "branches": graph.branches.iter().collect::<Vec<_>>(),
        });
        let invalid =
            |message: String| ProviderFailure { code: fai_package::INVALID_LOCK, message };
        Err(match self.tool()?.exchange(&input).map_err(unavailable)? {
            Validation::Valid => return Ok(()),
            Validation::Aliases => ProviderFailure {
                code: fai_package::RESOLUTION_CONFLICT,
                message: "multiple logical identities replace the selected root".into(),
            },
            Validation::Absent => {
                invalid("required logical package is absent from the lock".into())
            }
            Validation::Edges => {
                invalid("locked edges disagree with selected package manifests".into())
            }
            Validation::Mismatch(id) => {
                let field = sources.field(id)?;
                invalid(format!(
                    "locked selection violates {:?} for {:?}",
                    field.selector, field.package
                ))
            }
            Validation::Compiler(id) => {
                let candidate = sources.get(id)?;
                ProviderFailure {
                    code: fai_package::COMPILER_MISMATCH,
                    message: format!(
                        "valid locked package {:?} requires Fai {}; selected compiler is {}",
                        candidate.source, candidate.compiler, request.compiler
                    ),
                }
            }
        })
    }

    pub(crate) fn resolve(
        &mut self,
        provider: &mut impl ResolverProvider,
        request: &ResolutionRequest,
    ) -> Result<ResolvedGraph, ResolutionError> {
        let tool = self.tool()?;
        let mut sources = Sources::default();
        let mut input = sources.start(request);
        loop {
            match tool.exchange(&input).map_err(unavailable)? {
                Reply::Fetch { key, actual, pin, refresh, selectors } => {
                    let fields = selectors
                        .into_iter()
                        .map(|id| sources.field(id))
                        .collect::<Result<Vec<_>, _>>()?;
                    if fields.is_empty() || fields.iter().any(|f| f.package != actual) {
                        return Err(unavailable("solver requested an undeclared source").into());
                    }
                    let selectors =
                        fields.into_iter().map(|f| f.selector.clone()).collect::<Vec<_>>();
                    let pin = pin_for(request, &key, &actual, pin)?;
                    let batch = provider.candidates(&actual, &selectors, pin, refresh)?;
                    input = sources.batch(&actual, batch, &request.target)?;
                }
                Reply::Solved { packages, edges, branches } => {
                    let mut selected = BTreeMap::new();
                    for (key, id) in packages {
                        let row = sources.get(id)?;
                        let expected = request.overrides.get(&key).map_or(&key, |r| &r.package);
                        if identity(&row.source) != *expected
                            || selected.insert(key, row.clone()).is_some()
                        {
                            return Err(unavailable("inconsistent source in solver reply").into());
                        }
                    }
                    if selected.get(&request.root) != Some(&request.candidate)
                        || edges.iter().any(|edge| {
                            !selected.contains_key(&edge.to)
                                || edge
                                    .from
                                    .as_ref()
                                    .is_some_and(|from| !selected.contains_key(from))
                        })
                    {
                        return Err(unavailable("incomplete graph in solver reply").into());
                    }
                    return Ok(ResolvedGraph {
                        root: request.root.clone(),
                        packages: selected,
                        edges,
                        branches: branches.into_iter().collect(),
                    });
                }
                Reply::Conflict { reason, requirements } => {
                    let requirements = requirements
                        .into_iter()
                        .map(|id| sources.field(id).cloned())
                        .collect::<Result<_, _>>()?;
                    return Err(ResolutionConflict {
                        requirements,
                        message: sources.explain(request, reason)?,
                    }
                    .into());
                }
            }
        }
    }
}
