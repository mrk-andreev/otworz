//! Headless editor model: selections, commands, viewport model, background jobs and
//! size-dependent policies (docs/architecture.md §4.8, §5, §8).
//!
//! This crate must not depend on GPUI or any async runtime (ADR-0003, ADR-0008).
//!
//! [`FileView`] and [`SearchTask`] do the work on
//! background threads; [`Navigator`] is the UI-thread half that decides what to show.

mod convert;
mod details;
mod edit;
pub mod journal;
mod navigator;
mod position;
mod save;
mod search;
mod syntax;
mod undo_spill;
mod view;

pub use convert::{Conversion, ConvertJob, Converted};
pub use details::{CaretPosition, Encoding, Format, LineEnding, SelectionSize};
pub use edit::{Action, Copied, DEFAULT_MAX_CURSORS, Motion, SelectMode, Selection};
pub use navigator::Navigator;
pub use otworz_search::{
    Direction, Found, MAX_REGEX_MATCH, Needle, NeedleError, ReplaceAll, Replaced, Replacement,
};
pub use otworz_syntax::{COLUMN_CLASSES, Class, Language};
pub use otworz_text::cache::CacheBudget;
pub use otworz_text::charset::{Charset, UTF16_LIMIT, Utf16};
pub use otworz_text::display::columns;
pub use otworz_text::document::Version;
pub use otworz_text::line_index::{Count, LineIndex};
pub use otworz_text::snapshot::Snapshot;
pub use position::Position;
pub use save::{SaveMode, SaveProgress, save, save_utf16};
pub use search::{Find, Search, SearchCommand, SearchStep, SearchTask};
pub use syntax::{Clock, FileScan, LexerBudget, SystemClock};
pub use view::{FileView, Request, Row, Target, Viewport};
