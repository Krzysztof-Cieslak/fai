//! Generate Fai workspace sources and value-preserving edits for the CLI benchmark.

mod synthetic;

pub use synthetic::{CorpusSpec, edit_public_body, generate};
