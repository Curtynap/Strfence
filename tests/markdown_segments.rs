use strfence::markdown::{CodeBlock, MarkdownSegment, markdown_segments};

fn codes(input: &str) -> Vec<CodeBlock<'_>> {
    let joined: String = markdown_segments(input).map(|s| s.source()).collect();
    assert_eq!(joined, input);
    assert!(markdown_segments(input).all(|s| !s.source().is_empty()));
    markdown_segments(input)
        .filter_map(|s| match s {
            MarkdownSegment::Code(code) => Some(code),
            _ => None,
        })
        .collect()
}

fn code_text(code: &CodeBlock<'_>) -> String {
    let mut text = String::new();
    for line in code.lines() {
        text += &line.to_string();
        text.push('\n');
    }
    text
}

#[track_caller]
fn one(input: &str, tag: Option<&str>, text: &str, closed: bool) {
    let found = codes(input);
    assert_eq!(found.len(), 1, "{input:?}");
    assert_eq!(found[0].tag(), tag, "{input:?}");
    assert_eq!(code_text(&found[0]), text, "{input:?}");
    assert_eq!(found[0].to_string(), text, "{input:?}");
    assert_eq!(found[0].is_closed(), closed, "{input:?}");
}

#[test]
fn tags_and_info_strings() {
    for (info, tag) in [
        ("", None),
        ("   ", None),
        ("rust", Some("rust")),
        ("  Rust  ", Some("Rust")),
        ("rust,no_run", Some("rust")),
        ("js {1,3-4} title=\"a\"", Some("js")),
        ("jsx{1}", Some("jsx")),
        ("c++", Some("c++")),
        ("C#\tx", Some("C#")),
        ("objective-c", Some("objective-c")),
        ("{.python}", None),
        ("日本語 x", Some("日本語")),
    ] {
        let input = format!("~~~{info}\nx\n~~~\n");
        one(&input, tag, "x\n", true);
        assert_eq!(codes(&input)[0].info(), info.trim());
    }
}

#[test]
fn containers() {
    one("- ```py\n  a\n    b\n  ```\n", Some("py"), "a\n  b\n", true);
    one("> ```py\n> a\n>b\n>\n> ```\n", Some("py"), "a\nb\n\n", true);
    one("> - ```py\n>   a\n>   ```\n", Some("py"), "a\n", true);
    one("- > ~~~\n  > a\n  >  b\n  > ~~~\n", None, "a\n b\n", true);
    one(
        "- x\n\n  ```py\n  a\n\n  b\n  ```",
        Some("py"),
        "a\n\nb\n",
        true,
    );
    one("  ```py\n   a\n b\n  ```\n", Some("py"), " a\nb\n", true);
    // The container ends the block without a closing fence.
    one("> ```py\n> a\ntext\n", Some("py"), "a\n", false);
    one("```py\na", Some("py"), "a\n", false);
    one("```py", Some("py"), "", false);
    // Edge of the container inside a tab.
    one("- ```\n\ta\n  ```\n", None, "  a\n", true);
    one(">\t```\n>\ta\n> ```\n", None, "a\n", true);
}

#[test]
fn line_endings_and_adjacent_blocks() {
    one("```py\r\na\r\n```\r\n", Some("py"), "a\n", true);
    one("```py\ra\r```\r", Some("py"), "a\n", true);
    let found = codes("> ```a\n> 1\n```b\n2\n```\n```c\n```");
    let tags: Vec<_> = found.iter().map(CodeBlock::tag).collect();
    assert_eq!(tags, [Some("a"), Some("b"), Some("c")]);
}

#[test]
fn not_fences() {
    for input in [
        "",
        "text",
        "`a`",
        "``` a`b\n",
        "    ```\n    x\n",
        "<!--\n```\n-->\n",
        "a ```rust\n",
        "<pre>\n```\n</pre>\n",
    ] {
        assert!(codes(input).is_empty(), "{input:?}");
    }
}

#[test]
fn verbatim_only_without_prefixes() {
    assert_eq!(codes("```\na\n```")[0].verbatim_content(), Some("a\n"));
    assert_eq!(codes("> ```\n> a\n> ```")[0].verbatim_content(), None);
    assert_eq!(codes(" ```\n a\n ```")[0].verbatim_content(), None);
}

#[test]
fn display_ends_every_line_with_lf() {
    for (input, text) in [
        ("```\na\n\nb\n```", "a\n\nb\n"),
        ("```\r\na\r\n\r\nb\n```", "a\n\nb\n"),
        ("> ```\r\n> a\r\n>\r\n> b\r> ```", "a\n\nb\n"),
        ("- ```\n\ta\n\n  b", "  a\n\nb\n"),
        ("```\nb", "b\n"),
        ("> ```", ""),
        // Removing the indentation must not join the CR and the LF.
        (" ```\na\r \nb\n ```", "a\n\nb\n"),
    ] {
        assert_eq!(codes(input)[0].to_string(), text, "{input:?}");
    }
}

#[test]
fn caller_tables_chain_and_override() {
    const BASE: &[(&str, &str)] = &[("py", "Python"), ("python3", "Python"), ("h", "C")];
    const MINE: &[(&str, &str)] = &[("h", "C++"), ("mojo", "Mojo")];
    let input = "```PYTHON3\n```\n```h\n```\n```Mojo\n```\n```zig\n```\n```\n```\n";
    let names: Vec<_> = codes(input)
        .iter()
        .map(|c| c.language(MINE).or_else(|| c.language(BASE)))
        .collect();
    let want = [Some("Python"), Some("C++"), Some("Mojo"), None, None];
    assert_eq!(names, want);
}

#[test]
fn too_deep_is_reported_not_guessed() {
    let deep = format!("a\n{}x\n```py\n1\n```\n", "> ".repeat(33));
    let found: Vec<_> = markdown_segments(&deep).collect();
    assert_eq!(found[0], MarkdownSegment::Prose("a\n"));
    assert_eq!(found[1], MarkdownSegment::Unscanned(&deep[2..]));
    assert_eq!(found.len(), 2);
}

#[test]
fn debug_hides_text() {
    let shown = format!("{:?}", codes("```secret\nsecret\n```")[0]);
    assert!(!shown.contains("secret"), "{shown}");
    let iter = format!("{:?}", markdown_segments("secret"));
    assert!(!iter.contains("secret"), "{iter}");
}

#[test]
fn line_ends_are_found_at_every_offset() {
    // Includes bytes next to LF and CR, and non-ASCII bytes that share their low bits.
    for fill in [
        "a", "\u{b}", "\u{c}", "\u{e}", "\t", "\u{8a}", "\u{8d}", "é",
    ] {
        for len in 0..40 {
            for end in ["\n", "\r", "\r\n"] {
                let line = fill.repeat(len);
                let input = format!("```{end}{line}{end}{line}{end}```{end}tail");
                let code = codes(&input)[0];
                let lines: Vec<_> = code.lines().map(|line| line.text()).collect();
                assert_eq!(lines, [&line, &line], "{input:?}");
                assert!(code.is_closed());
            }
        }
    }
}

#[track_caller]
fn split(parts: &[&str]) {
    let input = parts.concat();
    let sources: Vec<_> = markdown_segments(&input).map(|s| s.source()).collect();
    assert_eq!(sources, parts);
}

#[test]
fn segments_begin_and_end_at_the_right_lines() {
    assert!(markdown_segments("a\nb").eq([MarkdownSegment::Prose("a\nb")]));
    split(&["a"]);
    split(&["> ```\n", "x"]);
    split(&["\n", "```"]);
    split(&["```\n```\n", "a"]);
    split(&["```\na\n```\n", "```\n"]);
    split(&["```\na\n```\t\n", "b\n"]);
    let input = "> ```\n> a\n> ```\n";
    assert_eq!(codes(input)[0].source(), input);
    assert_eq!(codes(input)[0].raw_content(), "> a\n");
}

#[test]
fn prefixes_are_removed_by_column() {
    for (input, text) in [
        ("> > ```\n> > a\n", "a\n"),
        ("> ```\n>  a\n", " a\n"),
        (">- ```\n>   a\n", "a\n"),
        (">\t```\n>\t a\n", " a\n"),
        ("-\t```\n\t a\n", " a\n"),
        ("-\t-\t```\n\t\t a\n", " a\n"),
        ("   ```\n\ta\n", " a\n"),
        (" ```\n\ta\n", "   a\n"),
    ] {
        one(input, None, text, false);
    }
    let code = codes(" ```\n\ta\n")[0];
    assert_eq!(code.lines().next().unwrap().pad(), 3);
}

#[test]
fn only_a_matching_fence_closes_a_top_level_block() {
    one(
        "````\n```\n    ````\n\t````\n~~~~\n```` x\na\n   ````\n",
        None,
        "```\n    ````\n\t````\n~~~~\n```` x\na\n",
        true,
    );
}

#[test]
fn unusual_tags_and_tables() {
    assert_eq!(codes("```py\u{3000}x\n")[0].tag(), Some("py"));
    assert_eq!(codes("```json\n")[0].language(&[("JSON", 1)]), Some(1));
    // The first matching row wins.
    assert_eq!(codes("```h\n")[0].language(&[("h", 1), ("H", 2)]), Some(1));
}

#[test]
fn debug_shows_sizes_only() {
    let code = codes("```  ab\nsecret\n")[0];
    let shown =
        "CodeBlock { source_bytes: 15, content_bytes: 7, info_bytes: 2, is_closed: false, .. }";
    assert_eq!(format!("{code:?}"), shown);
    let segment = MarkdownSegment::Code(code);
    assert_eq!(format!("{segment:?}"), format!("Code({shown})"));
    let lines = format!("{:?}", code.lines());
    assert_eq!(lines, "CodeLines { remaining_bytes: 7, .. }");
    let line = format!("{:?}", code.lines().next().unwrap());
    assert_eq!(line, "CodeLine { pad: 0, text_bytes: 6, .. }");
    let first = |input| format!("{:?}", markdown_segments(input).next().unwrap());
    assert_eq!(first("abc"), "Prose { source_bytes: 3, .. }");
    assert_eq!(
        first(&"> ".repeat(33)),
        "Unscanned { source_bytes: 66, .. }"
    );
    let mut segments = markdown_segments("ab\n```\n");
    segments.next();
    let shown = format!("{segments:?}");
    assert_eq!(shown, "MarkdownSegments { remaining_bytes: 4, .. }");
}
