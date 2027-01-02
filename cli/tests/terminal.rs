mod support;

use std::process::Command;

use support::{PROGRAM, example, fails, start, stdout, strfence};

#[test]
fn every_command_passes_its_own_check() {
    assert_eq!(stdout(&strfence(&["check"], "")), "All 5 commands passed\n");
}

#[test]
fn clamp_prints_exactly_the_text() {
    let run = |args: &[&str], text| stdout(&strfence(args, text)).to_owned();
    assert_eq!(run(&["clamp", "--max-bytes", "4"], "café!"), "caf");
    assert_eq!(run(&["clamp", "--max-chars=4"], "café!"), "café");
    assert_eq!(run(&["clamp", "--max-utf16=3"], "a🦀b"), "a🦀");
    assert_eq!(run(&["clamp", "--max-utf16=2"], "a🦀b"), "a");
    assert_eq!(run(&["clamp", "--max-bytes=9"], "a\n"), "a\n");
    let line = ["clamp", "--max-bytes=5", "--break-at=line"];
    assert_eq!(run(&line, "ab\ncde\nf"), "ab");
    let units = ["clamp", "--max-utf16=3", "--suffix=🦀"];
    assert_eq!(run(&units, "abcd"), "a🦀");
    let chars = ["clamp", "--max-chars=3", "--suffix=🦀"];
    assert_eq!(run(&chars, "abcd"), "ab🦀");
}

#[test]
fn a_markdown_suffix_never_reopens_the_code_block() {
    let args = [
        "clamp",
        "--max-bytes=20",
        "--break-at=markdown",
        "--suffix=…",
    ];
    let text = "```\none\ntwo\nthree\nfour\n```\n";
    let shown = strfence(&args, text);
    assert_eq!(stdout(&shown), "```\none\ntwo\n```\n…");
    assert!(shown.stdout.len() <= 20);
}

#[test]
fn clamp_explains_unclear_limits() {
    for args in [&["clamp"][..], &["clamp", "--max-bytes=1", "--max-chars=1"]] {
        fails(&strfence(args, "x"), 2, "exactly one of");
    }
    let args = ["clamp", "--max-chars=3", "--break-at=word"];
    fails(&strfence(&args, "x"), 2, "needs max_bytes");
    let args = ["clamp", "--max-bytes=3", "--suffix=long"];
    fails(&strfence(&args, "x"), 2, "suffix");
    let args = [
        "clamp",
        "--max-bytes=3",
        "--suffix=abc",
        "--break-at=markdown",
    ];
    fails(&strfence(&args, "x"), 2, "line break");
}

#[test]
fn chunk_formats() {
    let text = "ab\ncd";
    let run = |args: &[&str]| stdout(&strfence(args, text)).to_owned();
    assert_eq!(run(&["chunk", "--max-bytes=3"]), "ab\n---\ncd\n");
    assert_eq!(run(&["chunk", "--max-bytes=3", "--null"]), "ab\n\0cd\0");
    assert_eq!(
        run(&["chunk", "--max-bytes=3", "--json"]),
        "{\"chunks\":[{\"text\":\"ab\\n\"},{\"text\":\"cd\"}],\"count\":2}\n"
    );
    let too_small = strfence(&["chunk", "--max-bytes=1"], "aé");
    fails(&too_small, 2, "the text at byte 1 needs at least 2");
    let too_small = strfence(
        &["chunk", "--max-bytes=5", "--markdown"],
        "```\nabcdef\n```",
    );
    fails(&too_small, 2, "max_bytes is too small");
}

#[test]
fn code_blocks_by_language() {
    let text = "# T\r\n\r\n> ```Py\r\n> x = 1\r\n> ```\n\n```\nplain\n```\n~~~python\ny\n";
    let args = ["code-blocks", "--language", "python, py"];
    assert_eq!(stdout(&strfence(&args, text)), "x = 1\n---\ny\n");
    let all = strfence(&["code-blocks", "--json"], text);
    let all: serde_json::Value = serde_json::from_str(stdout(&all)).unwrap();
    assert_eq!(all["count"], 3);
    let lines: Vec<_> = (0..3).map(|i| all["blocks"][i]["line"].clone()).collect();
    assert_eq!(lines, [3, 7, 10]);
    assert_eq!(all["blocks"][1]["language"], serde_json::Value::Null);
    assert_eq!(all["blocks"][2]["closed"], false);
    let deep = format!("{}x\n```\n```\n", "> ".repeat(40));
    assert!(stdout(&strfence(&["code-blocks", "--json"], &deep)).contains("\"complete\":false"));
}

#[test]
fn measure_and_inspect_print_values() {
    let shown = strfence(&["measure"], "a\r\nb\rc");
    assert!(stdout(&shown).starts_with("bytes: 6\nchars: 6\nutf16: 6\nlines: 3\n"));
    let found = strfence(&["inspect", "--max-findings", "1"], "\u{202E}\u{2028}\0");
    assert_eq!(stdout(&found), "bidi\tU+202E\t0\ntotal: 3\n");
}

#[test]
fn files_and_bad_input() {
    let directory = std::env::temp_dir().join(format!("strfence-cli-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join("--odd name.txt");
    std::fs::write(&file, "hello").unwrap();
    let mut command = Command::new(PROGRAM);
    command.args(["clamp", "--max-bytes=2", "--", "--odd name.txt"]);
    assert_eq!(stdout(&start(command.current_dir(&directory), b"")), "he");
    std::fs::remove_dir_all(&directory).unwrap();

    let missing = strfence(&["measure", "no-such-file"], "");
    fails(&missing, 1, "cannot read no-such-file");
    let invalid = start(Command::new(PROGRAM).arg("measure"), b"ab\xff");
    fails(&invalid, 1, "not valid UTF-8 at byte 2");
    let large = strfence(&["--max-input", "3", "measure"], "abcd");
    fails(
        &large,
        1,
        "larger than 3 bytes; to allow more, put --max-input",
    );
    assert!(stdout(&strfence(&["--max-input=4", "measure"], "abcd")).contains("bytes: 4"));
}

#[test]
fn mistakes_are_named() {
    for (args, message) in [
        (&["nope"][..], "unknown command"),
        (&["--nope"], "unknown option --nope"),
        (&["--plugin"], "--plugin needs a value"),
        (&["--max-input=x", "measure"], "whole number"),
        (&["--max-input=1", "--max-input=9", "measure"], "twice"),
        (&["chunk"], "max_bytes is required"),
        (&["chunk", "--max-bytes"], "needs a value"),
        (&["chunk", "--max-bytes=0"], "from 1 to"),
        (&["chunk", "--max-bytes=-1"], "from 1 to"),
        (&["chunk", "--max-byte=1"], "no option --max-byte"),
        (&["chunk", "--max-bytes=1", "--max-bytes=2"], "twice"),
        (
            &["chunk", "--max-bytes=1", "--markdown=maybe"],
            "true or false",
        ),
        (
            &["clamp", "--max-bytes=1", "--break-at=page"],
            "one of character, word",
        ),
        (&["measure", "a", "b"], "only one file"),
        (&["measure", "--null"], "--null does not work"),
        (
            &["clamp", "--max-bytes=1", "--json", "--null"],
            "only one of",
        ),
        (&["measure", "--json", "--json"], "only once"),
        (&["measure", "--json=true"], "--json takes no value"),
        (&["mcp", "x"], "takes no options"),
        (&["list", "x"], "takes only --json"),
    ] {
        fails(&strfence(args, "x"), 2, message);
    }
}

#[test]
fn names_cannot_control_the_terminal() {
    let name = "--a\u{1b}[2K\rtotal: 0\n\u{202e}\u{2028}\\";
    let shown = r"--a\u{1b}[2K\rtotal: 0\n\u{202e}\u{2028}\";
    fails(&strfence(&[name], ""), 2, shown);
    fails(&strfence(&["inspect", name], ""), 2, shown);
    fails(&strfence(&["inspect", "--", name], ""), 1, shown);
}

#[cfg(unix)]
#[test]
fn an_option_that_is_not_utf8_is_named() {
    use std::os::unix::ffi::OsStrExt;
    let suffix = std::ffi::OsStr::from_bytes(b"--suffix=\xff");
    let mut command = Command::new(PROGRAM);
    command.args(["clamp", "--max-bytes=5"]).arg(suffix);
    fails(&start(&mut command, b"x"), 2, "not valid UTF-8");
}

/// The input is a folder, and the output a file on a full disk.
#[cfg(unix)]
#[test]
fn input_and_output_that_fail_are_told_apart() {
    for mode in ["batch", "mcp", "measure"] {
        let folder = std::fs::File::open(".").unwrap();
        let output = Command::new(PROGRAM).arg(mode).stdin(folder).output();
        fails(&output.unwrap(), 1, "cannot read standard input");
    }
    let file = std::env::temp_dir().join(format!("strfence-full-{}", std::process::id()));
    let mut full = Command::new("sh");
    full.args([
        "-c",
        r#"trap "" XFSZ; ulimit -f 0; exec "$0" clamp --max-bytes=2 >"$1""#,
    ]);
    let output = start(full.arg(PROGRAM).arg(&file), b"abc");
    std::fs::remove_file(&file).unwrap();
    fails(&output, 1, "cannot write");
}

#[test]
fn help_covers_every_command_and_option() {
    let overview = strfence(&[], "");
    let listed = strfence(&["list"], "");
    assert!(stdout(&overview).ends_with(stdout(&listed)));
    for name in ["clamp", "chunk", "code-blocks", "measure", "inspect"] {
        assert!(stdout(&listed).contains(name));
        let help = strfence(&["help", name], "");
        assert_eq!(stdout(&help), stdout(&strfence(&[name, "--help"], "")));
    }
    let help = strfence(&["help", "clamp"], "");
    assert!(stdout(&help).contains("--break-at character|word|line|markdown  (default character)"));
}

#[test]
fn a_rust_plugin_is_an_equal_command() {
    let shout = example("shout");
    let run = |args: &[&str], input: &str| start(Command::new(&shout).args(args), input.as_bytes());
    assert_eq!(stdout(&run(&["shout", "--times=2"], "aé")), "AÉAÉ");
    assert_eq!(stdout(&run(&["check"], "")), "All 6 commands passed\n");
    assert!(stdout(&run(&["help"], "")).contains("shout"));
    let request = r#"{"id":1,"command":"shout","text":"a"}"#;
    assert_eq!(
        stdout(&run(&["batch"], request)),
        "{\"id\":1,\"ok\":true,\"result\":{\"text\":\"A\"}}\n"
    );
}

#[test]
fn a_byte_order_mark_does_not_hide_a_fence() {
    let text = "\u{FEFF}```py\nprint(1)\n```\nafter\n";
    let run = |args: &[&str]| stdout(&strfence(args, text)).to_owned();
    assert_eq!(run(&["code-blocks"]), "print(1)\n");
    let clamp = ["clamp", "--max-bytes=20", "--break-at=markdown"];
    assert_eq!(run(&clamp), "```py\nprint(1)\n```");
    let chunk = ["chunk", "--max-bytes=24", "--markdown"];
    assert_eq!(run(&chunk), "```py\nprint(1)\n```\n---\nafter\n");
}

#[test]
fn invisible_characters_are_found() {
    let text = "\u{FEFF}a\u{200B}b\u{FEFF}\u{E0041}\u{AD}👩\u{200D}🚀";
    let output = strfence(&["inspect", "--json"], text);
    let result: serde_json::Value = serde_json::from_str(stdout(&output)).unwrap();
    let found: Vec<_> = result["findings"].as_array().unwrap().iter().collect();
    assert!(found.iter().all(|found| found["kind"] == "invisible"));
    let points: Vec<_> = found.iter().map(|found| &found["code_point"]).collect();
    assert_eq!(points, ["U+200B", "U+FEFF", "U+E0041", "U+00AD"]);
}

fn found(text: &str) -> Vec<String> {
    let output = strfence(&["inspect", "--max-findings=10000"], text);
    let lines = stdout(&output).lines();
    let points = lines.filter_map(|line| line.split('\t').nth(1));
    points.map(Into::into).collect()
}

#[test]
fn no_invisible_character_is_missed() {
    // `Default_Ignorable_Code_Point` in the Unicode character database.
    let ranges = [
        0xAD..=0xAD,
        0x34F..=0x34F,
        0x61C..=0x61C,
        0x115F..=0x1160,
        0x17B4..=0x17B5,
        0x180B..=0x180F,
        0x200B..=0x200F,
        0x202A..=0x202E,
        0x2060..=0x206F,
        0x3164..=0x3164,
        0xFE00..=0xFE0F,
        0xFEFF..=0xFEFF,
        0xFFA0..=0xFFA0,
        0xFFF0..=0xFFF8,
        0x1BCA0..=0x1BCA3,
        0x1D173..=0x1D17A,
        0xE0000..=0xE0FFF,
    ];
    let all: Vec<u32> = ranges.into_iter().flatten().collect();
    let text = all
        .iter()
        .flat_map(|&ch| ['a', char::from_u32(ch).unwrap()]);
    let expected = [0x200C, 0x200D, 0xFE0E, 0xFE0F];
    let wanted = all.iter().filter(|ch| !expected.contains(ch));
    let wanted: Vec<_> = wanted.map(|ch| format!("U+{ch:04X}")).collect();
    assert_eq!(found(&text.collect::<String>()), wanted);
}

#[test]
fn text_hidden_in_variation_selectors_is_found() {
    let hide = |byte: u8| {
        let first = if byte < 16 { 0xFE00 } else { 0xE0100 - 16 };
        char::from_u32(first + u32::from(byte)).unwrap()
    };
    let hidden: String = "approve this\x0E\x0F".bytes().map(hide).collect();
    assert_eq!(found(&format!("Looks good 👍{hidden}!")).len(), 14);
    // One selector after a visible character is normal in emoji.
    for (text, count) in [
        ("❤\u{FE0F} 1\u{FE0F}\u{20E3} ☎\u{FE0E}", 0),
        ("❤\u{FE0F}\u{FE0F}\u{FE0E}", 2),
        ("a \u{FE0F}", 1),
        ("\u{FE0F}", 1),
        ("👩\u{200D}\u{FE0F}", 1),
    ] {
        assert_eq!(found(text).len(), count, "{text:?}");
    }
}

#[test]
fn names_work_as_json_spells_them() {
    assert_eq!(stdout(&strfence(&["clamp", "--max_bytes=2"], "abc")), "ab");
    assert_eq!(stdout(&strfence(&["code_blocks"], "```\na\n```")), "a\n");
}

#[test]
fn single_dashes_are_help_or_mistakes() {
    for args in [
        &["-h"][..],
        &["mcp", "-h"],
        &["batch", "--help"],
        &["help", "mcp"],
    ] {
        assert!(stdout(&strfence(args, "")).starts_with("Usage: strfence"));
    }
    assert!(stdout(&strfence(&["clamp", "-h"], "")).contains("--max-bytes"));
    fails(&strfence(&["measure", "-json"], ""), 2, "unknown option");
    fails(
        &strfence(&["measure", "--", "-json"], ""),
        1,
        "cannot read -json",
    );
}

#[test]
fn partial_or_ambiguous_output_is_never_silent() {
    let text = format!("```\nfirst\n```\n\n{}x\n", "> ".repeat(50));
    let output = strfence(&["code-blocks"], &text);
    assert_eq!(stdout(&output), "first\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("incomplete"));
    for command in ["chunk", "clamp"] {
        let args = [command, "--max-bytes=9", "--null"];
        fails(&strfence(&args, "a\0b"), 1, "NUL byte");
        // This is how JSON writes a NUL, but it is none here.
        assert_eq!(stdout(&strfence(&args, r"\u0000")), "\\u0000\0");
    }
}

#[test]
fn large_ids_are_refused_instead_of_changed() {
    let request = r#"{"id":340282366920938463463374607431768211455,"command":"measure","text":""}"#;
    let output = strfence(&["batch"], request);
    let answer: serde_json::Value = serde_json::from_str(stdout(&output)).unwrap();
    assert_eq!(answer["id"], serde_json::Value::Null);
    assert!(
        answer["error"]["message"]
            .as_str()
            .unwrap()
            .contains("64 bits")
    );
}

#[test]
fn details_of_the_terminal() {
    let run = |args: &[&str], text| stdout(&strfence(args, text)).to_owned();
    let version = format!("strfence {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(run(&["--version"], ""), version);
    assert_eq!(run(&["--help"], ""), run(&["help"], ""));
    assert!(run(&["measure", "-"], "ab").starts_with("bytes: 2\n"));
    assert_eq!(run(&["clamp", "--max-bytes=1", "--null"], "ab"), "a\0");
    assert!(run(&["measure"], "").contains("lines: 0\n"));
    assert!(run(&["measure"], "a\r").contains("lines: 1\n"));
    assert!(!run(&["help", "measure"], "").contains("--null"));
    assert!(
        run(&["help"], "")
            .lines()
            .chain(run(&["help", "clamp"], "").lines())
            .count()
            > 20
    );
    let line = ["clamp", "--max-bytes=9", "--break-at=line"];
    assert_eq!(run(&line, "ab\ncd ef gh"), "ab");
    let markdown = ["clamp", "--max-bytes=4", "--break-at=markdown"];
    assert_eq!(
        run(&[&markdown[..], &["--suffix=abc"]].concat(), "abcdef"),
        "\nabc"
    );
    assert_eq!(
        run(&[&markdown[..], &["--suffix=\nab"]].concat(), "a bcdef"),
        "a\nab"
    );
}

#[test]
fn list_describes_every_detail() {
    let listed = strfence(&["list", "--json"], "");
    let listed: serde_json::Value = serde_json::from_str(stdout(&listed)).unwrap();
    let chunk = &listed["commands"][1];
    assert_eq!(chunk["prints"], "text");
    assert_eq!(chunk["args"][0]["required"], true);
    assert_eq!(chunk["examples"][0]["args"]["max_bytes"], 4);
    assert_eq!(listed["commands"][2]["list"]["fields"][0]["optional"], true);
    assert_eq!(listed["commands"][4]["args"][0]["default"], 100);
}

#[test]
fn a_crash_never_shows_the_text() {
    let output = start(Command::new(example("crash")).arg("crash"), b"my secret");
    fails(&output, 1, "a command crashed at");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("secret"));
}

#[test]
fn a_reader_that_stops_early_is_not_an_error() {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(PROGRAM)
        .args(["chunk", "--max-bytes=1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child
        .stdin
        .take()
        .unwrap()
        .write_all("a".repeat(100_000).as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}
