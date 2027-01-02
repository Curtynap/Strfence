use std::fmt::Write as _;

use strfence::markdown::clamp_str_markdown_for_suffix;
use strfence::preview::{clamp_str_lines_for_suffix, clamp_str_words_for_suffix};
use strfence::utf16::{clamp_str_utf16_for_suffix, utf16_len};
use strfence::{clamp_str_chars_for_suffix, clamp_str_for_suffix};

use super::{size, without_mark};
use crate::{
    Arg, ArgKind, Args, Command, Example, Failure, Field, FieldKind, MAX_COUNT, Need, Output, Spec,
};

pub struct Clamp;

const fn limit(name: &'static str, help: &'static str) -> Arg {
    Arg {
        name,
        help,
        kind: ArgKind::Count {
            min: 0,
            max: MAX_COUNT,
        },
        need: Need::Optional,
    }
}

static SPEC: Spec = Spec {
    name: "clamp",
    summary: "Shorten text to fit a limit, without cutting a character in half.",
    description: "Shorten text to fit a limit and drop the rest. Give exactly one of \
        max_bytes, max_chars or max_utf16. The result, including the suffix, never exceeds \
        the limit, and no character is cut in half. A flag, a joined emoji or a letter with a \
        separate accent is several characters, so it can be cut between them. Text that \
        already fits is returned unchanged, but the suffix must fit the limit even then. To \
        keep all of the text in several pieces, use chunk instead.",
    args: &[
        limit(
            "max_bytes",
            "Limit in UTF-8 bytes, as used by databases and files.",
        ),
        limit("max_chars", "Limit in Unicode characters (scalar values)."),
        limit(
            "max_utf16",
            "Limit in UTF-16 units, as counted by JavaScript, Java and Windows.",
        ),
        Arg {
            name: "break_at",
            help: "Where to cut if possible. word, line and markdown need max_bytes, and still \
                cut inside a first word or line that is too long. markdown also closes an \
                open code block, and leaves out a byte order mark at the start.",
            kind: ArgKind::Choice(&["character", "word", "line", "markdown"]),
            need: Need::DefaultText("character"),
        },
        Arg {
            name: "suffix",
            help: "Text to add when something was dropped, such as an ellipsis. With markdown \
                it goes on its own line.",
            kind: ArgKind::Text { max_bytes: 1024 },
            need: Need::DefaultText(""),
        },
    ],
    list: None,
    fields: &[
        Field {
            name: "text",
            help: "The shortened text.",
            kind: FieldKind::Text,
            optional: false,
        },
        Field {
            name: "truncated",
            help: "Whether anything was dropped.",
            kind: FieldKind::Flag,
            optional: false,
        },
        Field {
            name: "original_bytes",
            help: "Size of the input in bytes.",
            kind: FieldKind::Count,
            optional: false,
        },
    ],
    prints: Some("text"),
    examples: &[
        Example {
            text: "café!",
            args: &[("max_bytes", "4")],
            result: r#"{"text":"caf","truncated":true,"original_bytes":6}"#,
        },
        Example {
            text: "one two three",
            args: &[("max_bytes", "10"), ("break_at", "word"), ("suffix", "…")],
            result: r#"{"text":"one two…","truncated":true,"original_bytes":13}"#,
        },
        Example {
            text: "```sh\nmake\nmake test\n```\n",
            args: &[("max_bytes", "16"), ("break_at", "markdown")],
            result: r#"{"text":"```sh\nmake\n```","truncated":true,"original_bytes":25}"#,
        },
    ],
};

impl Command for Clamp {
    fn spec(&self) -> &'static Spec {
        &SPEC
    }

    fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
        let limits = (
            args.count("max_bytes")?,
            args.count("max_chars")?,
            args.count("max_utf16")?,
        );
        let break_at = args.need_text("break_at")?;
        let suffix = args.need_text("suffix")?;
        let (max, suffix_len) = match limits {
            (Some(max), None, None) => (size(max), suffix.len()),
            (None, Some(max), None) => (size(max), suffix.chars().count()),
            (None, None, Some(max)) => (size(max), utf16_len(suffix)),
            _ => {
                return Err(Failure::usage(
                    "give exactly one of max_bytes, max_chars and max_utf16",
                ));
            }
        };
        if limits.0.is_none() && break_at != "character" {
            return Err(Failure::usage(format!(
                "break_at {break_at} needs max_bytes"
            )));
        }
        if suffix_len > max {
            return Err(Failure::usage("the suffix alone is larger than the limit"));
        }

        let (body, truncated) = if limits.1.is_some() {
            let piece = clamp_str_chars_for_suffix(text, max, suffix_len);
            (piece.text(), piece.was_truncated())
        } else if limits.2.is_some() {
            let piece = clamp_str_utf16_for_suffix(text, max, suffix_len);
            (piece.text(), piece.was_truncated())
        } else if break_at == "markdown" {
            // On the line of a closing fence, a suffix would stop it from closing the block.
            let own_line = [
                if suffix.is_empty() || suffix.starts_with(['\n', '\r']) {
                    ""
                } else {
                    "\n"
                },
                suffix,
            ]
            .concat();
            if own_line.len() > max {
                return Err(Failure::usage(
                    "the suffix and its line break are larger than the limit",
                ));
            }
            let piece = clamp_str_markdown_for_suffix(without_mark(text), max, own_line.len());
            let mut rendered = String::new();
            // Writing to a `String` does not fail.
            let _ = write!(rendered, "{piece}");
            return finish(out, text, &rendered, piece.was_truncated(), &own_line);
        } else {
            let clamp = match break_at {
                "word" => clamp_str_words_for_suffix,
                "line" => clamp_str_lines_for_suffix,
                _ => clamp_str_for_suffix,
            };
            let piece = clamp(text, max, suffix_len);
            (piece.text(), piece.was_truncated())
        };
        finish(out, text, body, truncated, suffix)
    }
}

fn finish(
    out: &mut Output,
    input: &str,
    body: &str,
    truncated: bool,
    suffix: &str,
) -> Result<(), Failure> {
    let joined;
    let body = if truncated && !suffix.is_empty() {
        joined = [body, suffix].concat();
        &joined
    } else {
        body
    };
    out.finish(&[
        ("text", body.into()),
        ("truncated", truncated.into()),
        ("original_bytes", input.len().into()),
    ])
}
