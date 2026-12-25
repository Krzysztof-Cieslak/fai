//! Build and validate independent benchmark programs and their measurements.
//! Only the workload library is linked into a native Rust peer.

pub use fai_bench_workloads::{
    algorithms, benchmark_aot, benchmark_process, contracts as benchmark_contracts, footprint,
    memory_workloads, sorting, tail_components, tree_lookup,
};
pub mod allocation_design;
pub mod bench_summary;
pub mod compiler;
pub mod native_peer;
pub mod ocaml;
