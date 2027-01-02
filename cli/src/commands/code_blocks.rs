use strfence::markdown::{MarkdownSegment, markdown_segments};

use crate::{
    Arg, ArgKind, Args, Command, Example, Failure, Field, FieldKind, List, Need, Output, Spec,
};

pub struct CodeBlocks;

static SPEC: Spec = Spec {
    name: "code_blocks",
    summary: "List the fenced code blocks in Markdown, with their languages.",
    description: "Extract every fenced code block from Markdown, in order. Each one has its \
        language tag as written and its code without list or quote markers. Code blocks made \
        by indentation alone are not included. Languages are never guessed.",
    args: &[Arg {
        name: "language",
        help: "Only return blocks with one of these tags, separated by commas: python,py. Leave \
            it out for all blocks.",
        kind: ArgKind::Text { max_bytes: 1024 },
        need: Need::Optional,
    }],
    list: Some(List {
        name: "blocks",
        help: "The code blocks, in order.",
        fields: &[
            Field {
                name: "language",
                help: "The tag after the opening fence, or null if there is none.",
                kind: FieldKind::Text,
                optional: true,
            },
            Field {
                name: "info",
                help: "All of the text after the opening fence.",
                kind: FieldKind::Text,
                optional: false,
            },
            Field {
                name: "line",
                help: "Line number of the opening fence, from 1.",
                kind: FieldKind::Count,
                optional: false,
            },
            Field {
                name: "code",
                help: "The code. Every line ends with a line feed.",
                kind: FieldKind::Text,
                optional: false,
            },
            Field {
                name: "closed",
                help: "Whether the block has its own closing fence.",
                kind: FieldKind::Flag,
                optional: false,
            },
        ],
    }),
    fields: &[
        Field {
            name: "count",
            help: "Number of blocks returned.",
            kind: FieldKind::Count,
            optional: false,
        },
        Field {
            name: "complete",
            help: "False if the text nests too deeply to read to the end.",
            kind: FieldKind::Flag,
            optional: false,
        },
    ],
    prints: Some("code"),
    examples: &[
        Example {
            text: "Run:\n\n- ```py title=a\n  print(1)\n  ```\n",
            args: &[],
            result: r#"{"blocks":[{"language":"py","info":"py title=a","line":3,"code":"print(1)\n","closed":true}],"count":1,"complete":true}"#,
        },
        Example {
            text: "```sh\nls\n```\n```PY\n1\n```\n",
            args: &[("language", "python,py")],
            result: r#"{"blocks":[{"language":"PY","info":"PY","line":4,"code":"1\n","closed":true}],"count":1,"complete":true}"#,
        },
    ],
};

impl Command for CodeBlocks {
    fn spec(&self) -> &'static Spec {
        &SPEC
    }

    fn run(&self, text: &str, args: &Args, out: &mut Output) -> Result<(), Failure> {
        let wanted = args.text("language")?;
        if wanted.is_some_and(|wanted| wanted.split(',').any(|name| name.trim().is_empty())) {
            return Err(Failure::usage(
                "language has an empty tag; leave language out to get every block",
            ));
        }
        let matches = |tag: Option<&str>| {
            wanted.is_none_or(|wanted| {
                let mut names = wanted.split(',').map(str::trim);
                tag.is_some_and(|tag| names.any(|name| name.eq_ignore_ascii_case(tag)))
            })
        };
        let mut line = 1;
        let mut count = 0_u64;
        let mut complete = true;
        for segment in markdown_segments(super::without_mark(text)) {
            match segment {
                MarkdownSegment::Code(block) if matches(block.tag()) => {
                    out.item(&[
                        ("language", block.tag().into()),
                        ("info", block.info().into()),
                        ("line", line.into()),
                        ("code", (&block.to_string()).into()),
                        ("closed", block.is_closed().into()),
                    ])?;
                    count += 1;
                }
                MarkdownSegment::Unscanned(_) => complete = false,
                _ => {}
            }
            line += super::measure::line_ends(segment.source());
        }
        out.finish(&[("count", count.into()), ("complete", complete.into())])
    }
}
