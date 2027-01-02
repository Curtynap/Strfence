mod support;

use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::{PROGRAM, example, fails, start, stdout};

fn run(mode: &str, args: &[&str], input: &str) -> std::process::Output {
    let mut command = Command::new(PROGRAM);
    command.env("MISBEHAVE", mode);
    command.arg("--plugin").arg(example("misbehave")).args(args);
    start(&mut command, input.as_bytes())
}

#[test]
fn a_good_program_is_an_equal_command() {
    assert_eq!(stdout(&run("", &["obey", "--size=7"], "x")), "1\nsize: 7\n");
    assert!(stdout(&run("", &["help", "obey"], "")).contains("--size NUMBER  (default 3)"));
    fails(&run("", &["obey", "--size=10"], "x"), 2, "from 0 to 9");
    fails(&run("", &["obey"], "error"), 2, "try again");
}

#[test]
fn a_bad_description_is_refused_at_the_start() {
    for (mode, message) in [
        ("unknown-key", "unknown key \"color\""),
        ("bad-name", "lowercase"),
        ("taken-name", "registered twice"),
        ("reserved-name", "reserved"),
        ("no-examples", "at least one example"),
        ("interface", "does not support interface 1"),
        ("exit", "the plugin stopped"),
        ("no-commands", "lists no commands"),
        ("text-for-count", "argument \"size\" is wrong"),
        ("early", "exactly one line"),
        ("arg-key", "an argument has an unknown key"),
        ("list-key", "the list has an unknown key"),
        ("field-key", "a field has an unknown key"),
        ("example-key", "an example has an unknown key"),
        ("required-default", "cannot have a default"),
        ("no-result", "needs a result"),
        ("esc-description", "without control characters"),
        // Right after the program's path, which ends in `.exe` on Windows.
        ("start-error", "\": the model is missing"),
    ] {
        fails(&run(mode, &["list"], ""), 1, message);
    }
    let mut missing = Command::new(PROGRAM);
    missing.args(["--plugin", "no-such-program", "list"]);
    fails(&start(&mut missing, b""), 1, "cannot start plugin");
}

#[test]
fn a_bad_answer_is_an_error_and_later_calls_still_work() {
    let texts = [
        "extra field",
        "missing field",
        "wrong type",
        "null",
        "both",
        "long error",
        "control error",
        "empty error",
        "extra key",
        "error and key",
        "half character",
        "fine",
    ];
    let requests = texts.map(|text| json!({"command": "obey", "text": text}).to_string());
    let requests = requests.join("\n");
    let output = run("", &["batch"], &requests);
    let answers: Vec<Value> = stdout(&output)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(answers.len(), texts.len());
    for (text, answer) in texts.iter().zip(&answers) {
        if *text == "fine" {
            assert_eq!(answer["result"], json!({"items": [{"n": 1}], "size": 3}));
        } else {
            assert_eq!(answer["error"]["kind"], "contract", "{text}");
        }
    }
}

#[test]
fn a_program_that_stops_or_loses_its_place_is_not_used_again() {
    for bad in ["exit", "wrong id"] {
        let requests = format!(
            "{}\n{}\n{}\n",
            json!({"command": "obey", "text": bad}),
            json!({"command": "obey", "text": "fine"}),
            json!({"command": "clamp", "text": "ab", "args": {"max_bytes": 1}}),
        );
        let output = run("", &["batch"], &requests);
        let ok: Vec<_> = stdout(&output)
            .lines()
            .map(|line| line.contains("\"ok\":true"))
            .collect();
        assert_eq!(ok, [false, false, true], "{bad}");
    }
}

#[test]
fn a_late_line_is_never_the_answer_to_the_next_request() {
    for late in ["late copy", "late guess"] {
        let requests = [late, "fine"].map(|text| json!({"command": "obey", "text": text}));
        let output = run("", &["batch"], &requests.map(|r| r.to_string()).join("\n"));
        let (first, second) = stdout(&output).split_once('\n').unwrap();
        assert!(first.contains("\"ok\":true"), "{late}: {first}");
        assert!(second.contains("\"kind\":\"contract\""), "{late}: {second}");
    }
}

#[test]
fn a_program_can_finish_its_work() {
    let output = run("tidy", &["obey"], "x");
    assert_eq!(stdout(&output), "1\nsize: 3\n");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "cleaned up\n");
}

#[test]
fn a_plugin_is_a_path_that_is_not_looked_for() {
    let program = example("misbehave");
    let mut command = Command::new(PROGRAM);
    command.current_dir(program.parent().unwrap());
    command.arg("--plugin").arg(program.file_name().unwrap());
    assert_eq!(stdout(&start(command.arg("obey"), b"x")), "1\nsize: 3\n");
}

#[test]
fn a_program_that_hangs_is_stopped() {
    let started = Instant::now();
    fails(&run("", &["obey"], "hang"), 1, "took longer");
    assert!(started.elapsed() < Duration::from_secs(25));
}

/// Sends all requests at once and checks that the first two answers come before the third
/// call, which hangs. Then waits for the end, so that no process is left running.
fn two_answers_come_early(mode: &str, requests: [Value; 3]) {
    use std::io::{BufRead, BufReader, Write};

    let mut child = Command::new(PROGRAM)
        .arg("--plugin")
        .arg(example("misbehave"))
        .arg(mode)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let requests = requests.map(|request| request.to_string()).join("\n") + "\n";
    let begin = Instant::now();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(requests.as_bytes()).unwrap();
    drop(stdin);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert_eq!(lines.by_ref().take(2).count(), 2);
    let early = begin.elapsed();
    assert_eq!(lines.count(), 1);
    assert!(child.wait().unwrap().success());
    assert!(early < Duration::from_secs(5), "{mode}: {early:?}");
}

#[test]
fn a_finished_answer_does_not_wait_for_a_slow_program_in_mcp() {
    let call = |id, name, text| {
        let params = json!({"name": name, "arguments": {"text": text}});
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params})
    };
    let hello = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}});
    let (fast, slow) = (
        call(1, "strfence_measure", "a"),
        call(2, "strfence_obey", "hang"),
    );
    two_answers_come_early("mcp", [hello, fast, slow]);
}

#[test]
fn a_finished_answer_does_not_wait_for_a_slow_program_in_batch() {
    let fast = json!({"command": "measure", "text": "a"});
    let slow = json!({"command": "obey", "text": "hang"});
    two_answers_come_early("batch", [fast.clone(), fast, slow]);
}

#[test]
fn listed_examples_are_valid_calls() {
    let listed = run("", &["list", "--json"], "");
    let listed: Value = serde_json::from_str(stdout(&listed)).unwrap();
    for command in listed["commands"].as_array().unwrap() {
        for example in command["examples"].as_array().unwrap() {
            let request = json!({
                "command": command["name"], "text": example["text"], "args": example["args"],
            });
            let output = run("", &["batch"], &request.to_string());
            let answer: Value = serde_json::from_str(stdout(&output)).unwrap();
            assert_eq!(answer["result"], example["result"], "{request}");
        }
    }
}

#[test]
fn examples_from_a_program_are_checked() {
    assert_eq!(stdout(&run("", &["check"], "")), "All 6 commands passed\n");
    assert_eq!(
        stdout(&run("no-example-args", &["check"], "")),
        "All 6 commands passed\n"
    );
    fails(&run("wrong-example", &["check"], ""), 1, "\"size\":4}");
    let message = "with the text \"\\0\", the plugin stopped";
    fails(&run("fragile", &["check"], ""), 1, message);
    let message = "does not end within a second after its input";
    fails(&run("ignore-end", &["check"], ""), 1, message);
}

#[test]
fn help_shows_no_raw_control_characters() {
    let help = run("esc-default", &["help", "obey"], "");
    assert!(stdout(&help).contains(r"(default \u{1b}[2J\n)"));
}

#[test]
fn a_large_answer_from_a_program_arrives_whole() {
    let shown = run("", &["obey", "--json"], "many");
    assert_eq!(stdout(&shown).matches("{\"n\":1}").count(), 50_000);
}
