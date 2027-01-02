mod support;

use serde_json::{Value, json};
use support::{example, start, stdout, strfence};

fn exchange(mode: &[&str], lines: &[String]) -> Vec<Value> {
    let output = strfence(mode, &lines.join("\n"));
    stdout(&output)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn modern(id: u32, method: &str, params: Value) -> String {
    let mut params = params;
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

fn legacy(id: u32, method: &str, params: &Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

#[test]
fn modern_clients() {
    let clamp = json!({"name": "strfence_clamp", "arguments": {"text": "café!", "max_bytes": 4.0}});
    let answers = exchange(
        &["mcp"],
        &[
            modern(1, "server/discover", json!({})),
            modern(2, "tools/list", json!({})),
            modern(3, "tools/call", clamp),
        ],
    );
    assert_eq!(answers.len(), 3);
    for (answer, id) in answers.iter().zip(1..) {
        assert_eq!(answer["jsonrpc"], "2.0");
        assert_eq!(answer["id"], id);
        assert_eq!(answer["result"]["resultType"], "complete");
        let info = &answer["result"]["_meta"]["io.modelcontextprotocol/serverInfo"];
        assert_eq!(info["name"], "strfence");
        assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    }
    let discovered = &answers[0]["result"];
    assert_eq!(discovered["supportedVersions"], json!(["2026-07-28"]));
    assert_eq!(discovered["capabilities"], json!({"tools": {}}));
    for cached in &answers[..2] {
        assert!(cached["result"]["ttlMs"].is_u64());
        assert_eq!(cached["result"]["cacheScope"], "public");
    }
    let tools = answers[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|tool| &tool["name"]).collect();
    assert_eq!(
        names,
        [
            "strfence_clamp",
            "strfence_chunk",
            "strfence_code_blocks",
            "strfence_measure",
            "strfence_inspect"
        ]
    );
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["required"][0], "text");
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }
    let result = &answers[2]["result"];
    let expected = json!({"text": "caf", "truncated": true, "original_bytes": 6});
    assert_eq!(result["structuredContent"], expected);
    assert_eq!(result["isError"], false);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), expected);
}

#[test]
fn clients_that_start_with_a_handshake() {
    for (asked, agreed) in [
        ("2025-06-18", "2025-06-18"),
        ("2025-11-25", "2025-11-25"),
        ("2024-01-01", "2025-11-25"),
    ] {
        let hello = json!({"protocolVersion": asked, "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}});
        let call = json!({"name": "strfence_measure", "arguments": {"text": "é"}});
        let answers = exchange(
            &["mcp"],
            &[
                legacy(1, "initialize", &hello),
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
                legacy(2, "ping", &json!({})),
                legacy(3, "tools/list", &json!({})),
                legacy(4, "tools/call", &call),
            ],
        );
        assert_eq!(answers.len(), 4);
        assert_eq!(answers[0]["result"]["protocolVersion"], agreed);
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "strfence");
        assert_eq!(answers[1]["result"], json!({}));
        assert!(answers[2]["result"].get("resultType").is_none());
        assert_eq!(answers[3]["result"]["structuredContent"]["bytes"], 2);
    }
}

#[test]
fn bad_messages_get_the_right_error_and_do_not_stop_the_server() {
    let mut old = modern(7, "tools/list", json!({}));
    old = old.replace("2026-07-28", "1900-01-01");
    let no_capabilities = modern(8, "tools/list", json!({})).replace("clientCapabilities", "x");
    let answers = exchange(
        &["mcp"],
        &[
            "{".into(),
            "[]".into(),
            r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#.into(),
            r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#.into(),
            r#"{"id":4,"method":"ping"}"#.into(),
            r#"{"jsonrpc":"2.0","id":5}"#.into(),
            r#"{"jsonrpc":"2.0","id":5,"result":{}}"#.into(),
            legacy(6, "tools/list", &json!({})),
            old,
            no_capabilities,
            modern(9, "nope", json!({})),
            modern(10, "tools/call", json!({"name": "clamp"})),
            modern(11, "tools/list", json!({"cursor": "x"})),
            modern(
                12,
                "tools/call",
                json!({"name": "strfence_clamp", "arguments": []}),
            ),
            modern(13, "tools/list", json!({})),
        ],
    );
    let seen: Vec<_> = answers
        .iter()
        .map(|a| (a["id"].as_i64(), a["error"]["code"].as_i64()))
        .collect();
    assert_eq!(
        seen,
        [
            (None, Some(-32700)),
            (None, Some(-32600)),
            (None, Some(-32600)),
            (None, Some(-32600)),
            (Some(4), Some(-32600)),
            (Some(5), Some(-32600)),
            (Some(6), Some(-32602)),
            (Some(7), Some(-32022)),
            (Some(8), Some(-32602)),
            (Some(9), Some(-32601)),
            (Some(10), Some(-32602)),
            (Some(11), Some(-32602)),
            (Some(12), Some(-32602)),
            (Some(13), None),
        ]
    );
    assert_eq!(
        answers[7]["error"]["data"],
        json!({
            "supported": ["2026-07-28", "2025-11-25", "2025-06-18"],
            "requested": "1900-01-01",
        })
    );
}

#[test]
fn mistakes_in_a_call_go_back_to_the_model() {
    for (arguments, message) in [
        (json!({"max_bytes": 1}), "text is required"),
        (json!({"text": "x"}), "exactly one of"),
        (json!({"text": "x", "max_bytes": "4"}), "whole number"),
        (json!({"text": "x", "max_bytes": -1}), "whole number"),
        (json!({"text": "x", "max_bytes": 1.5}), "whole number"),
        (
            json!({"text": "x", "limit": 4}),
            "besides the text it takes max_bytes",
        ),
    ] {
        let call = json!({"name": "strfence_clamp", "arguments": arguments});
        let answers = exchange(&["mcp"], &[modern(1, "tools/call", call)]);
        let result = &answers[0]["result"];
        assert_eq!(result["isError"], true);
        assert!(result.get("structuredContent").is_none());
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(message), "{text}");
    }
}

#[test]
fn plugin_programs_make_no_promises_in_hints() {
    let mut command = std::process::Command::new(support::PROGRAM);
    command.arg("--plugin").arg(example("misbehave")).arg("mcp");
    let output = start(&mut command, modern(1, "tools/list", json!({})).as_bytes());
    let answer: Value = serde_json::from_str(stdout(&output)).unwrap();
    let tool = answer["result"]["tools"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(tool["name"], "strfence_obey");
    assert!(tool.get("annotations").is_none());
}

#[test]
fn batch_answers_every_line_in_order() {
    let answers = exchange(
        &["batch"],
        &[
            r#"{"id":"a","command":"clamp","text":"abc","args":{"max_bytes":1}}"#.into(),
            String::new(),
            "nonsense".into(),
            r#"{"id":2,"command":"nope","text":""}"#.into(),
            r#"{"id":3,"command":"measure"}"#.into(),
            r#"{"id":4,"command":"measure","text":"","extra":1}"#.into(),
            r#"{"id":5,"command":"measure","text":1}"#.into(),
            r#"{"command":"measure","text":"a"}"#.into(),
        ],
    );
    let seen: Vec<_> = answers
        .iter()
        .map(|a| (&a["id"], a["ok"] == true))
        .collect();
    let null = Value::Null;
    assert_eq!(
        seen,
        [
            (&json!("a"), true),
            (&null, false),
            (&json!(2), false),
            (&json!(3), false),
            (&json!(4), false),
            (&json!(5), false),
            (&null, true),
        ]
    );
}

#[test]
fn limits_hold_and_the_next_request_still_works() {
    let long = format!(
        r#"{{"id":1,"command":"measure","text":"{}"}}"#,
        "a".repeat(200_000)
    );
    let over = format!(
        r#"{{"id":2,"command":"measure","text":"{}"}}"#,
        "a".repeat(11)
    );
    let fits = format!(
        r#"{{"id":3,"command":"measure","text":"{}"}}"#,
        "a".repeat(10)
    );
    let answers = exchange(&["--max-input=10", "batch"], &[long, over, fits]);
    for (answer, id) in answers.iter().zip(1..=2) {
        assert_eq!(answer["id"], id);
        assert_eq!(answer["error"]["kind"], "limit");
    }
    assert_eq!(answers[2]["ok"], true);
    let call = json!({"name": "strfence_measure", "arguments": {"text": "a".repeat(200_000)}});
    let answers = exchange(&["--max-input=10", "mcp"], &[modern(4, "tools/call", call)]);
    assert_eq!(answers[0]["id"], 4);
    assert_eq!(answers[0]["result"]["isError"], true);
}

#[test]
fn a_request_in_odd_bytes_still_gets_its_answer() {
    let run = |input: &[u8]| {
        let mut command = std::process::Command::new(support::PROGRAM);
        let output = start(command.arg("batch"), input);
        serde_json::from_str::<Value>(stdout(&output)).unwrap()
    };
    // A byte order mark at the start of a file is not part of the request.
    let marked = "\u{FEFF}{\"id\":1,\"command\":\"measure\",\"text\":\"\"}";
    assert_eq!(run(marked.as_bytes())["ok"], true);
    let cut = run(b"{\"id\":2,\"command\":\"measure\",\"text\":\"caf\xc3\"}");
    assert_eq!(cut["id"], 2);
    let message = cut["error"]["message"].as_str().unwrap();
    assert!(message.contains("not valid UTF-8"), "{message}");
}

#[test]
fn a_request_is_answered_before_the_input_ends() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let mut child = Command::new(support::PROGRAM)
        .arg("batch")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    for id in 0..3 {
        writeln!(input, r#"{{"id":{id},"command":"measure","text":""}}"#).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert!(line.starts_with(&format!("{{\"id\":{id},\"ok\":true")));
    }
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn half_characters_get_an_answer_with_their_id() {
    let call = json!({"name": "strfence_measure", "arguments": {"text": "CUT"}});
    for (cut, valid) in [
        (r"\ud83d", false),
        (r"a\uDE00\ud83d\ude00", false),
        (r"\ud83d\ud83d\ude00", false),
        (r"\ud83d\ude00", true),
        (r"\\ud83d", true),
    ] {
        let answers = exchange(
            &["mcp"],
            &[modern(7, "tools/call", call.clone()).replace("CUT", cut)],
        );
        assert_eq!(answers[0]["id"], 7, "{cut}");
        assert_eq!(answers[0]["result"]["isError"], !valid, "{cut}");
        let request = format!(r#"{{"id":5,"command":"measure","text":"{cut}"}}"#);
        let answers = exchange(&["batch"], &[request]);
        assert_eq!(answers[0]["id"], 5, "{cut}");
        assert_eq!(answers[0]["ok"], valid, "{cut}");
        if !valid {
            let message = answers[0]["error"]["message"].as_str().unwrap();
            assert!(message.contains("half of a character"), "{message}");
        }
    }
    let answers = exchange(
        &["batch"],
        &[r#"{"id":"\ud83d","command":"measure"}"#.into()],
    );
    assert_eq!(answers[0]["id"], Value::Null);
    let request = modern(7, "ping", json!({})).replace(":7", r#":"\ud83d""#);
    let answers = exchange(&["mcp"], &[request]);
    assert!(answers[0].get("id").is_none());
    assert_eq!(answers[0]["error"]["code"], -32600);
}

#[test]
fn unknown_tools_are_told_the_names() {
    let call = json!({"name": "strfence_code-blocks", "arguments": {"text": ""}});
    let answers = exchange(&["mcp"], &[modern(1, "tools/call", call)]);
    let message = answers[0]["error"]["message"].as_str().unwrap();
    assert!(message.contains("strfence_code_blocks"), "{message}");
}

#[test]
fn details_of_the_protocol() {
    let hello = json!({"protocolVersion": "2025-11-25", "capabilities": {}});
    let answers = exchange(
        &["mcp"],
        &[
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#.into(),
            r#"{"jsonrpc":"2.0","id":1,"error":{}}"#.into(),
            // Only the older protocols have a ping, and allow it before the handshake.
            r#"{"jsonrpc":"2.0","id":0,"method":"ping"}"#.into(),
            modern(1, "ping", json!({})),
            modern(2, "tools/list", json!({"cursor": null})),
            modern(3, "tools/list", json!({})).replace(
                "\"io.modelcontextprotocol/clientCapabilities\":{}",
                "\"io.modelcontextprotocol/clientCapabilities\":1",
            ),
            legacy(4, "initialize", &hello),
            legacy(5, "server/discover", &json!({})),
            r#"{"jsonrpc":"2.0","id":-6,"method":"ping"}"#.into(),
            legacy(7, "ping", &json!([])),
        ],
    );
    let seen: Vec<_> = answers
        .iter()
        .map(|a| (a["id"].as_i64(), a["error"]["code"].as_i64()))
        .collect();
    assert_eq!(
        seen,
        [
            (Some(0), None),
            (Some(1), Some(-32601)),
            (Some(2), None),
            (Some(3), Some(-32602)),
            (Some(4), None),
            (Some(5), Some(-32601)),
            (Some(-6), None),
            (Some(7), Some(-32602)),
        ]
    );
}

#[test]
fn tools_carry_their_full_description() {
    let answers = exchange(&["mcp"], &[modern(1, "tools/list", json!({}))]);
    let tool = &answers[0]["result"]["tools"][3];
    assert_eq!(tool["name"], "strfence_measure");
    assert!(tool["description"].as_str().unwrap().len() > 20);
    assert_eq!(
        tool["inputSchema"],
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "The text to work on."},
            },
            "required": ["text"],
            "additionalProperties": false,
        })
    );
    assert_eq!(tool["outputSchema"]["type"], "object");
    assert_eq!(
        tool["outputSchema"]["properties"]["bytes"]["type"],
        "integer"
    );
    assert_eq!(tool["annotations"]["destructiveHint"], false);
}

#[test]
fn a_crashed_tool_is_a_protocol_error() {
    let mut command = std::process::Command::new(support::PROGRAM);
    command.arg("--plugin").arg(example("misbehave")).arg("mcp");
    let call = json!({"name": "strfence_obey", "arguments": {"text": "exit"}});
    let output = start(&mut command, modern(1, "tools/call", call).as_bytes());
    let answer: Value = serde_json::from_str(stdout(&output)).unwrap();
    assert_eq!(answer["error"]["code"], -32603);
}

#[test]
fn a_fully_escaped_text_of_the_largest_size_is_accepted() {
    let request = format!(
        r#"{{"command":"measure","text":"{}"}}"#,
        "\\u0000".repeat(100_000)
    );
    let answers = exchange(&["--max-input=100000", "batch"], &[request]);
    assert_eq!(answers[0]["result"]["bytes"], 100_000);
}
