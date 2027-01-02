//! A plugin in Rust: one extra command, compiled in next to the built-in ones.
//!
//! Try `echo hi | cargo run --example shout -- shout --times 2`.

use strfence_cli::{
    Arg, ArgKind, Args, Command, Example, Failure, Field, FieldKind, Need, Output, Spec,
};

struct Shout;

static SPEC: Spec = Spec {
    name: "shout",
    summary: "Turn text into capitals.",
    description: "Turn text into capital letters, and repeat it if asked.",
    args: &[Arg {
        name: "times",
        help: "How often to repeat the text.",
        kind: ArgKind::Count { min: 1, max: 10 },
        need: Need::DefaultCount(1),
    }],
    fields: &[Field {
        name: "text",
        help: "The text in capitals.",
        kind: FieldKind::Text,
        optional: false,
    }],
    prints: Some("text"),
    examples: &[Example {
        text: "hé ",
        args: &[("times", "2")],
        result: r#"{"text":"HÉ HÉ "}"#,
    }],
    ..Spec::EMPTY
};

impl Command for Shout {
    fn spec(&self) -> &'static Spec {
        &SPEC
    }

    fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
        let times = usize::try_from(args.need_count("times")?).unwrap_or(1);
        out.finish(&[("text", (&text.to_uppercase().repeat(times)).into())])
    }
}

fn main() -> std::process::ExitCode {
    strfence_cli::run(vec![Box::new(Shout)])
}
