//! Platform-level deterministic content proofs and production transaction primitives.

pub mod approval;
pub mod cli;
pub mod device;
pub mod governance;
pub mod legacy;
pub mod machine;
pub mod operations;
pub mod profile;
pub mod project;
pub mod proof;
pub mod release;
pub mod service;
pub mod transaction;

pub use proof::{prove_path, Proof, ProofError, ALGORITHM};
