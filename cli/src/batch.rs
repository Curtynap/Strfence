//! `strfence batch`: one JSON request per line, one JSON answer per line, in order.

use std::fmt::Write as _;
use std::io::{self, Read, Write};

use serde_json::{Map, Value as Json};

use crate::{Failure, Kernel, lines};

/// Answers requests from `input` until it ends.
///
/// A request is `{"id": 1, "command": "clamp", "text": "...", "args": {"max_bytes": 9}}`.
/// `id` and `args` are optional. The answer is `{"id": 1, "ok": true, "result": {...}}` or
/// `{"id": 1, "ok": false, "error": {"kind": "usage", "message": "..."}}`. A bad request
/// gets an error and does not stop the others.
///
/// # Errors
///
/// Fails only if reading or writing does.
pub fn serve(kernel: &Kernel, input: impl Read, output: impl Write) -> io::Result<()> {
    let max = lines::longest(kernel.limits().max_input);
    // A plugin program can be slow, so no finished answer should wait for it.
    let eager = kernel.has_programs();
    lines::serve(input, output, max, eager, |line| {
        let mut id = Json::Null;
        let result = match line {
            Some(line) => answer(kernel, line, &mut id),
            None => Err(Failure::limit("the request is too long")),
        };
        let size = result.as_ref().map_or(0, String::len);
        let mut reply = String::with_capacity(size + 64);
        // Writing to a `String` does not fail.
        let _ = write!(reply, "{{\"id\":{id},\"ok\":{},", result.is_ok());
        match result {
            Ok(json) => {
                reply.push_str("\"result\":");
                reply.push_str(&json);
            }
            Err(failure) => {
                reply.push_str("\"error\":");
                reply.push_str(&error_json(&failure).to_string());
            }
        }
        reply.push('}');
        Some(reply.into_bytes())
    })
}

pub fn error_json(failure: &Failure) -> Json {
    serde_json::json!({
        "kind": failure.kind().name(),
        "message": failure.to_string(),
    })
}

fn answer(kernel: &Kernel, line: &[u8], id: &mut Json) -> Result<String, Failure> {
    let mut unknown = None;
    let request: Map<String, Json> = serde_json::from_slice(line)
        .or_else(|error| {
            unknown = Some(lines::HALF_CHARACTER.into());
            lines::replace_half_characters(line)
                .map_or(Err(error), |line| serde_json::from_slice(&line))
        })
        .map_err(|_| Failure::usage("the request is not a JSON object"))?;
    let halved = unknown.is_some();
    let (mut command, mut text, mut args) = (None, None, Map::new());
    for (key, value) in request {
        match (key.as_str(), value) {
            ("id", Json::String(value)) if halved && value.contains('\u{FFFD}') => {}
            ("id", value @ (Json::String(_) | Json::Null)) => *id = value,
            ("id", Json::Number(value)) if value.is_i64() || value.is_u64() => *id = value.into(),
            ("command", Json::String(name)) => command = Some(name),
            ("text", Json::String(value)) => text = Some(value),
            ("args", Json::Object(value)) => args = value,
            ("id", _) => {
                unknown = Some("id must be text or a whole number of at most 64 bits".into());
            }
            ("command" | "text" | "args", _) => {
                unknown = Some(format!("{key} has the wrong type"));
            }
            _ => unknown = Some("a request has only id, command, text and args".into()),
        }
    }
    if let Some(problem) = unknown {
        return Err(Failure::usage(problem));
    }
    let name = command.ok_or_else(|| Failure::usage("command is missing"))?;
    let text = text.ok_or_else(|| Failure::usage("text is missing"))?;
    let command = kernel.find(&name).ok_or_else(|| unknown_command(kernel))?;
    kernel.call(command, &text, args)
}

pub fn unknown_command(kernel: &Kernel) -> Failure {
    let names: Vec<_> = kernel.commands().map(|c| c.spec().name).collect();
    Failure::usage(format!("unknown command; there are {}", names.join(", ")))
}
