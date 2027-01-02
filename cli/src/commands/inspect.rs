use strfence::hygiene::{is_bidi_control, is_line_separator_control, is_unsafe_display_control};

use crate::{
    Arg, ArgKind, Args, Command, Example, Failure, Field, FieldKind, List, Need, Output, Spec,
};

pub struct Inspect;

static SPEC: Spec = Spec {
    name: "inspect",
    summary: "Find characters that are invisible, reorder text or control a terminal.",
    description: "Find characters that can make text look different from what it is: \
        characters that reorder text (used in Trojan Source attacks), terminal control codes, \
        Unicode line separators, carriage returns that can overwrite a line, and invisible \
        characters, including the tag characters that can hide instructions for an AI. Use it on \
        untrusted text before showing, running or approving it. An empty result means none of \
        these were found. Look-alike letters and the joiners U+200C and U+200D, which many scripts and \
        emoji need, are not reported. Some flag emoji do contain tag characters.",
    args: &[Arg {
        name: "max_findings",
        help: "Largest number of findings to list. They are all counted.",
        kind: ArgKind::Count {
            min: 1,
            max: 10_000,
        },
        need: Need::DefaultCount(100),
    }],
    list: Some(List {
        name: "findings",
        help: "What was found, in order.",
        fields: &[
            Field {
                name: "kind",
                help: "bidi, control, line_separator, bare_cr or invisible.",
                kind: FieldKind::Text,
                optional: false,
            },
            Field {
                name: "code_point",
                help: "The character, such as U+202E.",
                kind: FieldKind::Text,
                optional: false,
            },
            Field {
                name: "offset",
                help: "Where it starts, in bytes from the start of the text.",
                kind: FieldKind::Count,
                optional: false,
            },
        ],
    }),
    fields: &[Field {
        name: "total",
        help: "Number of findings, including any that are not listed.",
        kind: FieldKind::Count,
        optional: false,
    }],
    prints: None,
    examples: &[
        Example {
            text: "ok\u{202E}ko\u{1b}[0m",
            args: &[],
            result: r#"{"findings":[{"kind":"bidi","code_point":"U+202E","offset":2},{"kind":"control","code_point":"U+001B","offset":7}],"total":2}"#,
        },
        Example {
            text: "safe\rFAKE\r\n",
            args: &[("max_findings", "1")],
            result: r#"{"findings":[{"kind":"bare_cr","code_point":"U+000D","offset":4}],"total":1}"#,
        },
    ],
};

impl Command for Inspect {
    fn spec(&self) -> &'static Spec {
        &SPEC
    }

    fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
        let max = args.need_count("max_findings")?;
        let mut total = 0_u64;
        for (offset, ch) in text.char_indices() {
            let kind = if is_bidi_control(ch) {
                "bidi"
            } else if is_unsafe_display_control(ch) {
                "control"
            } else if is_line_separator_control(ch) {
                "line_separator"
            } else if ch == '\r' && text.as_bytes().get(offset + 1) != Some(&b'\n') {
                "bare_cr"
            } else if is_invisible(ch) && (ch != '\u{FEFF}' || offset > 0) {
                "invisible"
            } else {
                continue;
            };
            total += 1;
            if total <= max {
                let code_point = format!("U+{:04X}", u32::from(ch));
                out.item(&[
                    ("kind", kind.into()),
                    ("code_point", (&code_point).into()),
                    ("offset", offset.into()),
                ])?;
            }
        }
        out.finish(&[("total", total.into())])
    }
}

/// Characters that take no space or look like one, and are rarely needed in text.
///
/// A byte order mark is normal at the start of a text, so the caller allows it there.
fn is_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{AD}' // soft hyphen
            | '\u{34F}' // combining grapheme joiner
            | '\u{115F}'..='\u{1160}' // Hangul fillers
            | '\u{3164}'
            | '\u{FFA0}'
            | '\u{180E}' // Mongolian vowel separator
            | '\u{200B}' // zero-width space
            | '\u{2060}'..='\u{2064}' // word joiner and invisible operators
            | '\u{FEFF}' // zero-width no-break space
            | '\u{E0000}'..='\u{E007F}' // tags
    )
}
