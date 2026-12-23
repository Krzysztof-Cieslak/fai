//! Discover the integration cases outside the retained-image binary.
//!
//! Qualification lists both binaries using libtest, including macro-generated
//! cases and properties. Each source module must occur in exactly one list.
//! Executable assertions run separately in their own harnesses.

#![allow(
    clippy::duplicate_mod,
    reason = "the original standalone integration tests each import their own private support modules"
)]

#[path = "../tests/backend_incremental.rs"]
mod backend_incremental;
#[path = "../tests/benchmark_fixtures.rs"]
mod benchmark_fixtures;
#[path = "../tests/benchmark_process.rs"]
mod benchmark_process;
#[path = "../tests/bounds_safety.rs"]
mod bounds_safety;
#[path = "../tests/catalog.rs"]
mod catalog;
#[path = "../tests/cli.rs"]
mod cli;
#[path = "../tests/comparison_totality.rs"]
mod comparison_totality;
#[path = "../tests/contract_events.rs"]
mod contract_events;
#[path = "../tests/corpus.rs"]
mod corpus;
#[path = "../tests/cross_module.rs"]
mod cross_module;
#[path = "../tests/diagnostics.rs"]
mod diagnostics;
#[path = "../tests/evaluator_parity.rs"]
mod evaluator_parity;
#[path = "../tests/exported_reachability.rs"]
mod exported_reachability;
#[path = "../tests/fixtures.rs"]
mod fixtures;
#[path = "../tests/forcing_effects.rs"]
mod forcing_effects;
#[path = "../tests/http_ipv6.rs"]
mod http_ipv6;
#[path = "../tests/incremental.rs"]
mod incremental;
#[path = "../tests/literal_patterns.rs"]
mod literal_patterns;
#[path = "../tests/local_inference.rs"]
mod local_inference;
#[path = "../tests/native.rs"]
mod native;
#[path = "../tests/native_peers.rs"]
mod native_peers;
#[path = "../tests/opaque_aliases.rs"]
mod opaque_aliases;
#[path = "../tests/package_scopes.rs"]
mod package_scopes;
#[path = "../tests/parse_queries.rs"]
mod parse_queries;
#[path = "../tests/perceus_space.rs"]
mod perceus_space;
#[path = "../tests/perf_guards.rs"]
mod perf_guards;
#[path = "../tests/persistent_cache.rs"]
mod persistent_cache;
#[path = "../tests/properties.rs"]
mod properties;
#[path = "../tests/real_world.rs"]
mod real_world;
#[path = "../tests/real_world_locals.rs"]
mod real_world_locals;
#[path = "../tests/resolve_queries.rs"]
mod resolve_queries;
#[path = "../tests/reuse.rs"]
mod reuse;
#[path = "../tests/samples.rs"]
mod samples;
#[path = "../tests/session_concurrency.rs"]
mod session_concurrency;
#[path = "../tests/session_sync.rs"]
mod session_sync;
#[path = "../tests/source_origin.rs"]
mod source_origin;
#[path = "../tests/std_lib.rs"]
mod std_lib;
#[path = "../tests/store_app.rs"]
mod store_app;
#[path = "../tests/syntax_nesting.rs"]
mod syntax_nesting;
#[path = "../tests/test_revision.rs"]
mod test_revision;
#[path = "../tests/tls_eof.rs"]
mod tls_eof;
#[path = "../tests/type_queries.rs"]
mod type_queries;
