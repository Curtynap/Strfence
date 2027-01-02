//! The built-in commands. Each uses only the public plugin interface.

mod chunk;
mod clamp;
mod code_blocks;
mod inspect;
mod measure;

use crate::Command;

/// Every built-in command, in the order that listings show them.
#[must_use]
pub fn all() -> Vec<Box<dyn Command>> {
    vec![
        Box::new(clamp::Clamp),
        Box::new(chunk::Chunk),
        Box::new(code_blocks::CodeBlocks),
        Box::new(measure::Measure),
        Box::new(inspect::Inspect),
    ]
}

/// Converts an argument that the kernel has already checked.
fn size(count: u64) -> usize {
    usize::try_from(count).unwrap_or(usize::MAX)
}

/// Removes a byte order mark, which would hide a Markdown fence on the first line.
fn without_mark(text: &str) -> &str {
    text.strip_prefix('\u{FEFF}').unwrap_or(text)
}
