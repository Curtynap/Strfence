//! `strfence mcp`: a Model Context Protocol server over standard input and output.
//!
//! It serves the 2026-07-28 protocol, in which every request stands alone, and the older
//! protocols that start with an `initialize` handshake. Every command is one tool.

use std::io::{Read, Write};

use serde_json::{Map, Value as Json, json};

use crate::cli::Stop;
use crate::output::write_string;
use crate::{FailureKind, Kernel, lines};

const MODERN: &str = "2026-07-28";
/// Newest first.
const LEGACY: [&str; 2] = ["2025-11-25", "2025-06-18"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
/// Starts every tool name, because assistants often use several servers at once.
const PREFIX: &str = "strfence_";
/// The tools never change while the server runs.
const TTL_MS: u64 = 3_600_000;
const INSTRUCTIONS: &str = "Fast, exact text tools. Pass the text itself, not a file name. \
    Use them instead of counting or cutting text yourself.";

/// The fields of a newer tool result that are always the same, so a call does not have to
/// build them. They match [`server_info`].
const CALL_META: &str = concat!(
    r#","resultType":"complete","_meta":{"io.modelcontextprotocol/serverInfo":{"name":"strfence","version":""#,
    env!("CARGO_PKG_VERSION"),
    r#""}}"#
);

const PARSE: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const UNKNOWN_METHOD: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const UNSUPPORTED_VERSION: i64 = -32022;

/// Answers MCP messages from `input` until it ends.
///
/// # Errors
///
/// Fails only if reading or writing does.
pub fn serve(kernel: &Kernel, input: impl Read, output: impl Write) -> Result<(), Stop> {
    // Whether a client has used the older handshake on this connection.
    let mut legacy = false;
    lines::serve(input, output, kernel.limits(), true, |line| {
        let Some(line) = line else {
            return Some(error(
                None,
                &Problem::new(INVALID_REQUEST, "Message too long"),
            ));
        };
        if let Ok(message) = serde_json::from_slice(line) {
            return respond(kernel, message, &mut legacy, false);
        }
        let whole = lines::replace_half_characters(line);
        match whole.and_then(|line| serde_json::from_slice(&line).ok()) {
            Some(message) => respond(kernel, message, &mut legacy, true),
            None => Some(error(None, &Problem::new(PARSE, "Parse error"))),
        }
    })
}

struct Problem {
    code: i64,
    message: String,
    data: Option<Json>,
}

impl Problem {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

fn error(id: Option<&Json>, problem: &Problem) -> Vec<u8> {
    let mut error = json!({"code": problem.code, "message": problem.message});
    if let Some(data) = &problem.data {
        error["data"] = data.clone();
    }
    let mut reply = json!({"jsonrpc": "2.0", "error": error});
    if let Some(id) = id {
        reply["id"] = id.clone();
    }
    reply.to_string().into_bytes()
}

/// `halved` says that the message held half of a character, which has been replaced.
fn respond(kernel: &Kernel, message: Json, legacy: &mut bool, halved: bool) -> Option<Vec<u8>> {
    let invalid = |id, text: &str| Some(error(id, &Problem::new(INVALID_REQUEST, text)));
    let Json::Object(mut message) = message else {
        return invalid(None, "A message must be one JSON object");
    };
    let id = message.remove("id");
    let valid_id = match &id {
        // Half of a character in the id itself leaves no way to send the same id back.
        Some(Json::String(id)) => !(halved && id.contains('\u{FFFD}')),
        Some(Json::Number(number)) => number.is_i64() || number.is_u64(),
        _ => false,
    };
    let Some(Json::String(method)) = message.remove("method") else {
        if message.contains_key("result") || message.contains_key("error") {
            // The server sends no requests, so there is nothing that this could answer.
            return None;
        }
        return invalid(id.as_ref().filter(|_| valid_id), "method is missing");
    };
    // A notification never gets an answer. Calls finish before the next message is read,
    // so there is nothing left to cancel either.
    let id = id?;
    if !valid_id {
        return invalid(None, "id must be a string or an integer");
    }
    if message.get("jsonrpc") != Some(&json!("2.0")) {
        return invalid(Some(&id), "jsonrpc must be \"2.0\"");
    }
    let params = match message.remove("params") {
        None => Map::new(),
        Some(Json::Object(params)) => params,
        Some(_) => {
            let problem = Problem::new(INVALID_PARAMS, "params must be an object");
            return Some(error(Some(&id), &problem));
        }
    };
    match result(kernel, &method, params, legacy, halved) {
        Ok(result) => {
            let mut reply = format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":").into_bytes();
            reply.extend_from_slice(&result);
            reply.push(b'}');
            Some(reply)
        }
        Err(problem) => Some(error(Some(&id), &problem)),
    }
}

fn result(
    kernel: &Kernel,
    method: &str,
    mut params: Map<String, Json>,
    legacy: &mut bool,
    halved: bool,
) -> Result<Vec<u8>, Problem> {
    if method == "initialize" {
        *legacy = true;
        return Ok(initialize(&params).to_string().into_bytes());
    }
    let meta = params.remove("_meta");
    let modern = meta
        .as_ref()
        .is_some_and(|meta| meta.get(VERSION_KEY).is_some());
    // Older clients may ask this before the handshake. The newer protocol has no ping.
    if method == "ping" && !modern {
        return Ok(b"{}".to_vec());
    }
    if modern {
        check_meta(meta.as_ref())?;
    } else if !*legacy {
        let problem = format!("_meta must hold {VERSION_KEY}, or send initialize first");
        return Err(Problem::new(INVALID_PARAMS, problem));
    }

    // The fields that only the newer protocol has.
    let complete = |mut result: Json| {
        if modern {
            result["resultType"] = "complete".into();
            result["_meta"] = json!({"io.modelcontextprotocol/serverInfo": server_info()});
            result["ttlMs"] = TTL_MS.into();
            result["cacheScope"] = "public".into();
        }
        result.to_string().into_bytes()
    };
    match method {
        "server/discover" if modern => Ok(complete(json!({
            "supportedVersions": [MODERN],
            "capabilities": {"tools": {}},
            "instructions": INSTRUCTIONS,
        }))),
        "tools/list" => {
            if params.get("cursor").is_some_and(|cursor| !cursor.is_null()) {
                return Err(Problem::new(INVALID_PARAMS, "Unknown cursor"));
            }
            let tools: Vec<_> = kernel.commands().map(tool).collect();
            Ok(complete(json!({"tools": tools})))
        }
        "tools/call" => {
            let (body, is_error) = call(kernel, params, halved)?;
            let mut reply = format!("{{\"isError\":{is_error}").into_bytes();
            if modern {
                reply.extend_from_slice(CALL_META.as_bytes());
            }
            reply.extend_from_slice(b",\"content\":[{\"type\":\"text\",\"text\":");
            write_string(&mut reply, &body);
            reply.extend_from_slice(b"}]");
            if !is_error {
                reply.extend_from_slice(b",\"structuredContent\":");
                reply.extend_from_slice(body.as_bytes());
            }
            reply.push(b'}');
            Ok(reply)
        }
        _ => Err(Problem::new(UNKNOWN_METHOD, "Method not found")),
    }
}

fn server_info() -> Json {
    json!({"name": "strfence", "version": env!("CARGO_PKG_VERSION")})
}

fn initialize(params: &Map<String, Json>) -> Json {
    let asked = params.get("protocolVersion").and_then(Json::as_str);
    let version = LEGACY
        .into_iter()
        .find(|&version| Some(version) == asked)
        .unwrap_or(LEGACY[0]);
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {}},
        "serverInfo": server_info(),
        "instructions": INSTRUCTIONS,
    })
}

fn check_meta(meta: Option<&Json>) -> Result<(), Problem> {
    let field = |key| meta.and_then(|meta| meta.get(key));
    let Some(Json::String(version)) = field(VERSION_KEY) else {
        let problem = format!("{VERSION_KEY} must be a string");
        return Err(Problem::new(INVALID_PARAMS, problem));
    };
    if version != MODERN {
        return Err(Problem {
            data: Some(json!({
                "supported": [MODERN, LEGACY[0], LEGACY[1]],
                "requested": version,
            })),
            ..Problem::new(UNSUPPORTED_VERSION, "Unsupported protocol version")
        });
    }
    if !field(CAPABILITIES_KEY).is_some_and(Json::is_object) {
        let problem = format!("{CAPABILITIES_KEY} must be an object");
        return Err(Problem::new(INVALID_PARAMS, problem));
    }
    Ok(())
}

fn tool(command: &dyn crate::Command) -> Json {
    let spec = command.spec();
    let mut tool = json!({
        "name": format!("{PREFIX}{}", spec.name),
        "description": spec.description,
        "inputSchema": spec.input_schema(),
        "outputSchema": spec.output_schema(),
    });
    if !command.is_external() {
        tool["annotations"] = json!({
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false,
        });
    }
    tool
}

/// Runs a tool. Returns its JSON, or a message that helps the model to correct the call.
fn call(
    kernel: &Kernel,
    mut params: Map<String, Json>,
    halved: bool,
) -> Result<(String, bool), Problem> {
    let Some(Json::String(name)) = params.remove("name") else {
        return Err(Problem::new(INVALID_PARAMS, "name must be a string"));
    };
    let command = name.strip_prefix(PREFIX).and_then(|name| kernel.find(name));
    let Some(command) = command else {
        let names = kernel
            .commands()
            .map(|command| format!("{PREFIX}{}", command.spec().name));
        let names = names.collect::<Vec<_>>().join(", ");
        let problem = format!("Unknown tool; there are {names}");
        return Err(Problem::new(INVALID_PARAMS, problem));
    };
    if halved {
        return Ok((lines::halved(), true));
    }
    let mut args = match params.remove("arguments") {
        None => Map::new(),
        Some(Json::Object(args)) => args,
        Some(_) => return Err(Problem::new(INVALID_PARAMS, "arguments must be an object")),
    };
    let Some(Json::String(text)) = args.remove("text") else {
        return Ok((
            "argument text is required and must be a string".into(),
            true,
        ));
    };
    match kernel.call(command, &text, args) {
        Ok(json) => Ok((json, false)),
        Err(failure) if failure.kind() == FailureKind::Internal => {
            Err(Problem::new(-32603, failure.to_string()))
        }
        Err(failure) => Ok((failure.to_string(), true)),
    }
}
