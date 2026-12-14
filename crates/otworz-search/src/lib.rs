//! Search over document snapshots: `memchr::memmem` for literals, `regex-automata`
//! when ignoring case, chunked with overlap (docs/architecture.md §6.4, ADR-0010).
//!
//! The jobs are synchronous and advance one bounded [`step`](FindAll::step) at a time.
//! The caller cancels a job by not calling it again.

mod jobs;
mod needle;
mod replace;
mod transform;

pub use jobs::{Direction, FindAll, FindOne, Found, MAX_POSITIONS, Matches, Step};
pub use needle::{Hay, MAX_NEEDLE, MAX_REGEX_MATCH, Needle, NeedleError, Scratch};
pub use replace::{Groups, Replacement};
pub use transform::{MAX_EXPANSION, ReplaceAll, Replaced};
