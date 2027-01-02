use strfence::markdown::{
    MarkdownPiece, clamp_str_markdown, clamp_str_markdown_for_suffix, clamp_utf8_markdown,
    clamp_utf8_markdown_for_suffix,
};

/// Independent model of the supported fence rules: the fence open after `text`.
fn open_fence(text: &str) -> Option<(char, usize)> {
    let mut open: Option<(char, usize)> = None;
    for line in text.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        let rest = line.trim_start_matches(' ');
        let Some(marker) = rest.chars().next().filter(|c| "`~".contains(*c)) else {
            continue;
        };
        let info = rest.trim_start_matches(marker);
        let run = rest.len() - info.len();
        if line.len() - rest.len() > 3 || run < 3 {
            continue;
        }
        open = match open {
            Some((m, n))
                if m == marker && run >= n && info.trim_matches([' ', '\t']).is_empty() =>
            {
                None
            }
            Some(fence) => Some(fence),
            None if marker == '`' && info.contains('`') => None,
            None => Some((marker, run)),
        };
    }
    open
}

fn check(input: &str, cap: usize) {
    let piece = clamp_str_markdown(input, cap);
    let rendered = piece.to_string();
    let context = || format!("input {input:?}, cap {cap}, rendered {rendered:?}");

    assert!(input.starts_with(piece.body()), "{}", context());
    assert!(rendered.starts_with(piece.body()), "{}", context());
    assert_eq!(rendered.len(), piece.rendered_len(), "{}", context());
    assert!(rendered.len() <= cap, "{}", context());
    assert_eq!(piece.original_len(), input.len());
    assert_eq!(piece.dropped_bytes(), input.len() - piece.body().len());
    assert_eq!(piece.was_truncated(), input.len() > cap, "{}", context());

    let mut buffer = vec![0xAA; piece.rendered_len() + 2];
    assert_eq!(piece.write_into(&mut buffer), Some(rendered.len()));
    assert_eq!(&buffer[..rendered.len()], rendered.as_bytes());
    assert_eq!(&buffer[rendered.len()..], [0xAA; 2]);

    if piece.was_truncated() {
        assert_eq!(open_fence(&rendered), None, "{}", context());
        assert_eq!(
            piece.closes_fence(),
            open_fence(piece.body()).is_some(),
            "{}",
            context()
        );
        assert!(!piece.body().ends_with(['\n', '\r']), "{}", context());
        // The cut never changes what the source meant: whole lines before it agree.
        let line_start = piece.body().rfind(['\n', '\r']).map_or(0, |at| at + 1);
        let line_end = input[piece.body().len()..]
            .find(['\n', '\r'])
            .map_or(input.len(), |at| piece.body().len() + at);
        if line_end > piece.body().len() {
            assert_eq!(
                open_fence(piece.body()),
                open_fence(&input[..line_start]),
                "{}",
                context()
            );
        }
    } else {
        assert_eq!(rendered, input);
    }
    assert_eq!(clamp_utf8_markdown(input.as_bytes(), cap), Ok(piece));
}

#[test]
fn every_small_document_holds_the_invariants_at_every_cap() {
    const TOKENS: [&str; 11] = [
        "```", "~~~", "`", "a", " ", "\n", "\r\n", "\r", "# ", "é", "    ",
    ];
    let mut documents = vec![String::new()];
    let mut level = documents.clone();
    for _ in 0..5 {
        level = level
            .iter()
            .flat_map(|head| TOKENS.iter().map(move |token| format!("{head}{token}")))
            .collect();
        documents.extend_from_slice(&level);
    }
    for document in &documents {
        for cap in 0..=document.len() {
            check(document, cap);
        }
    }
}

#[test]
fn longer_documents_hold_the_invariants_and_suffix_contract_at_every_cap() {
    for document in [
        "# Title\n\nIntro paragraph.\n\n```rust\nlet a = 1;\n\nlet b = 2;\n```\n\nAfter.\n",
        "````md\n```\ninner\n```\n````\ntail text",
        "~~~\n```\nnot a close\n~~~~  \r\nafter\r\n\r\n## Next\r\nmore",
        "   ```\n  code é🦀\n   ```\n    ```\n    indented\n",
        "```unclosed\nbody one\nbody two\nbody three",
        "one very long first line without any break until here\nshort",
    ] {
        for cap in 0..=document.len() + 1 {
            check(document, cap);
            for suffix in [0, 1, 4, 200, usize::MAX] {
                let piece = clamp_str_markdown_for_suffix(document, cap, suffix);
                let expected = if document.len() <= cap {
                    clamp_str_markdown(document, cap)
                } else {
                    clamp_str_markdown(document, cap.saturating_sub(suffix))
                };
                assert_eq!(piece, expected);
                assert_eq!(
                    clamp_utf8_markdown_for_suffix(document.as_bytes(), cap, suffix),
                    Ok(piece)
                );
            }
        }
        check(document, usize::MAX);
    }
}

fn rendered(input: &str, cap: usize) -> String {
    clamp_str_markdown(input, cap).to_string()
}

#[test]
fn breaks_prefer_blocks_then_lines_then_words_then_scalars() {
    let text = "First part.\n\nSecond line one\nline two";
    assert_eq!(rendered(text, 20), "First part.");
    // The only block boundary fills less than half the budget, so a line wins.
    assert_eq!(rendered(text, 30), "First part.\n\nSecond line one");
    assert_eq!(rendered("intro\n# Heading\nbody body", 11), "intro");
    // A heading is not left stranded at the end unless nothing else fits.
    assert_eq!(
        rendered("Intro.\n\n## Details\nMore text here.", 20),
        "Intro."
    );
    assert_eq!(rendered("# Title\nMore text here.", 12), "# Title");
    assert_eq!(rendered("alpha beta gamma", 12), "alpha beta");
    assert_eq!(rendered("alpha beta gamma", 10), "alpha beta");
    assert_eq!(rendered("ééé", 5), "éé");
}

#[test]
fn code_blocks_are_closed_with_their_own_fence() {
    assert_eq!(rendered("`````\nabc\ndef\n`````", 16), "`````\nabc\n`````");
    assert_eq!(
        rendered("```\nalpha beta gamma\n```", 18),
        "```\nalpha beta\n```"
    );
    // No room for content inside the block, so keep only what precedes it.
    assert_eq!(rendered("hi\n```\ncode\n```", 10), "hi");
    assert_eq!(rendered("```\ncode\n```", 8), "");
    assert_eq!(rendered("```\na\n```\nlonger text", 12), "```\na\n```");
}

#[test]
fn a_cut_line_never_turns_into_a_fence() {
    // The whole line is inline code; "```a" alone would open a block.
    assert_eq!(rendered("```a`b and more", 4), "");
    assert_eq!(rendered("```a`b```\nnext line", 12), "```a`b```");
    // Inside a block "``` x" is content; "```" alone would close it.
    let piece = clamp_str_markdown("```\n``` x\n```", 11);
    assert_eq!(open_fence(&piece.to_string()), None);
}

#[test]
fn fences_in_lists_and_quotes_close_inside_their_container() {
    let list = "- ```sh\n  ls\n  pwd\n  ```\n\nFirst line.\nSecond line.\nThird line.";
    assert_eq!(rendered(list, 20), "- ```sh\n  ls\n  ```");
    // After the block, no stray closing fence is added to ordinary text.
    assert_eq!(
        rendered(list, 60),
        "- ```sh\n  ls\n  pwd\n  ```\n\nFirst line.\nSecond line."
    );
    assert_eq!(
        rendered("1. item\n\n    ~~~\n    one\n    two\n    ~~~\n", 36),
        "1. item\n\n    ~~~\n    one\n    ~~~"
    );
    assert_eq!(
        rendered("> ```\n> one\n> two\n> ```", 20),
        "> ```\n> one\n> ```"
    );
    assert_eq!(
        rendered("> 1. ```\n>    one\n>    two\n>    ```", 30),
        "> 1. ```\n>    one\n>    ```"
    );
    assert_eq!(
        rendered("-\t```\n\tone\n\ttwo\n\t```", 18),
        "-\t```\n\tone\n    ```"
    );
    // Leaving the item or the quote ends its block, so nothing is left to close.
    assert_eq!(
        rendered("- ```\n  one\nout\nmore text", 18),
        "- ```\n  one\nout"
    );
    assert_eq!(
        rendered("> ```\n> one\nout\nmore text", 18),
        "> ```\n> one\nout"
    );
}

#[test]
fn only_real_fences_count() {
    for text in [
        // Indented code, a paragraph continuation, and a list that cannot start here.
        "text\n\n    ```\nplain line\nlast",
        "text\n    ```\nplain line\nlast",
        "text\n2. ```\nplain line\nlast",
        // Raw HTML shows its fences as text.
        "<div>\n```\n</div>\n\nplain line\nlast",
        "<!-- a\n```\n-->\nplain line\nlast",
    ] {
        let piece = clamp_str_markdown(text, text.len() - 1);
        assert!(piece.body().len() >= text.len() / 2, "{text:?}");
        assert!(!piece.closes_fence(), "{text:?}");
    }
}

#[test]
fn cuts_never_leave_html_open_or_show_a_comment() {
    for (open, close) in [
        ("<!-- hidden", "-->"),
        ("<pre>", "</PRE>"),
        ("<script>", "</script>"),
        ("<?php", "?>"),
        ("<![CDATA[", "]]>"),
    ] {
        let text = format!("Intro.\n{open}\nhidden\n{close}\nafter\nlast");
        let closed = text.find("\nafter").unwrap();
        for cap in 7..closed {
            assert_eq!(rendered(&text, cap), "Intro.", "cap {cap}");
        }
        assert_eq!(rendered(&text, closed), text[..closed]);
        assert_eq!(rendered(&text[7..], open.len() + 3), "");
    }
    for text in [
        "Seen words <!-- hidden --> after",
        "Seen words <!-- hidden\n--> after",
        "Seen words <!-- hidden\nhidden\n- -->",
    ] {
        for cap in 11..text.find("-->").unwrap() + 3 {
            assert_eq!(rendered(text, cap), "Seen words", "{text:?}, cap {cap}");
        }
    }
    assert_eq!(rendered("# Seen <!-- hidden --> after", 20), "# Seen");
}

#[test]
fn a_cut_never_leaves_part_of_a_fence_marker() {
    assert_eq!(rendered("````rust\ncode\n````", 3), "");
    assert_eq!(rendered("```\n\n`````\nafter", 9), "");
}

#[test]
fn nesting_past_the_limit_breaks_before_it() {
    let quotes = |depth| format!("Intro.\n{} deep text\nlast", ">".repeat(depth));
    let text = quotes(32);
    assert_eq!(rendered(&text, text.len() - 1), text[..text.len() - 5]);
    let text = quotes(33);
    assert_eq!(rendered(&text, text.len() - 1), "Intro.");
}

#[test]
fn utf8_errors_match_the_standard_library_at_every_cap() {
    for input in [
        &b"```\na\xff"[..],
        b"ok\n\xe2\x82",
        b"\xc3",
        b"a\n\n# b\n\xf0\x9f\xa6",
    ] {
        let expected = std::str::from_utf8(input).unwrap_err();
        for cap in 0..=input.len() + 5 {
            assert_eq!(clamp_utf8_markdown(input, cap), Err(expected));
            assert_eq!(clamp_utf8_markdown_for_suffix(input, cap, 3), Err(expected));
        }
    }
}

#[test]
fn short_destinations_are_untouched_and_debug_hides_text() {
    let piece: MarkdownPiece<'_> = clamp_str_markdown("```\nsecret\nmore\n```", 15);
    assert_eq!(piece.to_string(), "```\nsecret\n```");
    let mut short = [7; 13];
    assert_eq!(piece.write_into(&mut short), None);
    assert_eq!(short, [7; 13]);
    assert!(!format!("{piece:?}").contains("secret"));
}

#[test]
fn break_choice() {
    // Which boundary wins, and what a cut line may keep.
    for (input, cap, expected) in [
        ("> a\n-\nb\nc", 6, "> a"),
        ("hello\n\nabcd\nef", 11, "hello\n\nabcd"),
        ("hello\n\nabc\nef", 10, "hello"),
        ("abcdefghijkl\n```\nb\nc\nd\ne", 22, "abcdefghijkl"),
        ("abcdef\n# b\nc\nd", 12, "abcdef"),
        ("```\na\n```\t\nb\nc", 12, "```\na\n```\t"),
        ("```\nabcd\n\nef\ngh\n```", 16, "```\nabcd\n\nef\n```"),
        ("```\n\na b c\n```", 10, "```\n\na\n```"),
        ("ab  cd", 3, "ab"),
        ("ab  cd", 4, "ab"),
        ("> <pre>\nb\nc", 6, ""),
    ] {
        assert_eq!(rendered(input, cap), expected, "{input:?}, cap {cap}");
    }
}

#[test]
fn headings_are_kept_only_with_what_follows_them() {
    // A heading ends a preview only if another heading follows it.
    for (input, cap, expected) in [
        (
            "# Log\n\n## One\n\n## Two\n\n## Three\n",
            24,
            "# Log\n\n## One",
        ),
        ("# Log\n\n## One\n\ntext text text", 16, "# Log"),
        (
            "Intro.\n\nInstall\n-------\n\nRun the installer.",
            27,
            "Intro.",
        ),
        ("Title\n=====\nbody text", 14, "Title\n====="),
        ("a\n####### b\nc d e", 11, "a\n####### b"),
        ("a\n###### b\nc d e", 10, "a"),
        ("a\n#\nb c d", 3, "a"),
        ("a\n#\tb\nc d e", 5, "a"),
        ("Intro.\n\nLong\ntitle\n-----\n\nbody body", 26, "Intro."),
        ("# A\n## B\ntt\n## C\nlong long", 17, "# A\n## B\ntt"),
    ] {
        assert_eq!(rendered(input, cap), expected, "{input:?}, cap {cap}");
    }
}

#[test]
fn cuts_drop_partial_fence_and_comment_openers() {
    // No part of an opener is left behind as text.
    for (input, cap, expected) in [
        ("```\na\nb", 1, ""),
        ("```\n``````\nb", 9, ""),
        ("`````\n````` x\nb", 13, ""),
        ("- - -  ```\nb", 7, ""),
        ("Hello<!-- x --> y", 6, "Hello"),
        ("Hello<!-- x --> y", 8, "Hello"),
        ("<!-- x -->\ny", 2, ""),
        // Inside a code block `<!--` is plain text.
        ("```\na<!-- bcd\n```", 11, "```\na<!\n```"),
    ] {
        assert_eq!(rendered(input, cap), expected, "{input:?}, cap {cap}");
    }
}

#[test]
fn literal_comment_openers_do_not_hide_text() {
    // Escapes, code spans and ended paragraphs make `<!--` plain text.
    for (input, cap, expected) in [
        (
            "Use `<!--` here.\nmore text\nlast",
            27,
            "Use `<!--` here.\nmore text",
        ),
        (
            "Use ``a ` <!--`` here.\nmore\nlast",
            28,
            "Use ``a ` <!--`` here.\nmore",
        ),
        ("Use \\<!-- here.\nmore\nlast", 21, "Use \\<!-- here.\nmore"),
        ("Use ` and <!-- x\ny --> z", 20, "Use ` and"),
        (
            "Use <!-- here.\n\nlong last paragraph",
            20,
            "Use <!-- here.",
        ),
        ("Use <!-- here.\n# Next\nlast", 23, "Use <!-- here."),
        ("- Use <!-- x\n- long last item", 18, "- Use <!-- x\n- lon"),
        ("a <!-->x\nb\nc", 8, "a <!-->x"),
        ("a <!--->x\nb\nc", 9, "a <!--->x"),
        ("# <!-- b\nc d", 8, "# <!-- b"),
    ] {
        assert_eq!(rendered(input, cap), expected, "{input:?}, cap {cap}");
    }
}

#[test]
fn container_rules() {
    // Each case places a fence line where one list or quote rule decides its meaning.
    for (input, cap, expected) in [
        (
            ">- ```\n>   one\n>   two\n>   ```",
            22,
            ">- ```\n>   one\n>   ```",
        ),
        (
            ">1. ```\n>    one\n>    two\n>    ```",
            25,
            ">1. ```\n>    one\n>    ```",
        ),
        (
            ">-\t```\n>    one\n>    two\n>    ```",
            24,
            ">-\t```\n>    one\n>    ```",
        ),
        (
            ">>- ```\n>>   one\n>>   two\n>>   ```",
            25,
            ">>- ```\n>>   one\n>>   ```",
        ),
        ("> a\n    > ```\nb\nc", 13, "> a\n    > ```"),
        ("> ```\n> a\n>    ```\nb\nc", 18, "> ```\n> a\n>    ```"),
        ("-\n\n  ```\nb\nc", 10, ""),
        ("-\n  a\n\n  ```\nb\nc", 14, "-\n  a\n\n  ```\nb"),
        (
            "-\n  - ```\n\n    a\n    b\n    ```\n",
            24,
            "-\n  - ```\n\n    a\n    ```",
        ),
        (
            "1.\n    \n      ```\n      a\n      b",
            26,
            "1.\n    \n      ```\n      a",
        ),
        ("-   \n  ```\nb\nc", 12, "-   \n  ```\nb"),
        ("a\n-     ```\n  b\n  c", 11, "a\n-     ```"),
        ("-    a\n\n  ```\nb\nc", 15, "-    a"),
        (" - a\n\n  ```\nb\nc", 13, " - a"),
        ("+ ```\n  a\n  b", 9, ""),
        ("* ```\n  a\n  b", 9, ""),
        ("1) ```\n   a\n   b\n", 11, ""),
        ("123456789. ```\n           a\n           b\n", 27, ""),
        ("1234567890. ```\na\nb", 11, "1234567890."),
        ("a\n1.```\nb\nc", 7, "a\n1.```"),
        ("a\n*\n  ```\nb\nc", 11, "a\n*"),
        ("a\n21. ```\nb\nc", 9, "a\n21. ```"),
        ("a\n01. ```\n    b\n    c", 15, "a"),
        ("- a\n\nb\n  ```\nc\nd", 14, "- a\n\nb"),
        ("a\n- b\n\n  ```\nc\nd", 14, "a\n- b\n\n  ```\nc"),
        ("- a\nb\n    ```\nc\nd", 13, "- a\nb"),
        ("a\n>     x\n> -\nb", 13, "a\n>     x"),
        ("> a\n<b>\n```\nb\nc", 11, "> a\n<b>"),
        ("a\n    ```\n<b>\n```\nb\nc", 17, "a\n    ```\n<b>"),
    ] {
        assert_eq!(rendered(input, cap), expected, "{input:?}, cap {cap}");
    }
}

#[test]
fn paragraph_ends() {
    // `2.` starts a list, and its fence, only when the line above ended the paragraph.
    for (input, cap, expected) in [
        ("b\n--\n2. ```\na\nb", 11, "b\n--"),
        ("b\n===\n2. ```\na\nb\n", 12, "b\n==="),
        ("b\n==x\n2. ```\na\nb\n", 12, "b\n==x\n2. ```"),
        ("a\n___\n2. ```\nc\nd\n", 12, "a\n___"),
        ("a\n***\n2. ```\nc\nd\n", 12, "a\n***"),
        ("a\n**\n2. ```\nc\nd\n", 11, "a\n**\n2. ```"),
        ("a\n***b\n2. ```\nc\nd\n", 13, "a\n***b\n2. ```"),
        ("a\n*\t*\t*\n2. ```\nc\nd\n", 7, "a\n*\t*\t*"),
    ] {
        assert_eq!(rendered(input, cap), expected, "{input:?}, cap {cap}");
    }
}

#[test]
fn html_block_rules() {
    // A fence line directly after a tag is raw text only if the tag opened a block.
    for (input, cap, expected) in [
        ("> <pre>\nb\nc", 9, "> <pre>\nb"),
        ("a\n<!X\n\nb\n>\nc", 8, "a"),
        ("a\n<!x\n\nb\n>\nc", 5, "a"),
        ("<div>\n\n```\na\nb\n```", 10, "<div>"),
        ("<!X>\na\nb", 4, "<!X>"),
        ("<pre><pre>\nx", 10, ""),
        ("a\n<pre></prex\nb\nc", 13, "a"),
        ("a\n<textarea>\n\n```\nb\n</textarea>\nc\nd", 12, "a"),
        ("a\n<style>\n\n```\nb\n</style>\nc\nd", 9, "a"),
        ("</pre>\n```\na\nb", 5, "</pre"),
        ("<pre.x\n\nb\nc", 5, "<pre."),
        ("a\n<pre\n\nb\nc", 6, "a"),
        ("a\n<DIV>\n```\nb\nc", 11, "a\n<DIV>\n```"),
        ("a\n<hr/>\n```\nb\nc", 11, "a\n<hr/>\n```"),
        ("a\n<div.x>\n```\nb\nc", 13, "a\n<div.x>"),
        ("<b> x\n```\na\nb\n", 9, "<b> x"),
        ("a\n<b>\n```\nb\nc\n", 9, "a\n<b>"),
        ("<b/>\n```\na\nb\n", 8, "<b/>\n```"),
        ("</b a>\n```\nb\nc", 10, "</b a>"),
        ("<b a=\"x\"c>\n```\na\nb\n", 14, "<b a=\"x\"c>"),
        ("<b _a :b>\n```\na\nb\n", 13, "<b _a :b>\n```"),
        ("<b a.b>\n```\na\nb\n", 11, "<b a.b>\n```"),
        ("<b a = x>\n```\na\nb\n", 13, "<b a = x>\n```"),
        ("<b a='>'>\n```\na\nb\n", 13, "<b a='>'>\n```"),
        ("<b a=>\n```\na\nb\n", 10, "<b a=>"),
    ] {
        assert_eq!(rendered(input, cap), expected, "{input:?}, cap {cap}");
    }
}

#[test]
fn long_paragraphs_are_cut_when_an_earlier_break_wastes_the_budget() {
    let words = "word ".repeat(60);
    let text = format!("# Acme\n\n{words}end.");
    for cap in 24..200 {
        let piece = clamp_str_markdown(&text, cap);
        assert!(piece.body().ends_with("word"), "cap {cap}");
        assert!(cap - piece.rendered_len() < 5, "cap {cap}");
    }
    for (input, cap, expected) in [
        // An earlier line that fills half the budget still wins.
        ("Intro line.\nlong words here", 22, "Intro line."),
        (
            "Intro line.\nlong words here",
            23,
            "Intro line.\nlong words",
        ),
        // List and quote text is paragraph text too.
        ("# T\n\n- one two three four", 20, "# T\n\n- one two three"),
        ("# T\n\n> one two three four", 20, "# T\n\n> one two three"),
        // Text without spaces is split only if it is most of the piece.
        ("# T\n\n日本語の文章です", 20, "# T\n\n日本語の文"),
        ("Intro.\n\n## A\n\n## B\n\nabcdefghi", 24, "Intro.\n\n## A"),
        ("Hi.\n\n[a]: /some/where/x\n\nabcdefghi", 12, "Hi.\n\n[a]:"),
        // A cut stays clear of a comment, including one from an earlier line.
        (
            "# T\n\nSome words <!-- hidden --> after",
            24,
            "# T\n\nSome words",
        ),
        (
            "# T\n\nSome words <!-- a\nb\nc --> after",
            24,
            "# T\n\nSome words",
        ),
        ("Hi.\n<textarea>\nhidden", 12, "Hi."),
        ("Hi.\n日本語<b>の文章です", 20, "Hi.\n日本語<b>の"),
        ("a <!--\n--> b\n## Long heading here", 26, "a <!--\n--> b"),
        // Headings and code still break only at line ends.
        ("Hi.\n\n## A long heading here", 20, "Hi."),
        ("Hi.\n\n```\nlong code line here\n```", 22, "Hi."),
    ] {
        assert_eq!(rendered(input, cap), expected, "{input:?}, cap {cap}");
    }
}
