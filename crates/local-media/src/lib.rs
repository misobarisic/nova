//! The user's own video files: reading names, scanning folders, deciding which
//! title a file belongs to, and remembering corrections.
//!
//! No UI, no network and no logging. Nothing here writes to, renames or deletes
//! a user's file; the only file system access is reading, in [`scan`].
//! `Debug` output of most types contains private names, so log only ids and
//! the counters in [`scan::Stats`].

pub mod choices;
pub mod decide;
pub mod documents;
pub mod nfo;
pub mod parse;
pub mod scan;
pub mod sidecar;
pub mod types;

#[cfg(test)]
mod parse_tests;
#[cfg(test)]
mod scan_tests;
#[cfg(test)]
mod test_dir;

pub use parse::{Kind, Parsed, Span, parse, title_key};
pub use types::*;
