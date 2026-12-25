//! Package ownership, target-local source visibility, and dependency environments.

use std::collections::BTreeMap;

use crate::Db;

/// A database-local package instantiation, registered under a stable source key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackageId(pub(crate) u32);

impl PackageId {
    /// Its index in the database's package registry.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A source's role within its package, independent of its filesystem location.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum SourceRole {
    /// A shared production module.
    #[default]
    Library,
    /// A named executable's private source scope.
    Executable(String),
    /// Additional package tests, with access to development dependencies.
    Test,
}

/// Dependency bindings and stable identity of one package instantiation.
#[salsa::input(debug)]
pub struct PackageEnvironment {
    /// The registry identity used by source ownership.
    pub id: PackageId,
    /// Stable source/instantiation key, independent of registration order.
    #[returns(ref)]
    pub key: String,
    /// Explicitly declared normal dependency aliases.
    #[returns(ref)]
    pub dependencies: BTreeMap<String, PackageId>,
    /// Aliases available only in additional test sources.
    #[returns(ref)]
    pub development: BTreeMap<String, PackageId>,
}

#[salsa::input(singleton, debug)]
pub(crate) struct PackageRegistry {
    #[returns(ref)]
    pub entries: Vec<PackageEnvironment>,
}

#[salsa::tracked]
fn registered_package(
    db: &dyn Db,
    registry: PackageRegistry,
    id: PackageId,
) -> Option<PackageEnvironment> {
    registry.entries(db).get(id.index()).copied()
}

/// Retrieves a registered package with a per-id incremental projection.
pub fn package_environment(db: &dyn Db, id: PackageId) -> Option<PackageEnvironment> {
    registered_package(db, PackageRegistry::get(db), id)
}
