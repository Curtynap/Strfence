//! `strfence check`: runs every command against its own examples and awkward input.

use serde_json::Value as Json;

use crate::{Args, Command, Example, FailureKind, Kernel};

/// Text that often breaks text tools.
const AWKWARD: [&str; 7] = [
    "",
    "\0",
    "a\r\nb\rc\n",
    "é🦀\u{301}\u{202E}",
    "```\nopen",
    "\u{FEFF}\u{2028}\"\\",
    "                                        \n\n\n",
];

/// Returns a sentence for each problem found. An empty list means that all passed.
#[must_use]
pub fn check(kernel: &Kernel) -> Vec<String> {
    let mut problems = Vec::new();
    for command in kernel.commands() {
        for (index, example) in command.spec().examples.iter().enumerate() {
            if let Err(problem) = run_example(kernel, command, example) {
                let name = command.spec().name;
                problems.push(format!("{name}, example {}: {problem}", index + 1));
            }
        }
    }
    for command in kernel.commands() {
        // If this program is killed one day, nothing else stops a plugin that goes on.
        if !command.end() {
            let name = command.spec().name;
            problems.push(format!(
                "{name}: the plugin does not end within a second after its input"
            ));
        }
    }
    problems
}

fn run_example(kernel: &Kernel, command: &dyn Command, example: &Example) -> Result<(), String> {
    let mut args = Args::new(command.spec());
    for (name, value) in example.args {
        args.set_word(name, value).map_err(|f| f.to_string())?;
    }
    let args = args.complete().map_err(|f| f.to_string())?;
    let expected: Json = serde_json::from_str(example.result)
        .map_err(|_| "its expected result is not JSON".to_owned())?;
    let run = |text| kernel.run(command, text, &args);

    let result = run(example.text).map_err(|f| f.to_string())?;
    let parsed: Json = serde_json::from_str(&result).map_err(|e| e.to_string())?;
    if parsed != expected {
        return Err(format!("expected {expected} but got {parsed}"));
    }
    for text in [example.text].into_iter().chain(AWKWARD) {
        let first = run(text);
        if let Err(failure) = &first {
            if matches!(
                failure.kind(),
                FailureKind::Contract | FailureKind::Internal
            ) {
                return Err(format!("with the text {text:?}, {failure}"));
            }
        }
        if first != run(text) {
            return Err(format!(
                "two calls with the text {text:?} gave different results"
            ));
        }
    }
    Ok(())
}
