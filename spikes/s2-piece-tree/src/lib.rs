//! Spike S2: persistent piece tree over an immutable original, chunked add log and a
//! bounded CLOCK page cache (docs/architecture.md §4, ADR-0004, ADR-0005).

pub mod add_log;
pub mod cache;
pub mod document;
pub mod source;
pub mod tree;

pub use document::{Document, Snapshot};
pub use source::{ByteSource, FileSource, MemSource};
