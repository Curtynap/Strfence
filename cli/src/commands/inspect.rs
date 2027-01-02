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
        characters, including the tag characters and variation selectors that can hide \
        instructions for an AI. Use it on untrusted text before showing, running or approving \
        it. An empty result means none of these were found. Not reported are look-alike \
        letters, the joiners U+200C and U+200D, which many scripts and emoji need, and a single \
        U+FE0E or U+FE0F after a visible character, as in many emoji. Some harmless text is \
        reported: a few flag emoji contain tag characters, and some Japanese names and \
        Mongolian words contain variation selectors.",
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
            // Most characters are one of these, and the checks below take longer.
            if matches!(ch, ' '..='~' | '\n') {
                continue;
            }
            let kind = if is_bidi_control(ch) {
                "bidi"
            } else if is_unsafe_display_control(ch) {
                "control"
            } else if is_line_separator_control(ch) {
                "line_separator"
            } else if ch == '\r' && text.as_bytes().get(offset + 1) != Some(&b'\n') {
                "bare_cr"
            } else if is_invisible(ch) && !is_expected(ch, &text[..offset]) {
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

/// Every character that Unicode calls default ignorable, which means that it is not shown,
/// and the interlinear annotation marks. The caller has already looked for bidi controls.
fn is_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{AD}' // soft hyphen
            | '\u{34F}' // combining grapheme joiner
            | '\u{115F}'..='\u{1160}' // Hangul fillers
            | '\u{3164}'
            | '\u{FFA0}'
            | '\u{17B4}'..='\u{17B5}' // Khmer inherent vowels
            | '\u{180B}'..='\u{180F}' // Mongolian variation selectors and vowel separator
            | '\u{200B}'..='\u{200D}' // zero-width space and joiners
            | '\u{2060}'..='\u{206F}' // word joiner, invisible operators, old format controls
            | '\u{FE00}'..='\u{FE0F}' // variation selectors
            | '\u{FEFF}' // zero-width no-break space
            | '\u{FFF0}'..='\u{FFFB}' // unassigned, and annotation marks
            | '\u{1BCA0}'..='\u{1BCA3}' // shorthand format controls
            | '\u{1D173}'..='\u{1D17A}' // musical format controls
            | '\u{E0000}'..='\u{E0FFF}' // tags and more variation selectors
    )
}

/// Whether an invisible character is normal after the text `before` it.
fn is_expected(ch: char, before: &str) -> bool {
    match ch {
        '\u{200C}' | '\u{200D}' => true,
        // A byte order mark.
        '\u{FEFF}' => before.is_empty(),
        // One of these chooses between an emoji and a plain symbol. Two in a row, or one
        // that follows no symbol, have no use.
        '\u{FE0E}' | '\u{FE0F}' => before
            .chars()
            .next_back()
            .is_some_and(|ch| !ch.is_whitespace() && !ch.is_control() && !is_invisible(ch)),
        _ => false,
    }
}
