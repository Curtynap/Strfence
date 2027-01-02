//! The `strfence` program: a small kernel that runs text commands from a terminal, from
//! another program, or from an AI assistant over MCP.
//!
//! Every feature is a [`Command`]. The built-in ones have no access that a plugin lacks.
//! The kernel checks arguments before a command sees them and results before the caller
//! does, so a plugin only has to describe itself in a [`Spec`] and do its work.
//!
//! There are two ways to add a command:
//!
//! - **In Rust**, implement [`Command`] and pass it to [`run`]. This is the fastest way.
//!   The command is compiled in, and a call costs no more than one of a built-in.
//! - **In any language**, write a program that answers JSON lines and start it with
//!   `strfence --plugin PROGRAM`. It follows the same rules, and the kernel checks them.
//!
//! ```no_run
//! use strfence_cli::{
//!     Args, Command, Example, Failure, Field, FieldKind, Output, Spec,
//! };
//!
//! struct Shout;
//!
//! static SPEC: Spec = Spec {
//!     name: "shout",
//!     summary: "Turn text into capitals.",
//!     description: "Turn text into capital letters.",
//!     args: &[],
//!     list: None,
//!     fields: &[Field {
//!         name: "text",
//!         help: "The text in capitals.",
//!         kind: FieldKind::Text,
//!         optional: false,
//!     }],
//!     prints: Some("text"),
//!     examples: &[Example {
//!         text: "hi",
//!         args: &[],
//!         result: r#"{"text":"HI"}"#,
//!     }],
//! };
//!
//! impl Command for Shout {
//!     fn spec(&self) -> &'static Spec {
//!         &SPEC
//!     }
//!
//!     fn run(&self, text: &str, _: &Args, out: &mut Output) -> Result<(), Failure> {
//!         out.finish(&[("text", (&text.to_uppercase()).into())])
//!     }
//! }
//!
//! fn main() -> std::process::ExitCode {
//!     strfence_cli::run(vec![Box::new(Shout)])
//! }
//! ```
//!
//! Run `strfence check` to test a plugin against its own examples and awkward input.
#![forbid(unsafe_code)]

mod args;
mod batch;
mod check;
mod cli;
pub mod commands;
mod kernel;
mod lines;
mod manifest;
mod mcp;
mod output;
mod process;
mod spec;

pub use args::Args;
pub use batch::serve as serve_batch;
pub use check::check;
pub use cli::run;
pub use kernel::{Command, Failure, FailureKind, Kernel, Limits};
pub use mcp::serve as serve_mcp;
pub use output::{Output, Value};
pub use process::load as load_program;
pub use spec::{Arg, ArgKind, Example, Field, FieldKind, INTERFACE, List, MAX_COUNT, Need, Spec};
