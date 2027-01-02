//! A plugin program for the tests. Its command does what the text says, mostly badly.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() {
    let mode = std::env::var("MISBEHAVE").unwrap_or_default();
    for line in std::io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let id = &request["id"];
        let answer = if request["describe"] == true {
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
            let mut interface = 1;
            match mode.as_str() {
                "unknown-key" => command["color"] = json!("red"),
                "bad-name" => command["name"] = json!("Bad Name"),
                "taken-name" => command["name"] = json!("clamp"),
                "reserved-name" => command["name"] = json!("mcp"),
                "no-examples" => command["examples"] = json!([]),
                "interface" => interface = 2,
                "arg-key" => command["args"][0]["color"] = json!(1),
                "list-key" => command["list"]["color"] = json!(1),
                "field-key" => command["fields"][0]["color"] = json!(1),
                "example-key" => command["examples"][0]["color"] = json!(1),
                "required-default" => command["args"][0]["required"] = json!(true),
                "no-result" => drop(
                    command["examples"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("result"),
                ),
                "no-example-args" => drop(
                    command["examples"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("args"),
                ),
                "wrong-example" => command["examples"][0]["args"] = json!({"size": 4}),
                "exit" => return,
                "text-for-count" => command["examples"][0]["args"] = json!({"size": "3"}),
                "no-commands" => {
                    println!("{}", json!({"id": id, "interface": 1, "commands": []}));
                    continue;
                }
                "early" => {
                    let both = [
                        json!({"id": id, "interface": 1, "commands": [command]}),
                        json!({"id": 1, "result": {"items": [], "size": 3}}),
                    ];
                    let both = format!("{}\n{}\n", both[0], both[1]);
                    std::io::stdout().write_all(both.as_bytes()).unwrap();
                    continue;
                }
                _ => {}
            }
            json!({"id": id, "interface": interface, "commands": [command]})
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
}
