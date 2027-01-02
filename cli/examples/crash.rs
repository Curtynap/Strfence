//! For the tests: a Rust plugin that crashes with the caller's text in its message.

use strfence_cli::{Args, Command, Example, Failure, Field, FieldKind, Output, Spec};

struct Crash;

static SPEC: Spec = Spec {
    name: "crash",
    summary: "Crash.",
    description: "For tests.",
    args: &[],
    list: None,
    fields: &[Field {
        name: "text",
        help: "Never returned.",
        kind: FieldKind::Text,
        optional: false,
    }],
    prints: None,
    examples: &[Example {
        text: "",
        args: &[],
        result: "{}",
    }],
};

impl Command for Crash {
    fn spec(&self) -> &'static Spec {
        &SPEC
    }

    fn run(&self, text: &str, _: &Args, _: &mut Output) -> Result<(), Failure> {
        panic!("{text}")
    }
}

fn main() -> std::process::ExitCode {
    strfence_cli::run(vec![Box::new(Crash)])
}
