//! Every rule of the plugin interface, seen from a plugin.

use serde_json::{Map, Value as Json, json};
use strfence_cli::{
    Arg, ArgKind, Args, Command, Example, Failure, FailureKind, Field, FieldKind, Kernel, Limits,
    List, Need, Output, Spec, Value, check,
};

const TEXT: Field = Field {
    name: "text",
    help: "Text.",
    kind: FieldKind::Text,
    optional: false,
};
const COUNT: Field = Field {
    name: "n",
    help: "Number.",
    kind: FieldKind::Count,
    optional: true,
};
const ARG: Arg = Arg {
    name: "size",
    help: "A size.",
    kind: ArgKind::Count { min: 1, max: 5 },
    need: Need::Optional,
};
const GOOD: Spec = Spec {
    name: "good",
    summary: "A good command.",
    description: "For tests.",
    args: &[ARG],
    list: None,
    fields: &[TEXT, COUNT],
    prints: Some("text"),
    examples: &[Example {
        text: "a",
        args: &[("size", "2")],
        result: r#"{"text":"a","n":2}"#,
    }],
};

type Body = fn(&str, &Args, &mut Output) -> Result<(), Failure>;
struct Fake(&'static Spec, Body);

impl Command for Fake {
    fn spec(&self) -> &'static Spec {
        self.0
    }
    fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
        (self.1)(text, args, out)
    }
}

fn kernel(spec: Spec, body: Body, limits: Limits) -> Result<Kernel, String> {
    let spec = Box::leak(Box::new(spec));
    Kernel::new(vec![Box::new(Fake(spec, body))], limits)
}

fn good(text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
    out.finish(&[("text", text.into()), ("n", args.count("size")?.into())])
}

fn args(json: Json) -> Map<String, Json> {
    match json {
        Json::Object(args) => args,
        _ => unreachable!(),
    }
}

fn call(spec: Spec, body: Body) -> Result<String, Failure> {
    let kernel = kernel(spec, body, Limits::default()).unwrap();
    let command = kernel.find(spec.name).unwrap();
    kernel.call(command, "text", Map::new())
}

#[test]
fn a_good_command_works_and_passes_its_check() {
    let kernel = kernel(GOOD, good, Limits::default()).unwrap();
    assert_eq!(check(&kernel), [""; 0]);
    let command = kernel.find("good").unwrap();
    let result = kernel.call(command, "é\"", args(json!({"size": 5})));
    assert_eq!(result.unwrap(), r#"{"text":"é\"","n":5}"#);
    let result = kernel.call(command, "", args(json!({"size": null})));
    assert_eq!(result.unwrap(), r#"{"text":"","n":null}"#);
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_description_that_breaks_a_rule_is_refused() {
    const fn arg(name: &'static str, kind: ArgKind, need: Need) -> Arg {
        Arg {
            name,
            kind,
            need,
            ..ARG
        }
    }
    const COUNT_KIND: ArgKind = ArgKind::Count { min: 1, max: 5 };
    const WORDS: ArgKind = ArgKind::Choice(&["a", "b"]);
    macro_rules! args {
        ($($arg:expr),+) => { Spec { args: const { &[$($arg),+] }, ..GOOD } };
    }
    let long_summary: &'static str = Box::leak("a".repeat(101).into_boxed_str());
    let specs = [
        (Spec { name: "", ..GOOD }, "start with a letter"),
        (
            Spec {
                name: "Good",
                ..GOOD
            },
            "start with a letter",
        ),
        (
            Spec {
                name: "a-b",
                ..GOOD
            },
            "start with a letter",
        ),
        (Spec { name: "1a", ..GOOD }, "start with a letter"),
        (
            Spec {
                name: "abcdefghijklmnopqrstuvwxyzabcdefg",
                ..GOOD
            },
            "1 to 32",
        ),
        (
            Spec {
                name: "batch",
                ..GOOD
            },
            "reserved",
        ),
        (
            Spec {
                summary: " ",
                ..GOOD
            },
            "summary",
        ),
        (
            Spec {
                summary: "a\nb",
                ..GOOD
            },
            "summary",
        ),
        (
            Spec {
                summary: long_summary,
                ..GOOD
            },
            "summary",
        ),
        (
            Spec {
                description: "",
                ..GOOD
            },
            "description",
        ),
        (
            Spec {
                examples: &[],
                ..GOOD
            },
            "example",
        ),
        (
            Spec {
                fields: &[],
                prints: None,
                ..GOOD
            },
            "no fields",
        ),
        (
            Spec {
                fields: &[TEXT, TEXT],
                ..GOOD
            },
            "twice",
        ),
        (
            Spec {
                prints: Some("n"),
                ..GOOD
            },
            "prints",
        ),
        (
            Spec {
                prints: Some("x"),
                ..GOOD
            },
            "prints",
        ),
        (
            Spec {
                list: Some(List {
                    name: "items",
                    help: "Items.",
                    fields: &[],
                }),
                ..GOOD
            },
            "no fields",
        ),
        (
            Spec {
                list: Some(List {
                    name: "text",
                    help: "Items.",
                    fields: &[TEXT],
                }),
                ..GOOD
            },
            "twice",
        ),
        (args!(arg("text", COUNT_KIND, Need::Optional)), "reserved"),
        (args!(arg("json", COUNT_KIND, Need::Optional)), "reserved"),
        (
            args!(arg("A", COUNT_KIND, Need::Optional)),
            "start with a letter",
        ),
        (args!(ARG, ARG), "twice"),
        (args!(Arg { help: "", ..ARG }), "one line"),
        (
            args!(arg("x", ArgKind::Flag, Need::Required)),
            "a flag cannot",
        ),
        (
            args!(arg("x", COUNT_KIND, Need::DefaultCount(6))),
            "in order",
        ),
        (
            args!(arg("x", COUNT_KIND, Need::DefaultText("1"))),
            "in order",
        ),
        (
            args!(arg("x", ArgKind::Count { min: 2, max: 1 }, Need::Optional)),
            "in order",
        ),
        (
            args!(arg(
                "x",
                ArgKind::Count {
                    min: 0,
                    max: u64::MAX
                },
                Need::Optional
            )),
            "2^53 - 1",
        ),
        (
            args!(arg(
                "x",
                ArgKind::Text { max_bytes: 1 },
                Need::DefaultText("ab")
            )),
            "at most max_bytes",
        ),
        (
            args!(arg("x", ArgKind::Choice(&[]), Need::Optional)),
            "choices must",
        ),
        (
            args!(arg("x", WORDS, Need::DefaultText("c"))),
            "choices must",
        ),
        (
            args!(arg("x", WORDS, Need::DefaultCount(1))),
            "choices must",
        ),
        (
            args!(arg(
                "x",
                ArgKind::Text { max_bytes: 1 },
                Need::DefaultCount(1)
            )),
            "a default must be text",
        ),
        (
            args!(arg("x", ArgKind::Choice(&["a\nb"]), Need::Optional)),
            "choices must",
        ),
        (
            Spec {
                description: " ",
                ..GOOD
            },
            "description",
        ),
        (
            Spec {
                description: "a\u{1b}[2J",
                ..GOOD
            },
            "description",
        ),
        (
            Spec {
                fields: &[TEXT, Field { name: "N", ..COUNT }],
                ..GOOD
            },
            "field \"N\"",
        ),
        (
            Spec {
                fields: &[
                    TEXT,
                    Field {
                        help: "a\nb",
                        ..COUNT
                    },
                ],
                ..GOOD
            },
            "one line",
        ),
        (
            Spec {
                fields: &[Field {
                    optional: true,
                    ..TEXT
                }],
                ..GOOD
            },
            "prints",
        ),
        (
            Spec {
                list: Some(List {
                    name: "items",
                    help: "Items.",
                    fields: &[TEXT, TEXT],
                }),
                ..GOOD
            },
            "twice",
        ),
    ];
    for (spec, rule) in specs {
        let Err(problem) = kernel(spec, good, Limits::default()) else {
            panic!("accepted: {rule}");
        };
        assert!(
            problem.contains(rule),
            "{problem:?} should mention {rule:?}"
        );
    }
    let twice: Vec<Box<dyn Command>> =
        vec![Box::new(Fake(&GOOD, good)), Box::new(Fake(&GOOD, good))];
    assert!(Kernel::new(twice, Limits::default()).is_err());
}

#[test]
fn a_result_that_differs_from_the_description_never_gets_out() {
    const LISTED: Spec = Spec {
        list: Some(List {
            name: "items",
            help: "Items.",
            fields: &[COUNT],
        }),
        prints: None,
        ..GOOD
    };
    let bodies: [(Spec, Body); 13] = [
        (GOOD, |_, _, _| Ok(())),
        (GOOD, |_, _, out| out.finish(&[])),
        (GOOD, |_, _, out| out.finish(&[("text", "a".into())])),
        (GOOD, |_, _, out| {
            out.finish(&[("n", 1_u64.into()), ("text", "a".into())])
        }),
        (GOOD, |_, _, out| {
            out.finish(&[("text", 1_u64.into()), ("n", 1_u64.into())])
        }),
        (GOOD, |_, _, out| {
            out.finish(&[("text", Value::Missing), ("n", 1_u64.into())])
        }),
        (GOOD, |_, _, out| {
            out.finish(&[("text", "a".into()), ("n", u64::MAX.into())])
        }),
        (GOOD, |_, _, out| out.item(&[("n", 1_u64.into())])),
        (GOOD, |text, args, out| {
            good(text, args, out)?;
            good(text, args, out)
        }),
        (LISTED, |text, args, out| {
            good(text, args, out)?;
            out.item(&[("n", 1_u64.into())])
        }),
        (LISTED, |_, _, out| out.item(&[("m", 1_u64.into())])),
        (GOOD, |_, args, _| args.flag("size").map(drop)),
        (GOOD, |_, args, _| args.need_count("other").map(drop)),
    ];
    for (index, (spec, body)) in bodies.into_iter().enumerate() {
        let failure = call(spec, body).unwrap_err();
        assert_eq!(failure.kind(), FailureKind::Contract, "{index}: {failure}");
    }
    let too_large: Body = |_, _, out| out.finish(&[("text", "a".into()), ("n", u64::MAX.into())]);
    let message = call(GOOD, too_large).unwrap_err().to_string();
    assert!(message.contains("it must give field \"n\""), "{message}");
    assert!(message.contains("at most 9007199254740991"), "{message}");
}

#[test]
fn a_crash_ends_only_its_own_call() {
    let failure = call(GOOD, |_, _, _| panic!("boom")).unwrap_err();
    assert_eq!(failure.kind(), FailureKind::Internal);
    assert!(!failure.to_string().contains("boom"));
}

#[test]
fn sizes_are_limited() {
    let limits = Limits {
        max_input: 4,
        max_output: 30,
    };
    let kernel = kernel(
        GOOD,
        |text, _, out| out.finish(&[("text", (&text.repeat(4)).into()), ("n", Value::Missing)]),
        limits,
    )
    .unwrap();
    let command = kernel.find("good").unwrap();
    let kind = |text| kernel.call(command, text, Map::new()).map_err(|f| f.kind());
    assert!(kind("a").is_ok());
    assert_eq!(kind("aaaaa"), Err(FailureKind::Limit));
    // Short enough as text, and too long once escaped.
    assert_eq!(kind("\0"), Err(FailureKind::Limit));
}

#[test]
fn the_check_finds_bad_commands() {
    let problems = |spec, body| check(&kernel(spec, body, Limits::default()).unwrap());
    let wrong = Spec {
        examples: &[Example {
            text: "b",
            args: &[],
            result: r#"{"text":"a","n":null}"#,
        }],
        ..GOOD
    };
    assert!(problems(wrong, good)[0].contains("expected"));
    let bad_arg = Spec {
        examples: &[Example {
            text: "b",
            args: &[("size", "9")],
            result: "{}",
        }],
        ..GOOD
    };
    assert!(problems(bad_arg, good)[0].contains("from 1 to 5"));
    let fragile: Body = |text, args, out| {
        text.chars().next().unwrap();
        good(text, args, out)
    };
    assert!(problems(GOOD, fragile)[0].contains("with the text \"\""));
    let changing: Body = |text, args, out| {
        use std::sync::atomic::{AtomicU64, Ordering};
        static CALLS: AtomicU64 = AtomicU64::new(0);
        let call = CALLS.fetch_add(1, Ordering::Relaxed);
        if call == 0 {
            return good(text, args, out);
        }
        out.finish(&[("text", text.into()), ("n", call.into())])
    };
    assert!(problems(GOOD, changing)[0].contains("different results"));
}

#[test]
fn an_ignored_error_still_fails_the_call() {
    const LISTED: Spec = Spec {
        list: Some(List {
            name: "items",
            help: "Items.",
            fields: &[COUNT],
        }),
        fields: &[COUNT],
        prints: None,
        ..GOOD
    };
    let item: Body = |_, _, out| {
        for n in [1, u64::MAX, 3] {
            let _ = out.item(&[("n", n.into())]);
        }
        let _ = out.finish(&[("n", 3_u64.into())]);
        Ok(())
    };
    let finish: Body = |_, _, out| {
        let _ = out.finish(&[("n", u64::MAX.into())]);
        Ok(())
    };
    for body in [item, finish] {
        assert_eq!(
            call(LISTED, body).unwrap_err().kind(),
            FailureKind::Contract
        );
    }
    let too_long: Body = |text, _, out| {
        let _ = out.finish(&[("text", text.into()), ("n", 1_u64.into())]);
        Ok(())
    };
    let limits = Limits {
        max_output: 20,
        ..Limits::default()
    };
    let kernel = kernel(GOOD, too_long, limits).unwrap();
    let command = kernel.find("good").unwrap();
    let result = kernel.call(command, &"a".repeat(21), Map::new());
    assert_eq!(result.unwrap_err().kind(), FailureKind::Limit);
}

#[test]
fn only_the_checked_description_is_used() {
    struct Flip(std::sync::atomic::AtomicBool);
    impl Command for Flip {
        fn spec(&self) -> &'static Spec {
            const BAD: Spec = Spec {
                name: "BAD",
                ..GOOD
            };
            if self.0.swap(true, std::sync::atomic::Ordering::Relaxed) {
                &BAD
            } else {
                &GOOD
            }
        }
        fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
            good(text, args, out)
        }
    }
    let kernel = Kernel::new(vec![Box::new(Flip(false.into()))], Limits::default()).unwrap();
    assert!(kernel.find("good").is_some());
    assert!(
        kernel
            .commands()
            .all(|command| command.spec().name == "good")
    );
}

#[test]
fn a_panic_that_panics_again_ends_only_its_call() {
    struct Bomb;
    impl Drop for Bomb {
        fn drop(&mut self) {
            panic!("again");
        }
    }
    let failure = call(GOOD, |_, _, _| std::panic::panic_any(Bomb)).unwrap_err();
    assert_eq!(failure.kind(), FailureKind::Internal);
}

#[test]
fn messages_for_the_caller_are_one_short_line() {
    for (message, kind) in [
        ("say hi".to_owned(), FailureKind::Usage),
        ("e".repeat(1000), FailureKind::Usage),
        ("e".repeat(1001), FailureKind::Contract),
        (String::new(), FailureKind::Contract),
        ("a\u{1b}[2J".to_owned(), FailureKind::Contract),
    ] {
        static MESSAGE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        message.clone_into(&mut MESSAGE.lock().unwrap());
        let result = call(GOOD, |_, _, _| {
            Err(Failure::usage(&*MESSAGE.lock().unwrap()))
        });
        assert_eq!(result.unwrap_err().kind(), kind, "{message:?}");
    }
}

#[test]
fn every_reserved_name_is_refused() {
    for name in ["batch", "check", "help", "list", "mcp", "version"] {
        assert!(
            Spec { name, ..GOOD }
                .validate()
                .unwrap_err()
                .contains("reserved"),
            "{name}"
        );
    }
    let (name, summary): (&str, &str) = (
        Box::leak("a".repeat(32).into_boxed_str()),
        Box::leak("é".repeat(100).into_boxed_str()),
    );
    assert_eq!(
        Spec {
            name,
            summary,
            description: "One.\n\n\tTwo.",
            ..GOOD
        }
        .validate(),
        Ok(())
    );
}

#[test]
fn schemas_say_exactly_what_the_kernel_accepts() {
    const ALL: Spec = Spec {
        args: &[
            Arg {
                name: "on",
                kind: ArgKind::Flag,
                ..ARG
            },
            Arg {
                need: Need::Required,
                ..ARG
            },
            Arg {
                name: "n",
                need: Need::DefaultCount(3),
                ..ARG
            },
            Arg {
                name: "word",
                kind: ArgKind::Choice(&["utf-8", "A4"]),
                need: Need::DefaultText("A4"),
                ..ARG
            },
        ],
        list: Some(List {
            name: "items",
            help: "Items.",
            fields: &[COUNT],
        }),
        fields: &[TEXT],
        prints: None,
        ..GOOD
    };
    assert_eq!(ALL.validate(), Ok(()));
    assert_eq!(
        ALL.input_schema(),
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "The text to work on."},
                "on": {"type": "boolean", "default": false, "description": "A size."},
                "size": {"type": "integer", "minimum": 1, "maximum": 5, "description": "A size."},
                "n": {"type": "integer", "minimum": 1, "maximum": 5, "default": 3, "description": "A size."},
                "word": {"type": "string", "enum": ["utf-8", "A4"], "default": "A4", "description": "A size."},
            },
            "required": ["text", "size"],
            "additionalProperties": false,
        })
    );
    let item = json!({
        "type": "object",
        "properties": {"n": {"type": ["integer", "null"], "description": "Number."}},
        "required": ["n"],
        "additionalProperties": false,
    });
    assert_eq!(
        ALL.output_schema(),
        json!({
            "type": "object",
            "properties": {
                "items": {"type": "array", "description": "Items.", "items": item},
                "text": {"type": "string", "description": "Text."},
            },
            "required": ["items", "text"],
            "additionalProperties": false,
        })
    );
}

#[test]
fn a_result_may_be_only_a_list() {
    const ONLY: Spec = Spec {
        list: Some(List {
            name: "items",
            help: "Items.",
            fields: &[COUNT],
        }),
        fields: &[],
        prints: None,
        ..GOOD
    };
    let result = call(ONLY, |_, _, out| {
        out.item(&[("n", 1_u64.into())])?;
        out.finish(&[])
    });
    assert_eq!(result.unwrap(), r#"{"items":[{"n":1}]}"#);
}

#[test]
fn absent_arguments_are_read_only_as_their_own_kind() {
    const TWO: Spec = Spec {
        args: &[
            ARG,
            Arg {
                name: "word",
                kind: ArgKind::Text { max_bytes: 2 },
                ..ARG
            },
        ],
        ..GOOD
    };
    let wrong: [Body; 2] = [
        |_, args, _| args.text("size").map(drop),
        |_, args, _| args.count("word").map(drop),
    ];
    for body in wrong {
        let failure = call(TWO, body).unwrap_err();
        assert_eq!(failure.kind(), FailureKind::Contract);
        assert!(
            failure
                .to_string()
                .starts_with("the command broke the plugin interface: it read argument")
        );
    }
    let kernel = kernel(TWO, good, Limits::default()).unwrap();
    let command = kernel.find("good").unwrap();
    assert!(
        kernel
            .call(command, "", args(json!({"word": "ab"})))
            .is_ok()
    );
    let failure = kernel
        .call(command, "", args(json!({"word": "abc"})))
        .unwrap_err();
    assert_eq!(
        failure.to_string(),
        "argument word must be text of at most 2 bytes"
    );
}

#[test]
fn the_check_reports_a_broken_contract() {
    let odd: Body = |text, args, out| {
        if text == "\u{FEFF}\u{2028}\"\\" {
            return out.finish(&[]);
        }
        good(text, args, out)
    };
    let problems = check(&kernel(GOOD, odd, Limits::default()).unwrap());
    assert!(
        problems[0].starts_with("good, example 1: with the text"),
        "{problems:?}"
    );
}
