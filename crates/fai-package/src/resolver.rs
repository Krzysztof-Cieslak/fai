//! Package identities and immutable provider snapshots for the Fai solver.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    DependencyAlias, GitBranch, GitPackage, GitRevision, PackageVersion, PlatformPredicate,
    TargetPlatform, VersionRequirement,
};

/// A logical package, independent of dependency aliases and selected revisions.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PackageKey {
    /// A canonical repository and package subdirectory.
    Git(GitPackage),
    /// A caller-normalized local directory identity.
    Path(String),
}

/// The immutable Git revision or mutable local directory supplying a package.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum PackageSource {
    /// Exact source bytes from a repository snapshot.
    Git { package: GitPackage, revision: GitRevision },
    /// Caller-normalized package directory.
    Path(String),
}

/// A source selector on one dependency edge.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum PackageSelector {
    /// A requirement on verified releases.
    Version(VersionRequirement),
    /// An exact commit.
    Revision(GitRevision),
    /// A branch with an explicit revision binding.
    Branch(GitBranch),
    /// A local path with an optional version constraint.
    Path(Option<VersionRequirement>),
}

/// A location-independent link back to an authored manifest field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequirementOrigin {
    /// Manifest identifier chosen by the caller.
    pub manifest: String,
    /// Field path understood by the manifest document's location table.
    pub field: String,
}

/// One declared dependency, with an explicit logical identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageRequirement {
    /// Identity to unify within this graph.
    pub package: PackageKey,
    /// Authored source/version constraint.
    pub selector: PackageSelector,
    /// Source provenance for conflict explanations.
    pub origin: RequirementOrigin,
}

/// Validated metadata for a candidate package snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageCandidate {
    /// Actual selected source, distinct from a replaced logical key.
    pub source: PackageSource,
    /// Version declared by this snapshot.
    pub version: PackageVersion,
    /// Whether the declared version has a verified canonical release tag here.
    pub released: bool,
    /// Compatible compiler releases.
    pub compiler: VersionRequirement,
    /// Empty for unrestricted, otherwise an OR-list of target predicates.
    pub platforms: Vec<PlatformPredicate>,
    /// Active normal dependencies; inactive target declarations are excluded.
    pub dependencies: BTreeMap<DependencyAlias, PackageRequirement>,
    /// Active development declarations, used only for the selected root.
    pub development: BTreeMap<DependencyAlias, PackageRequirement>,
    /// Digest of semantic manifest inputs, independent of comments and locations.
    pub manifest_fingerprint: String,
    /// Verified immutable source digest, absent for mutable local directories.
    pub checksum: Option<String>,
}

/// A selection retained from a previous graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackagePin {
    /// Previously selected source.
    pub source: PackageSource,
    /// Previous declared version.
    pub version: PackageVersion,
    /// Whether a canonical release mapping was accepted for this version/source.
    pub released: bool,
    /// Branch selections to retain during conservative repair.
    pub branches: BTreeMap<GitBranch, GitRevision>,
}

impl PackagePin {
    /// Captures a candidate without inventing any branch provenance.
    #[must_use]
    pub fn candidate(candidate: &PackageCandidate) -> Self {
        Self {
            source: candidate.source.clone(),
            version: candidate.version.clone(),
            released: candidate.released,
            branches: BTreeMap::new(),
        }
    }
}

/// Snapshot-consistent candidate metadata returned by a source provider.
#[derive(Debug, Clone, Default)]
pub struct CandidateSet {
    /// All available candidates, including older compatible releases.
    pub candidates: Vec<PackageCandidate>,
    /// Bindings for requested branches. The provider retains unchanged pins
    /// unless `refresh` is requested or that branch has no prior binding.
    pub branches: BTreeMap<GitBranch, GitRevision>,
}

/// A retrieval/integrity failure that must never be treated as an older-version fallback.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ProviderFailure {
    /// Stable package diagnostic category.
    pub code: fai_diagnostics::DiagnosticCode,
    /// Sanitized provider explanation.
    pub message: String,
}

/// Supplies immutable metadata without exposing I/O to compiler queries.
pub trait ResolverProvider {
    /// Returns release candidates plus every requested commit/branch candidate.
    /// Version selectors must not prematurely discard candidates needed by
    /// targeted updates. Results are sorted and filtered by the resolver.
    fn candidates(
        &mut self,
        package: &PackageKey,
        selectors: &[PackageSelector],
        pin: Option<&PackagePin>,
        refresh: bool,
    ) -> Result<CandidateSet, ProviderFailure>;
}

/// Observable version-selection preference, after all constraints are enforced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionPolicy {
    /// Retain existing pins where possible, then select newest eligible sources.
    Conservative,
    /// Release every relevant pin and refresh mutable refs.
    UpdateAll,
    /// Maximize these keys first, retaining other pins where possible.
    Update(BTreeSet<PackageKey>),
}

/// Inputs for exactly one root, target, and shared/personal context.
pub struct ResolutionRequest {
    /// The selected root's logical identity.
    pub root: PackageKey,
    /// Current root metadata; development edges originate at a synthetic root.
    pub candidate: PackageCandidate,
    /// Compiler eligibility filter.
    pub compiler: PackageVersion,
    /// Target eligibility filter.
    pub target: TargetPlatform,
    /// Existing source selections for this graph only.
    pub pins: BTreeMap<PackageKey, PackagePin>,
    /// Fully precedence-resolved root replacements, keyed by original identity.
    pub overrides: BTreeMap<PackageKey, PackageRequirement>,
    /// Source-selection preferences.
    pub policy: ResolutionPolicy,
}

/// One exact graph edge; `None` denotes the synthetic development root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedEdge {
    /// Normal source package, or the synthetic root for development dependencies.
    pub from: Option<PackageKey>,
    /// Authored import alias.
    pub alias: DependencyAlias,
    /// Selected logical package.
    pub to: PackageKey,
}

/// A complete, validated source graph with one selection per logical package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedGraph {
    /// Selected root.
    pub root: PackageKey,
    /// Exact selected sources and metadata.
    pub packages: BTreeMap<PackageKey, PackageCandidate>,
    /// Exact alias-labelled normal and development edges.
    pub edges: Vec<ResolvedEdge>,
    /// Only branch bindings actually used in this solution.
    pub branches: BTreeMap<PackageKey, BTreeMap<GitBranch, GitRevision>>,
}

/// A conflict explains the converging authored requirements.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ResolutionConflict {
    /// Causal requirements, with manifest-field provenance.
    pub requirements: Vec<PackageRequirement>,
    /// Explanation of the unsatisfied constraint or cycle.
    pub message: String,
}

/// Distinguishes unsatisfiability from fatal provider failures.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolutionError {
    /// No selection can satisfy the authored requirements.
    #[error(transparent)]
    Conflict(#[from] ResolutionConflict),
    /// Source retrieval or integrity failed; preferences cannot bypass it.
    #[error(transparent)]
    Provider(#[from] ProviderFailure),
}
