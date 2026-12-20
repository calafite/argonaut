// author: Walter Linhares
// created: 2026-06-21
// modified: 2026-12-19

//! command argument definitions grouped by workflow domain.

/// build command argument definitions.
pub mod build;
pub use build::{BuildArgs, DebugArgs, PeekArgs};

/// testing command argument definitions.
pub mod testing;
pub use testing::{CaseArgs, CaseSubcommand, InteractArgs, StressArgs, TestArgs};

/// workspace command argument definitions.
pub mod workspace;
pub use workspace::{CleanArgs, ConfigArgs, ListenArgs, NewArgs};

/// tool command argument definitions.
pub mod tools;
pub use tools::{BundleArgs, CompdbArgs, DoctorArgs, FormatArgs, ProfileArgs};
