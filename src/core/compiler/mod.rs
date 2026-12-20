// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

//! compiler service, options, and supporting compiler capabilities.

mod arguments;
mod flags;
mod fuzzy;
mod io;
mod metadata;
mod peek;
mod service;
mod toolchain;

pub use arguments::BuildArguments;
pub use metadata::BuildMetadata;
pub use peek::PeekOptions;
pub use service::Compiler;
