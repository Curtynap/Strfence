//! A plugin program for the tests. Its command does what the text says, mostly badly.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

/// Describes the command, with the mistake that `mode` names.
fn describe(mode: &str) -> Value {
    let mut command = json!({
        "name": "obey",
        "summary": "Do what the text says.",
        "description": "For tests.",
        "args": [{"name": "size", "type": "count", "min": 0, "max": 9, "default": 3, "help": "A size."}],
        "list": {"name": "items", "help": "Items.", "fields": [
            {"name": "n", "type": "count", "help": "A number."}]},
        "fields": [{"name": "size", "type": "count", "help": "The size.", "optional": true}],
        "examples": [{"text": "", "args": {}, "result": {"items": [{"n": 1}], "size": 3}}],
    });
    let example = &mut command["examples"][0];
    match mode {
        "no-result" => drop(example.as_object_mut().unwrap().remove("result")),
        "no-example-args" => drop(example.as_object_mut().unwrap().remove("args")),
        "example-key" => example["color"] = json!(1),
        "wrong-example" => example["args"] = json!({"size": 4}),
        "text-for-count" => example["args"] = json!({"size": "3"}),
        "unknown-key" => command["color"] = json!("red"),
        "bad-name" => command["name"] = json!("Bad Name"),
        "taken-name" => command["name"] = json!("clamp"),
        "reserved-name" => command["name"] = json!("mcp"),
        "no-examples" => command["examples"] = json!([]),
        "arg-key" => command["args"][0]["color"] = json!(1),
        "list-key" => command["list"]["color"] = json!(1),
        "field-key" => command["fields"][0]["color"] = json!(1),
        "required-default" => command["args"][0]["required"] = json!(true),
        "esc-description" => command["description"] = json!("\u{1b}[31mred"),
        "esc-default" => {
            command["args"][0] = json!({"name": "size", "type": "text", "max_bytes": 9, "default": "\u{1b}[2J\n", "help": "A size."});
        }
        _ => {}
    }
    command
}

fn main() {
    let mode = std::env::var("MISBEHAVE").unwrap_or_default();
    let mut late = None;
    for line in std::io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let id = &request["id"];
        if let Some(line) = late.take() {
            println!("{line}");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let answer = if request["describe"] == true {
            let command = describe(&mode);
            match mode.as_str() {
                "exit" => return,
                "start-error" => json!({"id": id, "error": "the model is missing"}),
                "no-commands" => json!({"id": id, "interface": 1, "commands": []}),
                "interface" => json!({"id": id, "interface": 2, "commands": [command]}),
                "early" => {
                    let both = [
                        json!({"id": id, "interface": 1, "commands": [command]}),
                        json!({"id": 1, "result": {"items": [], "size": 3}}),
                    ];
                    let both = format!("{}\n{}\n", both[0], both[1]);
                    std::io::stdout().write_all(both.as_bytes()).unwrap();
                    continue;
                }
                _ => json!({"id": id, "interface": 1, "commands": [command]}),
            }
        } else {
            let good = json!({"items": [{"n": 1}], "size": request["args"]["size"]});
            match request["text"].as_str().unwrap() {
                "error" => json!({"id": id, "error": "try again"}),
                "extra field" => json!({"id": id, "result": {"items": [], "size": 1, "x": 1}}),
                "missing field" => json!({"id": id, "result": {"items": []}}),
                "wrong type" => json!({"id": id, "result": {"items": [{"n": "1"}], "size": 1}}),
                "null" => json!({"id": id, "result": {"items": [{"n": null}], "size": null}}),
                "both" => json!({"id": id, "result": good, "error": "no"}),
                "long error" => json!({"id": id, "error": "e".repeat(1001)}),
                "control error" => json!({"id": id, "error": "\u{1b}[2J"}),
                "empty error" => json!({"id": id, "error": ""}),
                "not JSON" => "oops".into(),
                "extra key" => json!({"id": id, "result": good, "x": 1}),
                "error and key" => json!({"id": id, "error": "no", "x": 1}),
                "many" => {
                    json!({"id": id, "result": {"items": vec![json!({"n": 1}); 50_000], "size": 1}})
                }
                "wrong id" => json!({"id": 99, "result": good}),
                "late copy" => {
                    late = Some(json!({"id": id, "result": good}));
                    json!({"id": id, "result": good})
                }
                "late guess" => {
                    late = Some(json!({"id": id.as_u64().unwrap() + 1, "result": good}));
                    json!({"id": id, "result": good})
                }
                "half character" => {
                    println!(r#"{{"id":{id},"error":"cut \ud83d"}}"#);
                    continue;
                }
                "\0" if mode == "fragile" => return,
                "exit" => return,
                "hang" => loop {
                    std::thread::park();
                },
                _ => json!({"id": id, "result": good}),
            }
        };
        println!("{answer}");
        std::io::stdout().flush().unwrap();
    }
    match mode.as_str() {
        "tidy" => eprintln!("cleaned up"),
        "ignore-end" => loop {
            std::thread::park();
        },
        _ => {}
    }
}
