//! Application layer — use cases that orchestrate domain primitives
//! across ports.
//!
//! Depends on: `domain`, `ports`. Must not depend on `adapters` or
//! `drivers`.

pub mod capture;
pub mod batch_orchestrator;
pub mod decide;
pub mod orchestrator;
pub mod policy;
pub mod transform;
