//! Document model: a persistent piece tree over an immutable original file plus an
//! append-only add log, a bounded page cache and a sparse line index
//! (docs/architecture.md §4, ADR-0004, ADR-0006, ADR-0007).
//!
//! Still to come: moving a large add log out of memory (§4.4).
//!
//! Invariants:
//! - The document is bytes. Positions are `u64` byte offsets.
//! - Nothing here performs I/O on the caller's thread except through an explicit
//!   `IoCtx` capability that only background jobs hold.
//! - Every cache and index has a byte budget.

pub mod cache;
pub mod charset;
pub mod display;
pub mod document;
pub mod line_index;
pub mod rows;
pub mod snapshot;
pub mod transform;
mod tree;

pub use tree::{MAX_OFFSET, MAX_TRANSFORMS};

/// Part of this crate's interface: every function that may block takes one.
pub use otworz_storage::IoCtx;
